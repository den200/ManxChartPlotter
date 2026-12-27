//! Free S-57 charts drawn by the IHO's own S-101 rules (the `s101` crate),
//! beside Manx's S-52 engine, to compare the two.
//!
//! Needs the IHO files that `tools/fetch_s101.sh` downloads. The o-charts
//! never come here: their licence is for software derived from OpenCPN.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use s101::symbols::{colours, Colours, Drawings, Symbol};
use s101::{Draw, Item, Object, Primitive, Rules, Settings};

use crate::s52::settings::{metres, DepthShadeMode, DepthUnit};
use crate::s52::{DisplayCategory, S52Engine};
use crate::senc::{s57_code_to_acronym, AttributeValue, ChartData, FeatureType};

const FOLDER: &str = "s101/iho";

/// The bridge clearance that is safe, in metres: S-101's own default. Manx
/// has no setting for it.
const SAFETY_HEIGHT: f64 = 20.0;

/// Charts whose drawing is kept. A screen shows a few.

/// The viewing group of dredged areas, and that of the depths among texts:
/// the name of the area is not one.
pub const DREDGED_AREA: u32 = 13030;
const DEPTH_TEXT: u32 = 11;

/// What to draw for a chart.
pub struct Drawn {
    /// By the number of the feature in the chart.
    pub features: Vec<Vec<Item>>,
    /// Chart edge → the highest priority of a line along it. S-100 9-11.1.7:
    /// where objects share an edge, only that line is drawn.
    edges: HashMap<u32, u8>,
    /// What the rules complained of.
    pub complaints: Vec<String>,
}

impl Drawn {
    /// Whether a line of this priority gives way to another along `edge`.
    pub fn gives_way(&self, edge: u32, priority: u8) -> bool {
        self.edges.get(&edge).is_some_and(|&p| p > priority)
    }
}

fn rules() -> Option<&'static Rules> {
    static RULES: OnceLock<Option<Rules>> = OnceLock::new();
    RULES
        .get_or_init(|| Rules::load(Path::new(FOLDER)).map_err(|e| log::warn!("no S-101 drawing: {e}")).ok())
        .as_ref()
}

/// Whether the IHO files are there.
pub fn available() -> bool {
    static THERE: OnceLock<bool> = OnceLock::new();
    *THERE.get_or_init(|| Path::new(FOLDER).join("feature_catalogue.xml").is_file())
}

/// Before the name of an IHO drawing, which often has an S-52 namesake.
pub const PREFIX: &str = "s101/";

/// The IHO's symbols, line styles and patterns.
pub fn drawings() -> Option<&'static Drawings> {
    static DRAWINGS: OnceLock<Option<Drawings>> = OnceLock::new();
    DRAWINGS
        .get_or_init(|| {
            let load = || Drawings::load(Path::new(FOLDER)).map_err(|e| log::warn!("no S-101 symbols: {e}")).ok();
            available().then(load).flatten()
        })
        .as_ref()
}

/// The see-through fills of the rules: colour and transparency.
const TINTS: [(&str, f64); 3] = [("CHGRF", 0.5), ("NODTA", 0.5), ("TRFCF", 0.75)];

/// The name of a see-through fill among the patterns, which is how Manx
/// draws one. `None` when the colour hides what is below.
pub fn tint_name(colour: &str, transparency: f64) -> Option<String> {
    (transparency > 0.0).then(|| format!("{PREFIX}{colour},{transparency}"))
}

/// Name, colour and a patch of each see-through fill.
pub fn tints(colours: &Colours, size: u32) -> Vec<(String, &'static str, s101::symbols::Picture)> {
    let patch = |(colour, transparency): (&'static str, f64)| {
        let [r, g, b] = *colours.get(colour)?;
        let pixel = [r, g, b, ((1.0 - transparency) * 255.0).round() as u8];
        let rgba = pixel.repeat((size * size) as usize);
        Some((tint_name(colour, transparency)?, colour, s101::symbols::Picture { size: [size; 2], rgba }))
    };
    TINTS.into_iter().filter_map(patch).collect()
}

/// The colours of the IHO's symbols in one of Manx's palettes.
pub fn palette(name: &str) -> Colours {
    let name = match name {
        "DUSK" => "dusk",
        "NIGHT" => "night",
        _ => "day",
    };
    colours(Path::new(FOLDER), name).map_err(|e| log::warn!("no S-101 colours: {e}")).unwrap_or_default()
}

/// One millimetre in the units of S-52 drawings.
const HPGL_PER_MM: f64 = 100.0;

/// The IHO's line styles in the form of the S-52 ones: strokes of a pen, in
/// hundredths of a millimetre.
pub fn line_styles() -> Vec<crate::s52::lc::LineStyleSymbol> {
    let Some(drawings) = drawings() else { return Vec::new() };
    let convert = |(name, style): &(String, s101::symbols::LineStyle)| {
        let (interval, symbols) = shortest_repeat(style);
        let mut hpgl = String::new();
        let mut run = |points: &[[f64; 2]], width: f64| {
            let at = |p: &[f64; 2]| p.map(|v| (v * HPGL_PER_MM).round() as i32);
            for (i, [x, y]) in points.iter().map(at).enumerate() {
                match i {
                    0 => hpgl += &format!("SW{};PU{x},{y};", (width / 0.32).round().max(1.0)),
                    _ => hpgl += &format!("PD{x},{y};"),
                }
            }
        };
        for [start, length] in &style.dashes {
            run(&[[*start, 0.0], [start + length, 0.0]], style.width);
        }
        for (symbol, place) in symbols {
            for shape in drawings.symbol(symbol).iter().flat_map(|s| &s.shapes) {
                let width = shape.stroke.as_ref().map_or(0.32, |s| s.1);
                for path in &shape.paths {
                    let moved = |p: &[f64; 2]| [p[0] + place, p[1]];
                    let points: Vec<_> = path.iter().map(moved).collect();
                    // A circle is eight strokes, or one dot when it is full.
                    match (points.len(), &shape.fill) {
                        (33, Some(_)) => {
                            let dot = [(points[0][0] + points[16][0]) / 2.0, points[0][1]];
                            run(&[dot, [dot[0] + 0.01, dot[1]]], points[0][0] - points[16][0]);
                        }
                        (33, None) => run(&points.iter().step_by(4).copied().collect::<Vec<_>>(), width),
                        _ => run(&points, width),
                    }
                }
            }
        }
        crate::s52::lc::LineStyleSymbol {
            name: format!("{PREFIX}{name}"),
            rcid: 0,
            width: (interval * HPGL_PER_MM).round() as u32,
            height: 0,
            origin_x: 0,
            origin_y: 0,
            pivot_x: 0,
            pivot_y: 0,
            description: String::new(),
            hpgl,
            color_ref: style.colour.clone(),
        }
    };
    drawings.line_styles.iter().map(convert).collect()
}

/// A line made only of symbols often lists many rounds of the same few: the
/// first round says it all.
fn shortest_repeat(style: &s101::symbols::LineStyle) -> (f64, &[(String, f64)]) {
    let all = &style.symbols;
    for n in 1..=all.len() / 2 {
        let step = all[n].1 - all[0].1;
        let repeats = |i: usize| all[i].0 == all[i - n].0 && (all[i].1 - all[i - n].1 - step).abs() < 0.01;
        if style.dashes.is_empty() && step > 0.0 && (n..all.len()).all(repeats) {
            return (step, &all[..n]);
        }
    }
    (style.interval, all)
}

/// A picture of an IHO symbol, `oversampled` pixels for each of the
/// `pixels_per_mm` it is shown at: size as shown, pivot from the lower left
/// corner in parts of the size, and the pixels.
pub fn picture(
    symbol: &Symbol,
    colours: &Colours,
    pixels_per_mm: f64,
    oversampled: u32,
) -> ([u32; 2], [f32; 2], s101::symbols::Picture) {
    let [left, top, right, bottom] = symbol.bounds();
    // Whole pixels, with a little room for the soft edge.
    let size = [right - left, bottom - top].map(|mm| (mm * pixels_per_mm + 0.5).ceil().max(1.0) as u32);
    let corner = [
        (left + right - size[0] as f64 / pixels_per_mm) / 2.0,
        (top + bottom - size[1] as f64 / pixels_per_mm) / 2.0,
    ];
    let pivot = [
        (-corner[0] * pixels_per_mm / size[0] as f64) as f32,
        (1.0 + corner[1] * pixels_per_mm / size[1] as f64) as f32,
    ];
    let scale = pixels_per_mm * oversampled as f64;
    (size, pivot, symbol.picture(colours, corner, size.map(|s| s * oversampled), scale))
}

/// Puts pictures below what `sheet` holds, in rows, and says where each went.
pub fn extend_sheet(sheet: &mut image::RgbaImage, pictures: &[&s101::symbols::Picture]) -> Vec<[u32; 4]> {
    let (width, height) = sheet.dimensions();
    let (mut x, mut y, mut row) = (0, height, 0);
    let places: Vec<[u32; 4]> = pictures
        .iter()
        .map(|p| {
            let [w, h] = p.size;
            if x + w > width {
                (x, y, row) = (0, y + row, 0);
            }
            let place = [x, y, w, h];
            // A pixel between two pictures, so that neither shows in the other.
            (x, row) = (x + w + 1, row.max(h + 1));
            place
        })
        .collect();
    let mut larger = std::mem::take(sheet).into_raw();
    larger.resize((width * (y + row) * 4) as usize, 0);
    for (picture, [x, y, w, _]) in pictures.iter().zip(&places) {
        for (i, line) in picture.rgba.chunks_exact((w * 4) as usize).enumerate() {
            let at = (((y + i as u32) * width + x) * 4) as usize;
            larger[at..at + line.len()].copy_from_slice(line);
        }
    }
    *sheet = image::RgbaImage::from_raw(width, y + row, larger).expect("the size was made to fit");
    places
}

pub fn category(item: &Item) -> DisplayCategory {
    match item.groups.first().map(|g| g / 10_000) {
        Some(1) => DisplayCategory::Displaybase,
        Some(2) => DisplayCategory::Standard,
        _ => DisplayCategory::Other,
    }
}

/// S-101 has priorities of 0 to 30, three to each one of S-52.
pub fn priority(item: &Item) -> u8 {
    (item.priority / 3).min(9)
}

/// An item as S-52 writes it, for `manx --dump-ir`.
pub fn to_s52(item: &Item) -> String {
    let line = |s: &s101::Stroke| format!("LS({:?},{:.0},{})", s.kind, s.width / 0.32, s.colour);
    match &item.draw {
        Draw::Fill { colour, .. } => format!("AC({colour})"),
        Draw::Pattern(name) => format!("AP({name})"),
        Draw::Stroke { stroke, edges } if edges.is_empty() => line(stroke),
        Draw::Stroke { stroke, .. } => format!("{} on some edges", line(stroke)),
        Draw::LineStyle(name) => format!("LC({name})"),
        Draw::Symbol { name, .. } => format!("SY({name})"),
        Draw::Text(text) => format!("TX('{}')", text.text),
        Draw::Ray { stroke, .. } | Draw::Arc { stroke, .. } => format!("CA({})", line(stroke)),
    }
}

/// Whether the mariner has this switched on.
fn is_shown(item: &Item, class: &str, engine: &S52Engine, today: Option<&str>) -> bool {
    let s = &engine.settings;
    // Extras that S-52 leaves off until asked for, and Manx has no switch
    // for: the shallow water pattern, "more information" and "has a date".
    // The label of the safety contour (90030) is that of the contour itself.
    if item.groups.iter().any(|g| matches!(g, 90000 | 90020 | 90021 | 90022 | 90030)) {
        return false;
    }
    if today.is_some_and(|day| !item.is_there_on(day)) {
        return false;
    }
    match class {
        "M_QUAL" => s.show_quality_of_data,
        _ if class.starts_with("M_") && category(item) == DisplayCategory::Other => s.show_meta_objects,
        _ => s.should_show(category(item)),
    }
}

/// A chart as the rules read it.
struct Cell<'a> {
    chart: &'a ChartData,
    objects: Vec<Object>,
}

impl<'a> Cell<'a> {
    fn new(chart: &'a ChartData) -> Self {
        let objects = chart
            .features
            .iter()
            .map(|f| {
                let refs = match f.feature_type {
                    FeatureType::Area => f.area_geometry.as_ref().map(|g| &g.edge_refs),
                    FeatureType::Line => f.line_geometry.as_ref().map(|g| &g.edge_refs),
                    _ => None,
                };
                Object {
                    class: s57_code_to_acronym(f.type_code).into(),
                    primitive: match f.feature_type {
                        FeatureType::Point | FeatureType::Multipoint => Primitive::Point,
                        FeatureType::Line => Primitive::Line,
                        FeatureType::Area => Primitive::Area,
                    },
                    attributes: f
                        .attributes
                        .iter()
                        .map(|(name, value)| {
                            let value = match value {
                                AttributeValue::Integer(v) => v.to_string(),
                                AttributeValue::Float(v) => v.to_string(),
                                AttributeValue::String(v) => v.clone(),
                            };
                            (name.to_owned(), value)
                        })
                        .collect(),
                    edges: refs.into_iter().flatten().map(|e| e.index()).collect(),
                }
            })
            .collect();
        Self { chart, objects }
    }
}

impl s101::Chart for Cell<'_> {
    fn objects(&self) -> &[Object] {
        &self.objects
    }

    fn parts(&self, object: usize) -> Vec<Vec<[f64; 2]>> {
        let f = &self.chart.features[object];
        let edges = &self.chart.edge_table;
        if let Some(p) = &f.point_geometry {
            let (rx, ry) = crate::tiles::latlon_to_mercator(self.chart.header.ref_lat, self.chart.header.ref_lon);
            let (x, y) = crate::tiles::latlon_to_mercator(p.x, p.y);
            return vec![vec![[x - rx, y - ry]]];
        }
        let lines = match (&f.area_geometry, &f.line_geometry) {
            (Some(g), _) => g.resolve_closed_rings(edges),
            (_, Some(g)) => g.resolve(edges),
            _ => Vec::new(),
        };
        lines.into_iter().map(|line| line.into_iter().map(|p| p.map(f64::from)).collect()).collect()
    }
}

fn settings_for(engine: &S52Engine) -> Settings {
    let s = &engine.settings;
    Settings {
        safety_depth: metres(s.safety_depth),
        // S-52 and S-101 both take the next deeper contour that the chart has.
        // The rules find the line in the chart that bounds the water of this depth.
        safety_contour: metres(s.safety_contour),
        shallow_contour: metres(s.shallow_contour),
        deep_contour: metres(s.deep_contour),
        safety_height: SAFETY_HEIGHT,
        four_shades: s.depth_shade_mode == DepthShadeMode::FourShades,
        plain_boundaries: !s.symbolized_boundaries,
        simplified_symbols: s.simplified_points,
    }
}

/// The day on board, `20261225`. `None` when the clock is plainly wrong, as
/// on a Pi that has not found the time yet: then no season is over.
pub fn today(now: chrono::DateTime<chrono::Local>) -> Option<String> {
    use chrono::Datelike;
    (now.year() >= 2026).then(|| now.format("%Y%m%d").to_string())
}

/// Makes a text of the rules short enough for a chart.
fn tidy(text: &mut String, is_dredged_depth: bool, feature: &crate::senc::Feature, engine: &S52Engine) {
    // "by" and "bn" before the names of buoys and beacons say what the
    // symbol shows.
    if let Some(name) = text.strip_prefix("by ").or(text.strip_prefix("bn ")) {
        *text = name.to_owned();
    }
    // `4.7m (20250421)`: the year will do, and the depth in the mariner's
    // unit, like the soundings beside it.
    if let (true, Some(depth)) = (is_dredged_depth, feature.attribute_float("DRVAL1")) {
        let info = crate::s52::sndfrm02(depth, feature, &engine.settings);
        let tenths = info.decimal_digit.map(|d| format!(".{d}")).unwrap_or_default();
        let sign = if depth < 0.0 { "-" } else { "" };
        let unit = match engine.settings.depth_unit {
            DepthUnit::Meters => "m",
            DepthUnit::Feet => "ft",
            DepthUnit::Fathoms => "fm",
        };
        let year = text.split_once('(').and_then(|(_, date)| date.get(..4)).map(|y| format!(" ({y})")).unwrap_or_default();
        *text = format!("{sign}{}{tenths} {unit}{year}", info.whole_part);
    }
}

/// Runs the rules over a chart, for a day or for any.
pub fn draw(chart: &ChartData, engine: &S52Engine, today: Option<&str>) -> Option<Drawn> {
    let cell = Cell::new(chart);
    let drawn = crate::guard::caught("the S-101 rules", || rules()?.draw(&cell, &settings_for(engine)).map_err(|e| log::warn!("{e}")).ok());
    let mut drawn = drawn.ok().flatten()?;
    let mut edges: HashMap<u32, u8> = HashMap::new();
    for (i, items) in drawn.objects.iter_mut().enumerate() {
        let object = &cell.objects[i];
        items.retain(|item| is_shown(item, &object.class, engine, today));
        for item in items.iter_mut() {
            let is_dredged_depth = [DREDGED_AREA, DEPTH_TEXT].iter().all(|g| item.groups.contains(g));
            if let Draw::Text(text) = &mut item.draw {
                tidy(&mut text.text, is_dredged_depth, &chart.features[i], engine);
            }
        }
        for item in items.iter() {
            let along = match &item.draw {
                Draw::Stroke { edges, .. } if !edges.is_empty() => edges,
                Draw::Stroke { .. } | Draw::LineStyle(_) => &object.edges,
                _ => continue,
            };
            // A line that goes away when zoomed out must not take the one
            // below it along.
            if item.at_every_scale || chart.features[i].scamin().is_none() {
                for &e in along {
                    let highest = edges.entry(e).or_default();
                    *highest = (*highest).max(item.priority);
                }
            }
        }
    }
    if let Some(first) = drawn.complaints.first() {
        log::warn!("S-101 rules: {} complaints, the first: {first}", drawn.complaints.len());
    }
    Some(Drawn { features: drawn.objects, edges, complaints: drawn.complaints })
}

type Slot = Arc<OnceLock<Option<Arc<Drawn>>>>;

/// The charts that are drawn already, as long as they are loaded, for one
/// set of settings. By the chart itself and not its file: an update brings
/// another chart under the same name.
static KEPT: Mutex<Vec<(Weak<ChartData>, String, Slot)>> = Mutex::new(Vec::new());

/// What to draw for a chart, kept for the next tile. `None` leaves the chart
/// to the S-52 engine.
pub fn drawn(chart: &Arc<ChartData>, engine: &S52Engine) -> Option<Arc<Drawn>> {
    if !engine.settings.s101 || !available() {
        return None;
    }
    let settings = format!("{:?}", engine.settings);
    let slot = {
        let mut kept = KEPT.lock().unwrap();
        kept.retain(|(c, s, _)| c.strong_count() > 0 && *s == settings);
        let found = kept.iter().find(|(c, ..)| std::ptr::eq(c.as_ptr(), Arc::as_ptr(chart)));
        found.map(|k| Arc::clone(&k.2)).unwrap_or_else(|| {
            let slot = Slot::default();
            kept.push((Arc::downgrade(chart), settings, Arc::clone(&slot)));
            slot
        })
    };
    slot.get_or_init(|| draw(chart, engine, engine.settings.today.as_deref()).map(Arc::new)).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_of_the_same_symbols_is_cut_to_one_round() {
        use s101::symbols::LineStyle;
        let symbols = |all: &[(&str, f64)]| all.iter().map(|(n, p)| (n.to_string(), *p)).collect::<Vec<_>>();
        let style = LineStyle {
            interval: 30.2,
            symbols: symbols(&[("A", 2.0), ("B", 4.0), ("A", 6.0), ("B", 8.0), ("A", 10.0)]),
            ..Default::default()
        };
        assert_eq!(shortest_repeat(&style), (4.0, &style.symbols[..2]));
        let uneven = LineStyle { symbols: symbols(&[("A", 2.0), ("A", 4.0), ("A", 7.0)]), ..style };
        assert_eq!(shortest_repeat(&uneven).0, 30.2);
    }

    /// The point of the symbol that stands on the chart must be where the
    /// pivot says: a dot there, and a bar far off to the upper right.
    #[test]
    fn the_pivot_is_the_origin_of_the_drawing() {
        let svg = r#"<svg><circle class="fCHBLK" cx="0" cy="0" r="0.5"/><path d="M 1,-9 L 4,-9" class="sCHRED"/></svg>"#;
        let colours = [("CHBLK".to_string(), [0, 0, 0]), ("CHRED".to_string(), [255, 0, 0])].into();
        let (size, pivot, picture) = picture(&Symbol::parse(svg).unwrap(), &colours, 3.125, 4);
        assert_eq!(picture.size, size.map(|s| s * 4));
        let [w, h] = picture.size.map(|s| s as f32);
        let (x, y) = ((pivot[0] * w) as u32, ((1.0 - pivot[1]) * h) as u32);
        let at = ((y * picture.size[0] + x) * 4) as usize;
        assert_eq!(picture.rgba[at..at + 4], [0, 0, 0, 255]);
    }

    #[test]
    fn pictures_go_below_the_sheet_and_not_over_each_other() {
        let mut sheet = image::RgbaImage::from_pixel(10, 4, image::Rgba([9; 4]));
        let picture = |w: u32, h: u32, c: u8| s101::symbols::Picture { size: [w, h], rgba: vec![c; (w * h * 4) as usize] };
        let all = [picture(6, 3, 1), picture(3, 2, 2), picture(5, 1, 3)];
        let places = extend_sheet(&mut sheet, &all.iter().collect::<Vec<_>>());
        assert_eq!(sheet.get_pixel(9, 3).0, [9; 4], "the old part stays");
        for (i, [x, y, w, h]) in places.into_iter().enumerate() {
            for (px, py) in (x..x + w).flat_map(|px| (y..y + h).map(move |py| (px, py))) {
                assert_eq!(sheet.get_pixel(px, py).0, [i as u8 + 1; 4]);
            }
        }
    }

    /// Every drawing the rules can name must be there. A part of the lines
    /// would be lost past the shader's limit.
    #[test]
    #[ignore = "needs the IHO files: tools/fetch_s101.sh"]
    fn the_iho_drawings_all_fit() {
        let drawings = drawings().unwrap();
        assert!(drawings.symbols.len() > 700 && drawings.patterns.len() == 25);
        for (name, pattern) in &drawings.patterns {
            assert!(drawings.symbol(&pattern.symbol).is_some(), "{name}");
        }
        for (name, style) in &drawings.line_styles {
            assert!(style.symbols.iter().all(|(s, _)| drawings.symbol(s).is_some()), "{name}");
        }
        for style in line_styles() {
            let strokes = style.parse_hpgl().segments.len();
            assert!((1..=crate::render::lc_pattern::MAX_LC_SEGMENTS as usize).contains(&strokes), "{}: {strokes}", style.name);
        }
    }

    /// The rules must take every object of real charts. Needs
    /// `tools/fetch_s101.sh`: run with `--ignored`.
    #[test]
    #[ignore = "needs the IHO files: tools/fetch_s101.sh"]
    fn the_rules_draw_a_real_chart_without_complaint() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/s57-harbour/US5BOSBE.000");
        let cell = crate::s57::cell::Cell::open(&path).unwrap();
        let chart = ChartData::parse(crate::s57::senc_encode::encode(&cell)).unwrap();
        let engine = S52Engine::load("assets/s52/chartsymbols.xml").unwrap();
        let start = std::time::Instant::now();
        let drawn = draw(&chart, &engine, None).expect("the IHO files are there");
        eprintln!("{} features in {:?}", chart.features.len(), start.elapsed());
        assert_eq!(drawn.complaints, Vec::<String>::new());
        assert!(drawn.features.iter().filter(|f| !f.is_empty()).count() > chart.features.len() / 2);
        // The name of a dredged area is not its depth over again.
        let texts = |f: &Vec<Item>| f.iter().filter_map(|i| if let Draw::Text(t) = &i.draw { Some(t.text.clone()) } else { None }).collect::<Vec<_>>();
        let mut named = 0;
        for (f, items) in chart.features.iter().zip(&drawn.features).filter(|(f, _)| s57_code_to_acronym(f.type_code) == "DRGARE") {
            if let Some(name) = f.attribute_str("OBJNAM") {
                assert_eq!(texts(items).iter().filter(|t| t.ends_with(" m") || t.contains(" m (")).count(), 1, "{:?}", texts(items));
                assert!(texts(items).iter().any(|t| t == name), "{:?}", texts(items));
                named += 1;
            }
        }
        assert!(named > 0);
    }

    /// An update puts another chart at the same place, with other objects.
    #[test]
    #[ignore = "needs the IHO files: tools/fetch_s101.sh"]
    fn a_new_edition_gets_a_new_drawing() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/s57-harbour/US5BOSBE.000");
        let senc = crate::s57::senc_encode::encode(&crate::s57::cell::Cell::open(&path).unwrap());
        let mut engine = S52Engine::load("assets/s52/chartsymbols.xml").unwrap();
        engine.settings.s101 = true;
        let old = Arc::new(ChartData::parse(senc.clone()).unwrap());
        let first = drawn(&old, &engine).unwrap();
        assert!(Arc::ptr_eq(&first, &drawn(&old, &engine).unwrap()), "kept for the next tile");
        let mut new = ChartData::parse(senc).unwrap();
        new.features.truncate(100);
        assert_eq!(drawn(&Arc::new(new), &engine).unwrap().features.len(), 100);
        assert_eq!(first.features.len(), old.features.len());
    }

    #[test]
    fn a_wrong_clock_hides_nothing() {
        use chrono::TimeZone;
        let at = |year| chrono::Local.with_ymd_and_hms(year, 7, 1, 12, 0, 0).unwrap();
        assert_eq!(today(at(1970)), None);
        assert_eq!(today(at(2027)).as_deref(), Some("20270701"));
    }

    /// 4.7 m is 15.4 ft and 2.57 fathoms.
    #[test]
    fn texts_are_short_and_in_the_mariners_unit() {
        let mut engine = S52Engine::load("assets/s52/chartsymbols.xml").unwrap();
        let mut area = crate::senc::Feature {
            type_code: 46,
            object_class: crate::senc::ObjectClass::Other,
            feature_type: FeatureType::Area,
            attributes: Default::default(),
            area_geometry: None,
            point_geometry: None,
            line_geometry: None,
            multipoint_geometry: None,
        };
        area.attributes.insert("DRVAL1", AttributeValue::Float(4.7));
        for (unit, text) in [(DepthUnit::Meters, "4.7 m (2025)"), (DepthUnit::Feet, "15 ft (2025)"), (DepthUnit::Fathoms, "2.5 fm (2025)")] {
            engine.settings.depth_unit = unit;
            let mut label = "4.7m (20250421)".to_owned();
            tidy(&mut label, true, &area, &engine);
            assert_eq!(label, text);
        }
        for (long, short) in [("by Middelgrund N", "Middelgrund N"), ("bn 7", "7"), ("Byfjorden", "Byfjorden"), ("Basin (North)", "Basin (North)")] {
            let mut name = long.to_owned();
            tidy(&mut name, false, &area, &engine);
            assert_eq!(name, short);
        }
    }

    /// Every see-through fill that the rules name must have its patch.
    #[test]
    #[ignore = "needs the IHO files: tools/fetch_s101.sh"]
    fn every_see_through_fill_is_known() {
        let mut found = 0;
        for file in std::fs::read_dir(Path::new(FOLDER).join("Rules")).unwrap() {
            let rules = std::fs::read(file.unwrap().path()).unwrap();
            for fill in String::from_utf8_lossy(&rules).split("ColorFill:").skip(1) {
                let end = fill.find(|c: char| !(c.is_ascii_alphanumeric() || ",.".contains(c))).unwrap_or(fill.len());
                if let Some((colour, transparency)) = fill[..end].split_once(',') {
                    let name = tint_name(colour, transparency.parse().unwrap()).unwrap();
                    assert!(crate::render::pattern_id_from_name(&name).is_some(), "{name}");
                    found += 1;
                }
            }
        }
        assert!(found >= 4, "{found}");
    }
}
