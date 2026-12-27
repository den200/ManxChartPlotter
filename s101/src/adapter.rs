//! S-57 objects as S-101 objects, by IHO S-65 Annex B. Follows tile57 (see
//! NOTICE), whose S-65 and DCEG references are kept.
//!
//! The Feature Catalogue names the S-57 class and attribute behind most of
//! S-101. Here is only what the two standards say in a different way.

use std::collections::HashMap;

use crate::catalogue::Catalogue;
use crate::geometry::{representative_point, Area, Outline, Shape};
use crate::{Chart, Object, Primitive};

/// Attributes: simple ones, and complex ones that hold attributes again.
#[derive(Debug, Default, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Node {
    pub simple: Vec<(&'static str, String)>,
    pub named: Vec<(String, String)>,
    pub complex: Vec<(&'static str, Node)>,
}

impl Node {
    /// An empty value is no value.
    fn set(&mut self, name: &'static str, value: impl Into<String>) {
        let value = value.into();
        if !value.is_empty() {
            self.simple.push((name, value));
        }
    }

    fn with(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.set(name, value);
        self
    }

    fn holding(mut self, name: &'static str, node: Node) -> Self {
        self.complex.push((name, node));
        self
    }

    fn is_empty(&self) -> bool {
        self.simple.is_empty() && self.complex.is_empty()
    }

    pub fn value(&self, name: &str) -> Option<&str> {
        // The derived value stands before the one the chart has.
        self.simple
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| v.as_str())
            .or_else(|| self.named.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str()))
    }

    pub fn children<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Node> {
        self.complex.iter().filter(move |(n, _)| *n == name).map(|(_, node)| node)
    }

    /// The node at a path of the rules: `sectorCharacteristics:1;lightSector:2`.
    pub fn at(&self, path: &str) -> Option<&Node> {
        let mut node = self;
        for step in path.split(';').filter(|s| !s.is_empty()) {
            let (name, index) = step.split_once(':')?;
            let index = index.parse::<usize>().ok()?.checked_sub(1)?;
            node = &node.complex.iter().filter(|(n, _)| *n == name).nth(index)?.1;
        }
        Some(node)
    }
}

/// One S-101 object. A bridge can be two: the bridge and its span.
#[derive(Debug, Clone)]
pub(crate) struct Feature {
    /// The S-57 object it stands for.
    pub object: usize,
    pub class: String,
    pub primitive: Primitive,
    pub point: Option<[f64; 2]>,
    pub attributes: Node,
    /// S-101 `qualityOfHorizontalMeasurement` of its position.
    pub quality: Option<&'static str>,
}

impl Object {
    fn attr(&self, name: &str) -> &str {
        self.attributes.iter().find(|(n, _)| n == name).map_or("", |(_, v)| v.trim())
    }

    fn number(&self, name: &str) -> Option<f64> {
        self.attr(name).parse().ok().filter(|v: &f64| v.is_finite())
    }

    /// The first value of a list. 0 is no value in S-57.
    fn first(&self, name: &str) -> i64 {
        list(self.attr(name)).next().unwrap_or(0)
    }

    fn has(&self, name: &str, value: i64) -> bool {
        list(self.attr(name)).any(|v| v == value)
    }

    fn is_only(&self, name: &str, value: i64) -> bool {
        list(self.attr(name)).eq([value])
    }

    fn note(&self, text: &str) -> bool {
        self.attr("INFORM").eq_ignore_ascii_case(text)
    }
}

fn list(value: &str) -> impl Iterator<Item = i64> + '_ {
    value.split(',').filter_map(|v| v.trim().parse().ok())
}

/// The angles a light shines over, clockwise from `start`.
#[derive(Clone, Copy)]
struct Sector {
    start: f64,
    width: f64,
}

impl Sector {
    /// `None` for a light with no limits, or limits that close to a circle.
    fn of(o: &Object) -> Option<Self> {
        let (start, end) = (o.number("SECTR1")?, o.number("SECTR2")?);
        let width = (end - start).rem_euclid(360.0);
        (width > 1e-6 && width < 360.0 - 1e-6).then_some(Self { start, width })
    }

    fn overlaps(&self, other: &Self) -> bool {
        (other.start - self.start).rem_euclid(360.0) < self.width - 1e-6
            || (self.start - other.start).rem_euclid(360.0) < other.width - 1e-6
    }
}

/// CATLIT 1: directional. 16: moiré effect.
fn is_directional(o: &Object) -> bool {
    o.has("CATLIT", 1) || o.has("CATLIT", 16)
}

fn is_opening_bridge(o: &Object) -> bool {
    [2, 3, 4, 5, 7].iter().any(|&v| o.has("CATBRG", v))
}

/// The virtual aids NOAA and others chart as "new objects": the name, a word
/// of the drawing that tells the two kinds of lateral mark apart, the S-101 type.
const VIRTUAL_AIDS: [(&str, &str, &str); 12] = [
    ("North Cardinal", "", "1"),
    ("East Cardinal", "", "2"),
    ("South Cardinal", "", "3"),
    ("West Cardinal", "", "4"),
    ("Port Lateral", "SY(BOYLAT24)", "5"),
    ("Starboard Lateral", "SY(BOYLAT13)", "6"),
    ("Port Lateral", "SY(BOYLAT23)", "7"),
    ("Starboard Lateral", "SY(BOYLAT14)", "8"),
    ("Isolated Danger", "", "9"),
    ("Safe Water", "", "10"),
    ("Special Purpose", "", "11"),
    ("Wreck Marking", "", "12"),
];

fn virtual_aid(o: &Object) -> Option<&'static str> {
    if o.class != "NEWOBJ" || o.primitive != Primitive::Point {
        return None;
    }
    let (kind, name) = o.attr("CLSNAM").split_once(',')?;
    if !kind.trim().eq_ignore_ascii_case("Virtual AtoN") {
        return None;
    }
    let is_it = |&&(aid, mark, _): &&(&str, &str, &str)| name.trim().eq_ignore_ascii_case(aid) && o.attr("SYMINS").contains(mark);
    VIRTUAL_AIDS.iter().find(is_it).map(|(_, _, kind)| *kind)
}

/// The S-101 class of an object. `None` when S-101 has none.
fn class_of(o: &Object, catalogue: &Catalogue) -> Option<String> {
    let point = o.primitive == Primitive::Point;
    let line = o.primitive == Primitive::Line;
    let special = match o.class.as_str() {
        "LIGHTS" => Some(if Sector::of(o).is_some() || is_directional(o) {
            "LightSectored"
        } else if o.has("CATLIT", 6) {
            "LightAirObstruction"
        } else if o.has("CATLIT", 7) {
            "LightFogDetector"
        } else {
            "LightAllAround"
        }),
        "ADMARE" => Some("AdministrationArea"),
        "TSELNE" | "TSEZNE" => Some("SeparationZoneOrLine"),
        "MORFAC" => Some(match o.first("CATMOR") {
            4 => "ShorelineConstruction", // a wall to tie up to
            1 | 2 => "Dolphin",
            3 => "Bollard",
            6 if line => "CableSubmarine",
            6 => "MooringTrot",
            7 => "MooringBuoy",
            _ => "Pile",
        }),
        "OBSTRN" if !line && o.is_only("CATOBS", 7) => Some("FoulGround"), // S-65 6.2.2
        "OBSTRN" if !point && o.note("Submerged weir") => Some("Dam"),
        "CTNARE" if !line && o.note("Discoloured water") => Some("DiscolouredWater"), // S-65 6.5
        "CTNARE" => Some("CautionArea"),
        "LNDMRK" if point && o.is_only("CATLMK", 19) => Some("WindTurbine"), // S-65 4.8.15
        "VEGATN" if !line && (o.has("CATVEG", 7) || o.has("CATVEG", 21)) => Some("Obstruction"), // mangrove, S-65 4.7.11
        "WEDKLP" if !line && o.is_only("CATWED", 3) => Some("Seagrass"), // S-65 7.2.2
        "ACHARE" | "ACHBRT" if !line && o.is_only("CATACH", 8) => Some("MooringArea"),
        "BOYSPP"
            if o.is_only("CATSPM", 27)
                && o.is_only("COLPAT", 2)
                && list(o.attr("COLOUR")).eq([5, 6])
                && (1..=6).contains(&o.first("BOYSHP")) =>
        {
            Some("EmergencyWreckMarkingBuoy")
        }
        "CTRPNT" => Some("Landmark"),
        "BRIDGE" if point => Some("Landmark"),
        "BRIDGE" => {
            let moves = !o.attr("VERCCL").is_empty() || !o.attr("VERCOP").is_empty();
            let fixed = !o.attr("VERCLR").is_empty();
            let either = if is_opening_bridge(o) { "SpanOpening" } else { "SpanFixed" };
            Some(match (moves, fixed) {
                (true, true) => either,
                (true, false) => "SpanOpening",
                (false, true) => "SpanFixed",
                (false, false) if o.attr("HORCLR").is_empty() => "Bridge",
                (false, false) => either,
            })
        }
        "DAMCON" => Some(if point { "Landmark" } else { "Dam" }),
        "UNSARE" => Some("UnsurveyedArea"),
        // Only the direction of buoyage draws.
        "M_NSYS" if o.primitive != Primitive::Area || o.attr("ORIENT").is_empty() => return None,
        "M_NSYS" => Some("LocalDirectionOfBuoyage"),
        "NEWOBJ" => return virtual_aid(o).map(|_| "VirtualAISAidToNavigation".into()),
        // Drawn with the buoy or the beacon it stands on.
        "TOPMAR" => return None,
        _ => None,
    };
    special.or_else(|| catalogue.class_of(&o.class)).map(str::to_owned)
}

/// Values that S-101 does not take from S-57 (S-65 Annex B, by class).
const DROPPED: [(&str, &[&str]); 14] = [
    ("DEPARE", &["QUASOU"]),
    ("CBLSUB", &["DRVAL1", "DRVAL2"]),
    ("CONZNE", &["STATUS"]),
    ("BOYINB", &["MARSYS", "VERLEN"]),
    ("PONTON", &["NATCON"]),
    ("LNDRGN", &["NATQUA"]),
    ("OFSPLF", &["NATCON"]),
    ("RADSTA", &["DATSTA", "DATEND"]),
    ("RDOSTA", &["ORIENT"]),
    ("MAGVAR", &["DATSTA", "DATEND"]),
    ("SWPARE", &["QUASOU", "SOUACC", "TECSOU"]),
    ("DRYDOC", &["HORACC"]),
    ("FLODOC", &["HORACC"]),
    ("OBSTRN", &["NATCON", "NATQUA"]),
];

/// An S-57 value in the numbers of S-101.
fn renumber(attribute: &str, value: &str) -> String {
    let map: fn(i64) -> Option<i64> = match attribute {
        "CONRAD" => {
            return match list(value).next() {
                Some(1 | 3) => "true".into(),
                Some(2) => "false".into(),
                _ => String::new(),
            }
        }
        "CATCBL" => |v| Some(if v == 4 || v == 5 { 10 } else { v }), // telephone, telegraph
        "TECSOU" => |v| match v {
            6 | 7 => None,
            14 => Some(17),
            v => Some(v),
        },
        "QUASOU" => |v| (v != 5).then_some(v),
        _ => return value.into(),
    };
    join(list(value).filter_map(map))
}

fn join(values: impl Iterator<Item = i64>) -> String {
    values.map(|v| v.to_string()).collect::<Vec<_>>().join(",")
}

/// An S-57 date in the eight places of S-100: `--05` is `----05--`.
fn date(value: &str) -> String {
    let digits = value.trim_matches(['-', ' ']);
    let year = if value.starts_with("--") { 0 } else { 4 };
    let number = |from: usize| digits.get(from..from + 2).and_then(|d| d.parse::<u8>().ok());
    let whole = digits.bytes().all(|b| b.is_ascii_digit())
        && (digits.len() == year + 2 || digits.len() == year + 4)
        && number(year).is_some_and(|m| (1..=12).contains(&m))
        && (digits.len() == year + 2 || number(year + 2).is_some_and(|d| (1..=31).contains(&d)));
    if !whole {
        return String::new();
    }
    format!("{:-<8}", format!("{}{digits}", "-".repeat(4 - year)))
}

fn plain(value: f64) -> String {
    format!("{value}")
}

/// The depth that stands for the unknown depth of a danger (S-101 DCEG 30.1,
/// after S-52 PresLib 13.2.3, 13.2.5 and 13.2.20).
///
/// The least depth of the water it lies in stands for it only when the chart
/// says that the danger is always under water (WATLEV 3) and no shoaler than
/// that water (EXPSOU 1 or 3). Else the value is one that no safety contour
/// takes for safe, but for a wreck charted as not dangerous.
fn assumed_depth(class: &str, o: &Object, least_depth: Option<f64>) -> f64 {
    let under_water = o.first("WATLEV") == 3;
    let awash = o.first("WATLEV") == 5;
    if let (Some(d), true, 1 | 3) = (least_depth, under_water, o.first("EXPSOU")) {
        return d;
    }
    if class == "Wreck" {
        return match o.first("CATWRK") {
            0 if under_water || awash => 0.0,
            // Not dangerous. In deep water it can rise 66 m from the seabed.
            1 => (((least_depth.unwrap_or(0.0) - 66.0) * 100.0).round() / 100.0).max(20.1),
            _ => -15.0,
        };
    }
    if under_water || class == "Obstruction" && o.first("CATOBS") == 6 {
        0.1
    } else if awash {
        0.0
    } else {
        -15.0
    }
}

/// What the other objects of the chart say about one of them.
struct Surroundings {
    depths: Vec<Area>,
    land: Vec<Area>,
    topmarks: HashMap<[u64; 2], usize>,
    sectors: HashMap<[u64; 2], Vec<Sector>>,
}

fn place(p: [f64; 2]) -> [u64; 2] {
    p.map(f64::to_bits)
}

impl Surroundings {
    fn of(chart: &dyn Chart) -> Self {
        let mut s = Self { depths: Vec::new(), land: Vec::new(), topmarks: HashMap::new(), sectors: HashMap::new() };
        for (i, o) in chart.objects().iter().enumerate() {
            let area = || Area::new(chart.parts(i), o.number("DRVAL1"), o.class == "UNSARE");
            let at = || chart.parts(i).first().and_then(|p| p.first()).copied().map(place);
            match (o.class.as_str(), o.primitive) {
                ("DEPARE" | "DRGARE" | "UNSARE", Primitive::Area) => s.depths.push(area()),
                ("LNDARE", Primitive::Area) => s.land.push(area()),
                ("TOPMAR", Primitive::Point) => {
                    if let Some(at) = at() {
                        s.topmarks.insert(at, i);
                    }
                }
                ("LIGHTS", Primitive::Point) => {
                    if let (Some(sector), Some(at)) = (Sector::of(o), at()) {
                        s.sectors.entry(at).or_default().push(sector);
                    }
                }
                _ => {}
            }
        }
        s
    }

    /// The shoalest and the deepest DRVAL1 of the areas an object lies on.
    ///
    /// An unsurveyed area, or one with no DRVAL1, can have any depth, and
    /// makes both unknown. DCEG 30.4 asks for 0 there, which is unsafe water,
    /// and the danger would leave the display base: a known danger must stay
    /// on the chart. The exception is S-64 5.1: a danger of known depth partly
    /// in an unsurveyed area, where the surveyed part decides.
    fn depths_below(&self, shape: &Shape, known_depth: bool) -> (Option<f64>, Option<f64>) {
        let (mut shoalest, mut deepest, mut unsurveyed) = (None::<f64>, None::<f64>, false);
        for area in self.depths.iter().filter(|a| a.carries(shape)) {
            match area.least_depth {
                Some(d) => {
                    shoalest = Some(shoalest.map_or(d, |s| s.min(d)));
                    deepest = Some(deepest.map_or(d, |s| s.max(d)));
                }
                None if area.unsurveyed && known_depth => unsurveyed = true,
                None => return (None, None),
            }
        }
        (shoalest, deepest.map(|d| if unsurveyed { d.max(0.0) } else { d }))
    }

    fn in_the_water(&self, shape: &Shape) -> bool {
        representative_point(shape)
            .is_some_and(|p| self.depths.iter().any(|a| a.contains(p)) && !self.land.iter().any(|a| a.contains(p)))
    }
}

/// The S-101 objects of a chart. An object that S-101 has no class for is
/// named in the second list. Soundings are not here: they are only numbers.
pub(crate) fn adapt(chart: &dyn Chart, catalogue: &Catalogue) -> (Vec<Feature>, Vec<usize>) {
    let around = Surroundings::of(chart);
    let (mut out, mut unknown) = (Vec::new(), Vec::new());
    for (i, o) in chart.objects().iter().enumerate() {
        if o.class == "SOUNDG" {
            continue;
        }
        let Some(class) = class_of(o, catalogue) else {
            // A topmark is part of its buoy. A meta object tells of the data
            // and not of the sea.
            if o.class != "TOPMAR" && !o.class.starts_with("M_") && !o.class.starts_with("C_") {
                unknown.push(i);
            }
            continue;
        };
        // S-65 10.1.1: a track is a line.
        if class == "RecommendedTrack" && o.primitive == Primitive::Area {
            continue;
        }
        let parts = || chart.parts(i);
        let point = (o.primitive == Primitive::Point).then(|| parts().first()?.first().copied()).flatten();
        let shape = || match o.primitive {
            Primitive::Point => Shape::Point(point.unwrap_or_default()),
            Primitive::Line => Shape::Line(Outline::new(parts())),
            Primitive::Area => Shape::Area(Outline::new(parts())),
        };
        let mut a = Node { named: named_attributes(o, &class, catalogue), ..Default::default() };
        names_and_notes(o, &mut a);
        dates(o, &class, catalogue, &mut a);
        clearances(o, &class, &mut a);
        by_class(o, &class, &mut a);
        if o.class == "LIGHTS" {
            light(o, point.and_then(|p| around.sectors.get(&place(p))).map_or(&[], Vec::as_slice), &mut a);
        }
        if ["BOY", "BCN", "LITFLT"].iter().any(|c| o.class.starts_with(c)) {
            if let Some(&t) = point.and_then(|p| around.topmarks.get(&place(p))) {
                let t = &chart.objects()[t];
                let mark = Node::default().with("topmarkDaymarkShape", t.attr("TOPSHP")).with("colour", t.attr("COLOUR"));
                if !mark.is_empty() {
                    a.complex.push(("topmark", mark));
                }
            }
        }
        // A structure in the water is a danger, on land it is not.
        if matches!(
            class.as_str(),
            "Building" | "BuiltUpArea" | "Crane" | "FortifiedStructure" | "Landmark" | "SiloTank" | "SlopeTopline" | "WindTurbine"
        ) && around.in_the_water(&shape())
        {
            a.set("inTheWater", "true");
        }
        if matches!(class.as_str(), "Obstruction" | "Wreck" | "UnderwaterAwashRock") {
            let (shoalest, deepest) = around.depths_below(&shape(), !o.attr("VALSOU").is_empty());
            if let Some(d) = deepest {
                a.set("surroundingDepth", plain(d));
            }
            a.set("defaultClearanceDepth", plain(assumed_depth(&class, o, shoalest)));
        }
        let quality = match o.first("QUAPOS") {
            3 | 4 | 6..=9 | 11 => Some("4"),
            5 => Some("5"),
            _ => None,
        };
        let feature = Feature { object: i, class, primitive: o.primitive, point, attributes: a, quality };
        // S-101 names the bridge and not its span, and an opening bridge can
        // have a fixed span.
        let named = !o.attr("OBJNAM").is_empty() || !o.attr("NOBJNM").is_empty();
        let span = feature.class.starts_with("Span");
        if span && (named || feature.class == "SpanFixed" && is_opening_bridge(o)) {
            out.push(Feature { class: "Bridge".into(), ..feature.clone() });
        }
        out.push(feature);
    }
    (out, unknown)
}

/// The attributes that S-101 only names anew.
fn named_attributes(o: &Object, class: &str, catalogue: &Catalogue) -> Vec<(String, String)> {
    let dropped = DROPPED.iter().find(|(c, _)| *c == o.class).map_or(&[][..], |(_, a)| a);
    let mut out: Vec<(String, String)> = Vec::new();
    for (name, value) in &o.attributes {
        let value = value.trim();
        if value.is_empty() || dropped.contains(&name.as_str()) {
            continue;
        }
        let value = renumber(name, value);
        for binding in catalogue.attributes_of(class, name) {
            // A ban holds in an anchorage too, even where the catalogue does
            // not foresee it, and the rules know all of them.
            let value = if binding.permitted.is_empty() || name == "RESTRN" {
                value.clone()
            } else {
                join(list(&value).filter(|v| binding.permitted.contains(v)))
            };
            if !value.is_empty() {
                out.push((binding.attribute.clone(), value));
            }
        }
    }
    out
}

fn names_and_notes(o: &Object, a: &mut Node) {
    let (name, national) = (o.attr("OBJNAM"), o.attr("NOBJNM"));
    for (name, language, usage) in [(name, "eng", "1"), (national, "und", if name.is_empty() { "1" } else { "2" })] {
        if !name.is_empty() {
            let node = Node::default().with("name", name).with("language", language).with("nameUsage", usage);
            a.complex.push(("featureName", node));
        }
    }
    for (attribute, language, part) in
        [("INFORM", "eng", "text"), ("NINFOM", "und", "text"), ("TXTDSC", "eng", "fileReference"), ("NTXTDS", "und", "fileReference")]
    {
        let value = o.attr(attribute);
        if !value.is_empty() {
            a.complex.push(("information", Node::default().with("language", language).with(part, value)));
        }
    }
}

fn dates(o: &Object, class: &str, catalogue: &Catalogue, a: &mut Node) {
    for (range, start, end) in [("fixedDateRange", "DATSTA", "DATEND"), ("periodicDateRange", "PERSTA", "PEREND")] {
        let node = Node::default().with("dateStart", date(o.attr(start))).with("dateEnd", date(o.attr(end)));
        if !node.is_empty() && catalogue.binding(class, range).is_some() {
            a.complex.push((range, node));
        }
    }
    if matches!(class, "QualityOfBathymetricData" | "QualityOfSurvey") {
        let node = Node::default().with("dateStart", o.attr("SURSTA")).with("dateEnd", o.attr("SUREND"));
        if !node.is_empty() {
            a.complex.push(("surveyDateRange", node));
        }
    }
    if class == "DredgedArea" {
        let dredged = o.attr("SORDAT");
        // A year alone is a date here.
        let year = dredged.len() == 4 && dredged.bytes().all(|b| b.is_ascii_digit());
        a.set("dredgedDate", if year { format!("{dredged}----") } else { date(dredged) });
    }
}

/// S-57 values that S-101 puts inside a complex attribute.
fn clearances(o: &Object, class: &str, a: &mut Node) {
    let gate = class == "Gate";
    let wrapped = [
        ("ORIENT", "orientation", "orientationValue"),
        ("VERCCL", "verticalClearanceClosed", "verticalClearanceValue"),
        ("VERCLR", if gate { "verticalClearanceOpen" } else { "verticalClearanceFixed" }, "verticalClearanceValue"),
        ("VERCOP", "verticalClearanceOpen", "verticalClearanceValue"),
        ("VERCSA", "verticalClearanceSafe", "verticalClearanceValue"),
        ("HORCLR", if gate { "horizontalClearanceOpen" } else { "horizontalClearanceFixed" }, "horizontalClearanceValue"),
        ("CURVEL", "speed", "speedMaximum"),
    ];
    for (attribute, outer, inner) in wrapped {
        if !o.attr(attribute).is_empty() && !(o.class == "RDOSTA" && attribute == "ORIENT") {
            a.complex.push((outer, Node::default().with(inner, o.attr(attribute))));
        }
    }
    // The rules look into these whether or not the chart has them.
    for (needed_by, outer) in
        [("TidalStreamFloodEbb", "speed"), ("SpanFixed", "verticalClearanceFixed"), ("SpanOpening", "verticalClearanceClosed")]
    {
        if class == needed_by && a.children(outer).next().is_none() {
            a.complex.push((outer, Node::default()));
        }
    }
}

fn by_class(o: &Object, class: &str, a: &mut Node) {
    match class {
        "SeabedArea" => {
            for v in list(o.attr("NATSUR")).filter(|v| matches!(v, 1..=9 | 11 | 14 | 17 | 18)) {
                a.complex.push(("surfaceCharacteristics", Node::default().with("natureOfSurface", v.to_string())));
            }
        }
        "Dolphin" => a.set("categoryOfDolphin", o.attr("CATMOR")),
        "ShorelineConstruction" if o.class == "MORFAC" => a.set("categoryOfShorelineConstruction", "23"),
        "CableSubmarine" if o.class == "MORFAC" => a.set("categoryOfCable", "9"),
        "Obstruction" if o.class == "VEGATN" => a.set("categoryOfObstruction", "23"),
        "Obstruction" if o.note("Active submarine volcano") => a.set("categoryOfObstruction", "21"),
        "OffshoreProductionArea" => {
            a.named.retain(|(n, _)| n != "categoryOfOffshoreProductionArea");
            a.set("categoryOfOffshoreProductionArea", match o.first("CATPRA") {
                9 => "1",
                8 => "4",
                _ => "",
            });
        }
        "VirtualAISAidToNavigation" => a.set("virtualAISAidToNavigationType", virtual_aid(o).unwrap_or_default()),
        "MooringArea" => a.set("categoryOfMooringArea", "1"),
        "DistanceMark" => a.set("distanceMarkVisible", if o.first("CATDIS") > 1 { "true" } else { "false" }),
        "Landmark" if o.class == "CTRPNT" => a.set("categoryOfLandmark", match o.first("CATCTR") {
            1 => "22",
            5 => "23",
            _ => "",
        }),
        "Bridge" | "SpanFixed" | "SpanOpening" if class == "SpanOpening" || is_opening_bridge(o) => {
            a.set("openingBridge", "true")
        }
        "LocalMagneticAnomaly" => {
            // Minutes in S-57, degrees in S-101.
            let degrees = o.number("VALLMA").map_or(String::new(), |v| plain((v / 60.0 * 1e4).round() / 1e4));
            a.complex.push(("valueOfLocalMagneticAnomaly", Node::default().with("magneticAnomalyValue", degrees)));
        }
        "QualityOfBathymetricData" => survey_quality(o, a),
        _ => {}
    }
}

/// M_QUAL: how well the seabed was surveyed. The errors of each zone are
/// those of S-57 Appendix B.1 (CATZOC).
fn survey_quality(o: &Object, a: &mut Node) {
    let zone = o.first("CATZOC");
    let assessed = (1..=5).contains(&zone);
    a.set("dataAssessment", if assessed { "1" } else { "3" });
    a.set("categoryOfTemporalVariation", if assessed { "5" } else { "6" });
    if assessed {
        let full = if zone <= 2 { "true" } else { "false" };
        a.set("fullSeafloorCoverageAchieved", full);
        let found = Node::default().with("significantFeaturesDetected", full).with("leastDepthOfDetectedFeaturesMeasured", full);
        a.complex.push(("featuresDetected", found));
    }
    // Position: fixed, by depth. Depth: fixed, by depth.
    let errors = match zone {
        1 => ["5", "0.05", "0.5", "0.01"],
        2 => ["20", "", "1.0", "0.02"],
        3 => ["50", "", "1.0", "0.02"],
        4 => ["500", "", "2.0", "0.05"],
        _ => [""; 4],
    };
    let mut confidence = Node::default();
    if (1..=6).contains(&zone) {
        confidence.set("categoryOfZoneOfConfidenceInData", zone.to_string());
    }
    for (name, charted, [fixed, by_depth]) in [
        ("horizontalPositionUncertainty", o.attr("POSACC"), [errors[0], errors[1]]),
        ("verticalUncertainty", o.attr("SOUACC"), [errors[2], errors[3]]),
    ] {
        let node = if charted.is_empty() {
            Node::default().with("uncertaintyFixed", fixed).with("uncertaintyVariableFactor", by_depth)
        } else {
            Node::default().with("uncertaintyFixed", charted)
        };
        if !node.is_empty() {
            confidence.complex.push((name, node));
        }
    }
    a.complex.push(("zoneOfConfidence", confidence));
}

fn light(o: &Object, at_this_place: &[Sector], a: &mut Node) {
    let rhythm = Node::default()
        .with("lightCharacteristic", o.attr("LITCHR"))
        .with("signalGroup", o.attr("SIGGRP"))
        .with("signalPeriod", o.attr("SIGPER"));
    let sector = Sector::of(o);
    if sector.is_some() || is_directional(o) {
        let mut shown = Node::default()
            .with("colour", o.attr("COLOUR"))
            .with("valueOfNominalRange", o.attr("VALNMR"))
            .with("lightVisibility", o.attr("LITVIS"));
        if let Some(own) = sector {
            let bearing = |a| Node::default().with("sectorBearing", o.attr(a));
            let limits = Node::default().holding("sectorLimitOne", bearing("SECTR1")).holding("sectorLimitTwo", bearing("SECTR2"));
            shown.complex.push(("sectorLimit", limits));
            // The narrower of two overlapping sectors is drawn further out.
            if at_this_place.iter().any(|other| other.width > own.width + 1e-6 && own.overlaps(other)) {
                shown.set("sectorArcExtension", "true");
            }
        } else {
            let mut direction = Node::default().holding("orientation", Node::default().with("orientationValue", o.attr("ORIENT")));
            if o.has("CATLIT", 16) {
                direction.set("moireEffect", "true");
            }
            shown.complex.push(("directionalCharacter", direction));
        }
        a.complex.push(("sectorCharacteristics", rhythm.clone().holding("lightSector", shown)));
    }
    if !rhythm.is_empty() {
        a.complex.push(("rhythmOfLight", rhythm));
    }
    if o.number("VALNMR").is_some_and(|range| range >= 10.0) {
        a.set("majorLight", "true");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(class: &str, attributes: &[(&str, &str)]) -> Object {
        Object {
            class: class.into(),
            primitive: Primitive::Point,
            attributes: attributes.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect(),
            edges: vec![],
        }
    }

    /// S-52 PresLib 4.0, 13.2.3 (DEPVAL02), 13.2.5 (OBSTRN07) and 13.2.20
    /// (WRECKS05), in water of 30 m.
    #[test]
    fn a_danger_of_unknown_depth_is_taken_for_shallow_unless_the_chart_says_otherwise() {
        let depth = |class: &str, a: &[(&str, &str)]| assumed_depth(class, &object("X", a), Some(30.0));
        assert_eq!(depth("Obstruction", &[("WATLEV", "3"), ("EXPSOU", "1")]), 30.0, "no shoaler than the water");
        assert_eq!(depth("Obstruction", &[("WATLEV", "3"), ("EXPSOU", "2")]), 0.1, "shoaler than the water");
        assert_eq!(depth("UnderwaterAwashRock", &[("WATLEV", "5")]), 0.0, "awash");
        assert_eq!(depth("UnderwaterAwashRock", &[("WATLEV", "4")]), -15.0, "covers and uncovers");
        assert_eq!(depth("Obstruction", &[]), -15.0, "nothing is known");
        assert_eq!(depth("Wreck", &[("CATWRK", "1"), ("WATLEV", "3")]), 20.1, "not dangerous");
        assert_eq!(depth("Wreck", &[("CATWRK", "2"), ("WATLEV", "3")]), -15.0, "dangerous");
        // A wreck in 100 m, that can stand 66 m high.
        assert_eq!(assumed_depth("Wreck", &object("X", &[("CATWRK", "1")]), Some(100.0)), 34.0);
    }

    /// S-57 Appendix B.1 dates, S-100 Part 1 truncated dates.
    #[test]
    fn dates_get_eight_places() {
        assert_eq!(date("20240506"), "20240506");
        assert_eq!(date("202405"), "202405--");
        assert_eq!(date("--0401"), "----0401");
        assert_eq!(date("--04"), "----04--");
        for bad in ["", "2024", "20241301", "--0432", "about May"] {
            assert_eq!(date(bad), "", "{bad:?}");
        }
    }

    /// S-65 Annex B: values that have another number in S-101, or none.
    #[test]
    fn values_get_their_s101_numbers() {
        assert_eq!(renumber("CATCBL", "4"), "10");
        assert_eq!(renumber("CATCBL", "1"), "1");
        assert_eq!(renumber("TECSOU", "1,6,14"), "1,17");
        assert_eq!(renumber("QUASOU", "5"), "");
        assert_eq!(renumber("CONRAD", "1"), "true");
        assert_eq!(renumber("COLOUR", "3,1"), "3,1");
    }

    #[test]
    fn sectors_can_cross_north() {
        let sector = |from: &str, to: &str| Sector::of(&object("LIGHTS", &[("SECTR1", from), ("SECTR2", to)]));
        let north = sector("350", "20").unwrap();
        assert_eq!((north.start, north.width), (350.0, 30.0));
        assert!(north.overlaps(&sector("10", "40").unwrap()) && sector("10", "40").unwrap().overlaps(&north));
        assert!(!north.overlaps(&sector("20", "350").unwrap()), "they only touch");
        assert!(sector("0", "360").is_none(), "an all round light has no sector");
    }
}
