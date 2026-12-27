//! Runs the IHO's portrayal rules (Lua) over the objects of a chart.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use mlua::{Lua, Table, Value};

use crate::adapter::{adapt, Feature};
use crate::catalogue::{Binding, Catalogue};
use crate::drawing::{parse, Draw, Item};
use crate::{Chart, Primitive, Settings};

pub struct Rules {
    catalogue: Arc<Catalogue>,
    /// The folder of the rule files.
    rules: PathBuf,
}

/// What the rules made of a chart.
#[derive(Debug, Default)]
pub struct Drawn {
    /// What to draw for each object, in the order of `Chart::objects`.
    pub objects: Vec<Vec<Item>>,
    /// What the rules complained of. They draw a question mark there.
    pub complaints: Vec<String>,
}

/// Lua's own errors hold no text we could add to.
fn lua_error(e: mlua::Error) -> String {
    format!("S-101 rules: {e}")
}

impl Rules {
    /// From the folder that `tools/fetch_s101.sh` fills.
    pub fn load(folder: &Path) -> Result<Self, String> {
        let file = folder.join("feature_catalogue.xml");
        let xml = std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        let rules = folder.join("Rules");
        if !rules.join("main.lua").is_file() {
            return Err(format!("{}: no rules here", rules.display()));
        }
        Ok(Self { catalogue: Arc::new(Catalogue::parse(&xml)?), rules })
    }

    pub fn draw(&self, chart: &dyn Chart, settings: &Settings) -> Result<Drawn, String> {
        let (features, unknown) = adapt(chart, &self.catalogue);
        let mut out = Drawn { objects: vec![Vec::new(); chart.objects().len()], complaints: Vec::new() };
        for i in unknown {
            out.objects[i] = parse(&without_class(&chart.objects()[i].class, chart.objects()[i].primitive, settings));
        }
        let features = Rc::new(features);
        let model = models(&features);
        let alike = Rc::new(alike_edges(chart, &features));
        let emitted = Rc::new(RefCell::new(Vec::new()));
        let complaints = Rc::new(RefCell::new(Vec::new()));
        // The rules keep what they read of a chart, so each chart gets a new
        // Lua.
        let lua = Lua::new();
        // It lives for a tenth of a second: tidying up costs more than the
        // 20 MB it would save.
        lua.gc_stop();
        self.run(&lua, chart, &features, &model, &alike, settings, &emitted, &complaints).map_err(lua_error)?;
        drop(lua);
        let mut drawn: HashMap<usize, Vec<Item>> = HashMap::new();
        for (id, stream) in emitted.take() {
            let mut items = parse(&stream);
            for item in &mut items {
                if let Draw::Stroke { edges, .. } = &mut item.draw {
                    *edges = edges.iter().flat_map(|e| alike[id].get(e)).flatten().copied().collect();
                }
            }
            drawn.entry(id).or_default().extend(items);
        }
        for (feature, model) in features.iter().zip(model) {
            out.objects[feature.object].extend(drawn.get(&model).into_iter().flatten().cloned());
        }
        out.complaints = complaints.take();
        Ok(out)
    }

    fn run(
        &self,
        lua: &Lua,
        chart: &dyn Chart,
        features: &Rc<Vec<Feature>>,
        model: &[usize],
        alike: &Rc<Vec<AlikeEdges>>,
        settings: &Settings,
        emitted: &Rc<RefCell<Vec<(usize, String)>>>,
        complaints: &Rc<RefCell<Vec<String>>>,
    ) -> mlua::Result<()> {
        // Rules come from this folder alone.
        lua.globals().get::<Table>("package")?.set("path", format!("{}/?.lua", self.rules.display()))?;
        let host = lua.create_table()?;
        let c = &self.catalogue;
        host.set("features", lua.create_sequence_from(c.features.keys().map(String::as_str))?)?;
        host.set("information", lua.create_sequence_from(c.information.keys().map(String::as_str))?)?;
        host.set("complex", lua.create_sequence_from(c.complex.keys().map(String::as_str))?)?;
        host.set("simple", lua.create_sequence_from(c.simple.keys().map(String::as_str))?)?;
        host.set("roles", lua.create_sequence_from(c.roles.iter().map(String::as_str))?)?;
        for (name, pick) in [
            ("feature_info", (|c| &c.features) as fn(&Catalogue) -> &HashMap<String, Vec<Binding>>),
            ("information_info", |c| &c.information),
            ("complex_info", |c| &c.complex),
        ] {
            let c = Arc::clone(c);
            host.set(name, lua.create_function(move |lua, code: String| type_info(lua, pick(&c).get(&code)))?)?;
        }
        let types = Arc::clone(c);
        host.set("value_type", lua.create_function(move |_, code: String| Ok(types.simple.get(&code).cloned()))?)?;

        // One question about one object.
        macro_rules! ask {
            ($name:literal, |$lua:ident, $f:ident, ($($arg:ident: $ty:ty),*)| $answer:expr) => {{
                let features = Rc::clone(features);
                host.set($name, lua.create_function(move |$lua, (id, $($arg),*): (String, $($ty),*)| {
                    let Some($f) = id.parse::<usize>().ok().and_then(|i| features.get(i)) else {
                        return Err(mlua::Error::runtime(format!("no object {id}")));
                    };
                    $answer
                })?)?;
            }};
        }
        ask!("class", |_lua, f, ()| Ok(f.class.clone()));
        ask!("primitive", |_lua, f, ()| Ok(match f.primitive {
            Primitive::Point => "Point",
            Primitive::Line => "Line",
            Primitive::Area => "Area",
        }));
        ask!("quality", |_lua, f, ()| Ok(f.quality));
        ask!("point", |_lua, f, ()| {
            let [x, y] = f.point.unwrap_or_default();
            Ok((x.to_string(), y.to_string(), "0"))
        });
        // These draw some of their edges in another way (DEPARE03).
        ask!("by_edge", |_lua, f, ()| Ok(is_by_edge(f)));
        ask!("complex_count", |_lua, f, (path: String, code: String)| {
            Ok(f.attributes.at(&path).map_or(0, |node| node.children(&code).count()))
        });
        let catalogue = Arc::clone(c);
        ask!("simple_attribute", |lua, f, (path: String, code: String)| {
            let value = f.attributes.at(&path).and_then(|node| node.value(&code));
            let kind = catalogue.simple.get(&code).map(String::as_str);
            lua.create_sequence_from(values(value, &code, kind, path.is_empty()))
        });

        let mut at_place: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, f) in features.iter().enumerate() {
            for e in &chart.objects()[f.object].edges {
                at_place.entry(format!("E{e}")).or_default().push(i);
            }
            if let Some(p) = f.point {
                at_place.entry(format!("{:?}", p.map(f64::to_bits))).or_default().push(i);
            }
        }
        // The rules read the objects to draw, and those that these touch.
        let mut read: BTreeSet<usize> = BTreeSet::new();
        let to_draw = || model.iter().enumerate().filter(|(i, m)| i == *m).map(|(i, _)| i);
        for i in to_draw() {
            let edges = alike[i].keys().map(|e| format!("E{e}"));
            let point = features[i].point.map(|p| format!("{:?}", p.map(f64::to_bits)));
            read.insert(i);
            read.extend(edges.chain(point).filter_map(|key| at_place.get(&key)).flatten().copied());
        }
        host.set("ids", lua.create_sequence_from(read.iter().map(usize::to_string))?)?;
        host.set("to_draw", lua.create_sequence_from(to_draw().map(|i| i.to_string()))?)?;
        let alike = Rc::clone(alike);
        host.set("edges", lua.create_function(move |lua, id: String| {
            lua.create_sequence_from(id.parse::<usize>().ok().and_then(|i| alike.get(i)).into_iter().flat_map(|a| a.keys().copied()))
        })?)?;
        let points = Rc::clone(features);
        host.set("features_at", lua.create_function(move |lua, spatial: String| {
            let point = spatial.strip_suffix("#P").and_then(|id| points.get(id.parse::<usize>().ok()?)?.point);
            let key = point.map_or(spatial, |p| format!("{:?}", p.map(f64::to_bits)));
            lua.create_sequence_from(at_place.get(&key).into_iter().flatten().map(usize::to_string))
        })?)?;

        let sink = Rc::clone(emitted);
        host.set("emit", lua.create_function(move |_, (id, stream): (String, String)| {
            let id = id.parse().map_err(|_| mlua::Error::runtime(format!("no object {id}")))?;
            sink.borrow_mut().push((id, stream));
            Ok(())
        })?)?;
        let sink = Rc::clone(complaints);
        host.set("trace", lua.create_function(move |_, text: String| {
            sink.borrow_mut().push(text);
            Ok(())
        })?)?;

        let parameters = lua.create_table()?;
        for (name, kind, value) in parameters_of(settings) {
            parameters.push(lua.create_sequence_from([name, kind, &value])?)?;
        }
        host.set("settings", parameters)?;

        lua.load("require 'main'").set_name("=s101").exec()?;
        lua.load(include_str!("host.lua")).set_name("=host.lua").call::<()>(Value::Table(host))
    }
}

/// Of an object that is drawn by its edges: an edge, and all those that have
/// the same on their other side. The rules need to look at one of them.
type AlikeEdges = BTreeMap<u32, Vec<u32>>;

fn alike_edges(chart: &dyn Chart, features: &[Feature]) -> Vec<AlikeEdges> {
    let mut along: HashMap<u32, Vec<usize>> = HashMap::new();
    let edges = |f: &Feature| &chart.objects()[f.object].edges;
    for (i, f) in features.iter().enumerate() {
        for &e in edges(f) {
            along.entry(e).or_default().push(i);
        }
    }
    let of = |(i, f): (usize, &Feature)| {
        let mut out = AlikeEdges::new();
        let mut first = HashMap::new();
        for &e in edges(f).iter().filter(|_| is_by_edge(f)) {
            let others: Vec<_> =
                along[&e].iter().filter(|&&o| o != i).map(|&o| (&features[o].class, &features[o].attributes)).collect();
            out.entry(*first.entry(others).or_insert(e)).or_default().push(e);
        }
        out
    };
    features.iter().enumerate().map(of).collect()
}

/// For each object the first one that is drawn the same: a chart has hundreds
/// of rocks and pieces of coast that differ only in their place. The rules
/// need to look at one of them.
///
/// They look beyond the object itself in two cases. A depth area is drawn by
/// what lies across each edge, so each stands for itself. A light is turned
/// when another one stands at the same point (LightFlareAndDescription), so
/// what stands there counts too.
fn models(features: &[Feature]) -> Vec<usize> {
    let mut at_point: HashMap<[u64; 2], Vec<&str>> = HashMap::new();
    let place = |f: &Feature| f.point.map(|p| p.map(f64::to_bits));
    for f in features {
        if let Some(p) = place(f) {
            at_point.entry(p).or_default().push(&f.class);
        }
    }
    let mut first = HashMap::new();
    features
        .iter()
        .enumerate()
        .map(|(i, f)| {
            if is_by_edge(f) {
                return i;
            }
            let there = place(f).map(|p| &at_point[&p]);
            *first.entry((&f.class, f.primitive, &f.attributes, f.quality, there)).or_insert(i)
        })
        .collect()
}

pub(crate) fn is_by_edge(f: &Feature) -> bool {
    f.primitive == Primitive::Area && matches!(f.class.as_str(), "DepthArea" | "DredgedArea")
}

/// The mariner's settings of the Portrayal Catalogue.
fn parameters_of(s: &Settings) -> [(&'static str, &'static str, String); 13] {
    [
        ("SafetyContour", "real", s.safety_contour.to_string()),
        ("SafetyDepth", "real", s.safety_depth.to_string()),
        ("ShallowContour", "real", s.shallow_contour.to_string()),
        ("DeepContour", "real", s.deep_contour.to_string()),
        ("SafetyHeight", "real", s.safety_height.to_string()),
        ("FourShades", "boolean", s.four_shades.to_string()),
        ("PlainBoundaries", "boolean", s.plain_boundaries.to_string()),
        ("SimplifiedSymbols", "boolean", s.simplified_symbols.to_string()),
        ("RadarOverlay", "boolean", "false".into()),
        ("FullLightLines", "boolean", "false".into()),
        ("IgnoreScaleMinimum", "boolean", "false".into()),
        // The danger symbol on every rock inside the safety contour as well:
        // S-52 leaves it to the mariner, and it hides what kind of danger it is.
        ("ShallowWaterDangers", "boolean", "false".into()),
        ("PreferredLanguage", "text", "eng".into()),
    ]
}

fn type_info(lua: &Lua, bindings: Option<&Vec<Binding>>) -> mlua::Result<Table> {
    let out = lua.create_table()?;
    for b in bindings.into_iter().flatten() {
        let binding = lua.create_table()?;
        binding.set("AttributeCode", b.attribute.as_str())?;
        binding.set("LowerMultiplicity", b.lower)?;
        if b.single {
            binding.set("UpperMultiplicity", 1)?;
        }
        binding.set("Sequential", b.sequential)?;
        out.set(b.attribute.as_str(), binding)?;
    }
    let info = lua.create_table()?;
    info.set("AttributeBindings", out)?;
    Ok(info)
}

/// A value of the chart as the rules want it: a list is several values.
fn values(value: Option<&str>, code: &str, kind: Option<&str>, at_root: bool) -> Vec<String> {
    let Some(value) = value else { return Vec::new() };
    match kind {
        Some("enumeration" | "integer") => value.split(',').map(|v| v.trim().into()).collect(),
        // (2)(1) is two groups of flashes.
        _ if code == "signalGroup" && !at_root => value.split_inclusive(')').map(|v| v.trim().into()).collect(),
        _ => vec![value.into()],
    }
}

/// What to draw for an S-57 class that S-101 does not have. A few keep the
/// drawing of the nearest class, the others get the question mark of Default.lua.
fn without_class(class: &str, primitive: Primitive, settings: &Settings) -> String {
    // Point symbol, area symbol, line style, its colour, group, priorities.
    let (point, area, style, colour, group, priority, area_priority) = match class {
        _ if primitive == Primitive::Line => ("", "", "QUESMRK1", "CHMGD", 21010, 15, 15),
        // As CargoTranshipmentArea.lua: S-52 draws both alike.
        "ICNARE" => ("CHINFO07", "INFARE51", "CTYARE51", "CHMGF", 26250, 12, 9),
        // As TidalStreamPanelData.lua.
        "TS_PRH" | "TS_PNH" | "TS_TIS" => ("TIDSTR01", "TIDSTR01", "TIDINF51", "CHGRD", 33060, 12, 6),
        "T_HMON" | "T_NHMN" | "T_TIMS" => ("TIDEHT01", "TIDEHT01", "TIDINF51", "CHGRD", 33050, 12, 6),
        _ => ("QUESMRK1", "QUESMRK1", "QUESMRK1", "CHMGD", 21010, 15, 15),
    };
    match primitive {
        Primitive::Point => format!("ViewingGroup:{group};DrawingPriority:{priority};PointInstruction:{point}"),
        Primitive::Line => format!("ViewingGroup:{group};DrawingPriority:{priority};LineInstruction:{style}"),
        Primitive::Area => {
            let edge = if settings.plain_boundaries {
                format!("LineStyle:_simple_,5.4,0.32,{colour};LineInstruction:_simple_")
            } else {
                format!("LineInstruction:{style}")
            };
            format!("ViewingGroup:{group};DrawingPriority:{area_priority};PointInstruction:{area};{edge}")
        }
    }
}

/// The IHO's own rules on small charts. Expected drawings are those of the
/// S-52 Presentation Library 4.0, the rules' source.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::Object;

    #[derive(Default)]
    struct Sea {
        objects: Vec<Object>,
        parts: Vec<Vec<Vec<[f64; 2]>>>,
    }

    impl Chart for Sea {
        fn objects(&self) -> &[Object] {
            &self.objects
        }
        fn parts(&self, object: usize) -> Vec<Vec<[f64; 2]>> {
            self.parts[object].clone()
        }
    }

    impl Sea {
        fn add(&mut self, class: &str, primitive: Primitive, attributes: &[(&str, &str)], edges: &[u32], part: Vec<[f64; 2]>) {
            self.objects.push(Object {
                class: class.into(),
                primitive,
                attributes: attributes.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect(),
                edges: edges.to_vec(),
            });
            self.parts.push(vec![part]);
        }

        /// 100 m square of water, `column` squares to the east. Two
        /// neighbours share an edge.
        fn water(&mut self, column: u32, from: &str, to: &str) {
            let x = column as f64 * 100.0;
            let ring = vec![[x, 0.0], [x + 100.0, 0.0], [x + 100.0, 100.0], [x, 100.0], [x, 0.0]];
            let edges = [column * 2, column * 2 + 1, column * 2 + 2];
            self.add("DEPARE", Primitive::Area, &[("DRVAL1", from), ("DRVAL2", to)], &edges, ring);
        }

        /// Shallow 2 m, safety 5 m, deep 20 m.
        fn draw(&self) -> Vec<Vec<Item>> {
            let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("iho");
            let rules = Rules::load(&folder).expect("tools/fetch_s101.sh");
            let settings = Settings {
                safety_depth: 5.0,
                safety_contour: 5.0,
                shallow_contour: 2.0,
                deep_contour: 20.0,
                safety_height: 20.0,
                four_shades: true,
                plain_boundaries: true,
                simplified_symbols: false,
            };
            let drawn = rules.draw(self, &settings).unwrap();
            assert_eq!(drawn.complaints, Vec::<String>::new());
            drawn.objects
        }
    }

    fn symbols(items: &[Item]) -> Vec<&str> {
        items.iter().filter_map(|i| if let Draw::Symbol { name, .. } = &i.draw { Some(name.as_str()) } else { None }).collect()
    }

    /// SEABED01.
    #[test]
    #[ignore = "needs the IHO files: tools/fetch_s101.sh"]
    fn water_is_shaded_by_depth() {
        for (from, to, shade) in
            [("-3", "0", "DEPIT"), ("0", "2", "DEPVS"), ("2", "5", "DEPMS"), ("5", "20", "DEPMD"), ("20", "50", "DEPDW")]
        {
            let mut sea = Sea::default();
            sea.water(0, from, to);
            let fill = sea.draw()[0].iter().find_map(|i| if let Draw::Fill { colour, .. } = &i.draw { Some(colour.clone()) } else { None });
            assert_eq!(fill.as_deref(), Some(shade), "{from} to {to} m");
        }
    }

    /// DEPARE03: the line between water that is safe and water that is not,
    /// also when the chart has no contour of exactly the safety depth.
    #[test]
    #[ignore = "needs the IHO files: tools/fetch_s101.sh"]
    fn the_safety_contour_is_the_edge_of_safe_water() {
        let mut sea = Sea::default();
        for (column, (from, to)) in [("0", "3"), ("3", "10"), ("10", "20")].into_iter().enumerate() {
            sea.water(column as u32, from, to);
        }
        let mut edges: Vec<u32> = Vec::new();
        for item in sea.draw().iter().flatten() {
            if let Draw::Stroke { stroke, edges: along } = &item.draw {
                assert_eq!((stroke.colour.as_str(), stroke.width), ("DEPSC", 0.64));
                assert!(!along.is_empty(), "not around the whole area");
                edges.extend(along);
            }
        }
        edges.dedup();
        assert_eq!(edges, [4], "3 to 10 m can be unsafe, 10 m on is safe");
    }

    /// UDWHAZ05 and OBSTRN07.
    #[test]
    #[ignore = "needs the IHO files: tools/fetch_s101.sh"]
    fn a_shallow_rock_in_deep_water_is_an_isolated_danger() {
        let rock = |water: [&str; 2], attributes: &[(&str, &str)]| {
            let mut sea = Sea::default();
            sea.water(0, water[0], water[1]);
            sea.add("UWTROC", Primitive::Point, attributes, &[], vec![[50.0, 50.0]]);
            sea.draw().remove(1)
        };
        let deep = ["10", "20"];
        let danger = rock(deep, &[("VALSOU", "2.1"), ("WATLEV", "3"), ("SCAMIN", "20000")]);
        assert_eq!(symbols(&danger), ["ISODGR01"]);
        assert!(danger[0].at_every_scale && danger[0].groups[0] / 10_000 == 1, "on the display base, at every scale");
        assert_eq!(symbols(&rock(deep, &[("WATLEV", "3")])), ["ISODGR01"], "its depth is unknown");
        assert_eq!(symbols(&rock(deep, &[("VALSOU", "8"), ("WATLEV", "3")]))[0], "DANGER02", "deeper than the safety depth");
        assert_eq!(symbols(&rock(["0", "5"], &[("VALSOU", "2.1"), ("WATLEV", "3")]))[0], "DANGER01", "in water that is unsafe anyway");
    }

    /// S-52 PresLib 10.1.1: what has no rule is a question mark, not a gap.
    /// LightFlareAndDescription: a white light leans the other way when an
    /// all-round light stands at the same point. Objects that are alike are
    /// drawn once, and these two whites are alike in all but that.
    #[test]
    #[ignore = "needs the IHO files: tools/fetch_s101.sh"]
    fn alike_objects_share_a_drawing_only_with_the_same_company() {
        let mut sea = Sea::default();
        let white = [("COLOUR", "1"), ("LITCHR", "2")];
        for (x, light) in [(0.0, white), (50.0, white), (50.0, [("COLOUR", "3"), ("LITCHR", "2")]), (90.0, white)] {
            sea.add("LIGHTS", Primitive::Point, &light, &[], vec![[x, 0.0]]);
        }
        let turns: Vec<_> = sea
            .draw()
            .iter()
            .map(|items| items.iter().find_map(|i| if let Draw::Symbol { rotation, .. } = &i.draw { Some(*rotation) } else { None }).unwrap())
            .collect();
        assert_eq!(turns[0], 135.0);
        assert_eq!(turns[1], 45.0);
        assert_eq!(turns[3], 135.0);
    }

    /// RESTRN 7: entry prohibited, 14: to be avoided. Whatever the area, the
    /// ban is on the chart.
    #[test]
    #[ignore = "needs the IHO files: tools/fetch_s101.sh"]
    fn entry_prohibited_is_shown_in_any_area() {
        for class in ["ACHARE", "DRGARE", "FAIRWY", "RESARE"] {
            for ban in ["7", "8", "14"] {
                let mut sea = Sea::default();
                let ring = vec![[0.0, 0.0], [100.0, 0.0], [100.0, 100.0], [0.0, 100.0], [0.0, 0.0]];
                sea.add(class, Primitive::Area, &[("RESTRN", ban), ("DRVAL1", "5")], &[1], ring);
                let items = sea.draw().remove(0);
                assert!(symbols(&items).iter().any(|s| s.starts_with("ENTRES")), "{class} {ban}: {items:?}");
            }
        }
    }

    /// The line of a directional light, from the light to seaward: ORIENT is
    /// the bearing as seen from the ship.
    #[test]
    #[ignore = "needs the IHO files: tools/fetch_s101.sh"]
    fn a_directional_light_has_its_line() {
        let mut sea = Sea::default();
        let light = [("CATLIT", "1"), ("ORIENT", "270"), ("COLOUR", "1"), ("LITCHR", "2"), ("VALNMR", "12")];
        sea.add("LIGHTS", Primitive::Point, &light, &[], vec![[0.0, 0.0]]);
        let items = sea.draw().remove(0);
        assert!(items.iter().any(|i| matches!(i.draw, Draw::Ray { bearing: 90.0, length: 25.0, .. })), "{items:?}");
        assert!(!items.iter().any(|i| matches!(&i.draw, Draw::Stroke { .. })), "{items:?}");
    }

    /// Two edges with the same deep water behind them are both drawn.
    #[test]
    #[ignore = "needs the IHO files: tools/fetch_s101.sh"]
    fn alike_edges_are_all_drawn() {
        let mut sea = Sea::default();
        for (column, (from, to)) in [("10", "20"), ("0", "3"), ("10", "20")].into_iter().enumerate() {
            sea.water(column as u32, from, to);
        }
        let mut edges: Vec<u32> = Vec::new();
        for item in &sea.draw()[1] {
            if let Draw::Stroke { edges: along, .. } = &item.draw {
                edges.extend(along);
            }
        }
        assert_eq!(edges, [2, 4]);
    }

    #[test]
    #[ignore = "needs the IHO files: tools/fetch_s101.sh"]
    fn an_unknown_object_is_a_question_mark() {
        let mut sea = Sea::default();
        sea.add("NEWOBJ", Primitive::Point, &[], &[], vec![[0.0, 0.0]]);
        sea.add("NOSUCH", Primitive::Point, &[], &[], vec![[0.0, 0.0]]);
        for items in sea.draw() {
            assert!(symbols(&items)[0].starts_with("QUESMRK") || symbols(&items)[0].starts_with("NEWOBJ"), "{items:?}");
        }
    }
}
