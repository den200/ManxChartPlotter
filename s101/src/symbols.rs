//! The IHO's drawings: symbols (SVG), line styles and area patterns (XML).
//!
//! The symbols use a small part of SVG: straight paths, boxes and circles, coloured
//! by classes such as `sCHBLK` (stroke in chart black) and `fCHRED` (fill in
//! chart red). Lengths are in millimetres, y points down, and (0, 0) is the
//! point that stands on the chart.

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use quick_xml::events::{BytesStart, Event};

type Point = [f64; 2];

/// Colour token → red, green, blue.
pub type Colours = HashMap<String, [u8; 3]>;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Shape {
    pub paths: Vec<Vec<Point>>,
    pub fill: Option<String>,
    /// Colour and width.
    pub stroke: Option<(String, f64)>,
    pub opacity: f64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Symbol {
    pub shapes: Vec<Shape>,
}

/// A symbol in pixels: red, green, blue, alpha.
#[derive(Debug, Clone, PartialEq)]
pub struct Picture {
    pub size: [u32; 2],
    pub rgba: Vec<u8>,
}

/// A line of dashes and symbols that repeats every `interval` millimetres.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct LineStyle {
    pub interval: f64,
    pub width: f64,
    pub colour: String,
    /// Start and length.
    pub dashes: Vec<[f64; 2]>,
    /// Name and place.
    pub symbols: Vec<(String, f64)>,
}

/// A symbol repeated at every whole step of `across` and `down`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Pattern {
    pub symbol: String,
    pub across: Point,
    pub down: Point,
}

fn attribute(tag: &BytesStart, name: &str) -> Option<String> {
    let a = tag.try_get_attribute(name).ok()??;
    Some(a.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok()?.into_owned())
}

/// The straight lines of an SVG path: `M`, `L`, `h` and `Z`.
fn path(d: &str) -> Result<Vec<Vec<Point>>, String> {
    let spaced: String = d.chars().flat_map(|c| if c.is_alphabetic() { vec![' ', c, ' '] } else { vec![c] }).collect();
    let mut words = spaced.split([' ', ',', '\n', '\r', '\t']).filter(|w| !w.is_empty()).peekable();
    let mut paths: Vec<Vec<Point>> = Vec::new();
    let mut command = "";
    while let Some(&word) = words.peek() {
        if word.starts_with(char::is_alphabetic) {
            command = word;
            words.next();
        }
        let mut number = || words.next().and_then(|w| w.parse::<f64>().ok()).ok_or(format!("bad path {d:?}"));
        match command {
            "M" => {
                paths.push(vec![[number()?, number()?]]);
                command = "L";
                continue;
            }
            "L" => {
                let point = [number()?, number()?];
                paths.last_mut().ok_or("a path must start with M")?.push(point);
            }
            "h" => {
                let across = number()?;
                let run = paths.last_mut().ok_or("a path must start with M")?;
                let [x, y] = run[run.len() - 1];
                run.push([x + across, y]);
            }
            "Z" => {
                let run = paths.last_mut().ok_or("a path must start with M")?;
                run.push(run[0]);
                command = "";
            }
            _ => return Err(format!("{command:?} in path {d:?} is not known")),
        }
    }
    Ok(paths)
}

fn circle(centre: Point, radius: f64) -> Vec<Point> {
    (0..=32)
        .map(|i| (i as f64 * std::f64::consts::TAU / 32.0).sin_cos())
        .map(|(sin, cos)| [centre[0] + radius * cos, centre[1] + radius * sin])
        .collect()
}

impl Symbol {
    pub fn parse(svg: &str) -> Result<Self, String> {
        let mut reader = quick_xml::Reader::from_str(svg);
        let mut symbol = Self::default();
        // Inside a group that only marks the layout.
        let mut hidden = false;
        loop {
            let tag = match reader.read_event().map_err(|e| e.to_string())? {
                Event::Eof => return Ok(symbol),
                Event::End(tag) if tag.name().as_ref() == b"g" => {
                    hidden = false;
                    continue;
                }
                Event::Start(tag) | Event::Empty(tag) => tag,
                _ => continue,
            };
            let class = attribute(&tag, "class").unwrap_or_default();
            let layout = class.split(' ').any(|c| matches!(c, "layout" | "svgBox" | "symbolBox" | "pivotPoint"));
            let number = |name| attribute(&tag, name).and_then(|v| v.parse::<f64>().ok());
            let paths = match tag.name().as_ref() {
                b"g" => {
                    hidden |= layout;
                    continue;
                }
                _ if hidden || layout => continue,
                b"path" => path(&attribute(&tag, "d").unwrap_or_default())?,
                b"circle" => vec![circle([number("cx").unwrap_or(0.0), number("cy").unwrap_or(0.0)], number("r").unwrap_or(0.0))],
                b"rect" => {
                    let [x, y, w, h] = ["x", "y", "width", "height"].map(|name| number(name).unwrap_or(0.0));
                    vec![vec![[x, y], [x + w, y], [x + w, y + h], [x, y + h], [x, y]]]
                }
                b"line" => {
                    let [a, b, c, d] = ["x1", "y1", "x2", "y2"].map(|name| number(name).unwrap_or(0.0));
                    vec![vec![[a, b], [c, d]]]
                }
                _ => continue,
            };
            // "f0", "fNone": no fill.
            let token = |kind| {
                class.split(' ').filter_map(|c| c.strip_prefix(kind)).find(|c| c.len() == 5).map(str::to_string)
            };
            let width = number("stroke-width").or_else(|| {
                attribute(&tag, "style")?.split(';').find_map(|s| s.trim().strip_prefix("stroke-width:")?.trim().parse().ok())
            });
            symbol.shapes.push(Shape {
                paths,
                fill: token('f'),
                stroke: token('s').map(|colour| (colour, width.unwrap_or(0.32))),
                opacity: number("fill-opacity").unwrap_or(1.0),
            });
        }
    }

    /// Left, top, right, bottom of what is drawn.
    pub fn bounds(&self) -> [f64; 4] {
        let mut b = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
        for shape in &self.shapes {
            let half = shape.stroke.as_ref().map_or(0.0, |(_, width)| width / 2.0);
            for [x, y] in shape.paths.iter().flatten() {
                b = [b[0].min(x - half), b[1].min(y - half), b[2].max(x + half), b[3].max(y + half)];
            }
        }
        if b[0] > b[2] { [0.0; 4] } else { b }
    }

    /// The part of the symbol from `corner` on, `size` pixels large.
    pub fn picture(&self, colours: &Colours, corner: Point, size: [u32; 2], pixels_per_mm: f64) -> Picture {
        let mut rgba = vec![0u8; (size[0] * size[1] * 4) as usize];
        let mut paint = |i: usize, colour: [u8; 3], alpha: f64| {
            let below = rgba[i + 3] as f64 / 255.0;
            let sum = alpha + below * (1.0 - alpha);
            if alpha > 0.0 {
                for c in 0..3 {
                    let mixed = colour[c] as f64 * alpha + rgba[i + c] as f64 * below * (1.0 - alpha);
                    rgba[i + c] = (mixed / sum).round() as u8;
                }
                rgba[i + 3] = (sum * 255.0).round() as u8;
            }
        };
        for shape in &self.shapes {
            let fill = shape.fill.as_ref().and_then(|c| colours.get(c));
            let stroke = shape.stroke.as_ref().and_then(|(c, width)| Some((colours.get(c)?, width / 2.0)));
            for row in 0..size[1] {
                for column in 0..size[0] {
                    let p = [
                        corner[0] + (column as f64 + 0.5) / pixels_per_mm,
                        corner[1] + (row as f64 + 0.5) / pixels_per_mm,
                    ];
                    let (inside, distance) = where_is(p, &shape.paths);
                    // A pixel cut by an edge is covered in part.
                    let cover = |reach: f64| (reach * pixels_per_mm + 0.5).clamp(0.0, 1.0);
                    let i = ((row * size[0] + column) * 4) as usize;
                    if let Some(colour) = fill {
                        paint(i, *colour, cover(if inside { distance } else { -distance }) * shape.opacity);
                    }
                    if let Some((colour, half)) = stroke {
                        paint(i, *colour, cover(half - distance));
                    }
                }
            }
        }
        Picture { size, rgba }
    }
}

/// Whether a point is inside the paths, and how far their nearest line is.
fn where_is(p: Point, paths: &[Vec<Point>]) -> (bool, f64) {
    let (mut inside, mut nearest) = (false, f64::MAX);
    for path in paths {
        for (i, &a) in path.iter().enumerate() {
            // The last point goes back to the first: that closes the area
            // but is no line.
            let drawn = i + 1 < path.len();
            let b = path[(i + 1) % path.len()];
            if (a[1] > p[1]) != (b[1] > p[1]) && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0] {
                inside = !inside;
            }
            if drawn || path.len() == 1 {
                let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
                let length = dx * dx + dy * dy;
                let t = if length > 0.0 { (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / length).clamp(0.0, 1.0) } else { 0.0 };
                nearest = nearest.min((p[0] - a[0] - t * dx).hypot(p[1] - a[1] - t * dy));
            }
        }
    }
    (inside, nearest)
}

/// Every element with text in it: the names around it, its attribute
/// `reference` or that of its parent, and the text.
fn texts(xml: &str) -> Result<Vec<(String, String)>, String> {
    let mut reader = quick_xml::Reader::from_str(xml);
    let (mut out, mut open) = (Vec::new(), Vec::<String>::new());
    loop {
        match reader.read_event().map_err(|e| e.to_string())? {
            Event::Eof => return Ok(out),
            Event::Start(tag) | Event::Empty(tag) if tag.name().as_ref() == b"pen" => {
                out.push(("width".into(), attribute(&tag, "width").unwrap_or_default()));
            }
            Event::Start(tag) => {
                let name = String::from_utf8_lossy(tag.local_name().as_ref()).into_owned();
                if let Some(reference) = attribute(&tag, "reference") {
                    out.push(("reference".into(), reference));
                }
                open.push(name);
            }
            Event::Empty(tag) => out.extend(attribute(&tag, "reference").map(|r| ("reference".into(), r))),
            Event::End(tag) if tag.name().as_ref() != b"pen" => {
                open.pop();
            }
            ref ev @ (Event::Text(_) | Event::GeneralRef(_)) => {
                let text = crate::xml::whole_text(&mut reader, ev).map_err(|e| e.to_string())?;
                if text.is_empty() {
                    continue;
                }
                let tail = open[open.len().saturating_sub(2)..].join("/");
                out.push((tail, text));
            }
            _ => {}
        }
    }
}

impl LineStyle {
    pub fn parse(xml: &str) -> Result<Self, String> {
        if xml.contains("compositeLineStyle") {
            return Err("two lines in one".into());
        }
        let mut style = Self::default();
        for (name, value) in texts(xml)? {
            let number = || value.parse::<f64>().map_err(|_| format!("{name}: {value:?} is no number"));
            match name.rsplit('/').next().unwrap_or_default() {
                "intervalLength" => style.interval = number()?,
                "width" => style.width = number()?,
                "color" => style.colour = value,
                "start" => style.dashes.push([number()?, 0.0]),
                "length" => style.dashes.last_mut().ok_or("a length without a start")?[1] = number()?,
                "reference" => style.symbols.push((value, 0.0)),
                "position" => style.symbols.last_mut().ok_or("a place without a symbol")?.1 = number()?,
                _ => {}
            }
        }
        Ok(style)
    }
}

impl Pattern {
    pub fn parse(xml: &str) -> Result<Self, String> {
        let mut pattern = Self::default();
        for (name, value) in texts(xml)? {
            let to = match name.as_str() {
                "v1/x" => &mut pattern.across[0],
                "v1/y" => &mut pattern.across[1],
                "v2/x" => &mut pattern.down[0],
                "v2/y" => &mut pattern.down[1],
                "reference" => {
                    pattern.symbol = value;
                    continue;
                }
                _ => continue,
            };
            *to = value.parse().map_err(|_| format!("{name}: {value:?} is no number"))?;
        }
        Ok(pattern)
    }
}

/// All the drawings of a Portrayal Catalogue, by name.
pub struct Drawings {
    pub symbols: Vec<(String, Symbol)>,
    pub line_styles: Vec<(String, LineStyle)>,
    pub patterns: Vec<(String, Pattern)>,
}

/// Two lines in one, for things that are not on a chart: a highlight and the
/// edge of a change of scale.
const NOT_USED: [&str; 2] = ["INDHLT02", "SCLBDY51"];

fn folder<T>(folder: &Path, extension: &str, parse: impl Fn(&str) -> Result<T, String>) -> Result<Vec<(String, T)>, String> {
    let mut all = Vec::new();
    for entry in fs::read_dir(folder).map_err(|e| format!("{}: {e}", folder.display()))? {
        let path = entry.map_err(|e| e.to_string())?.path();
        let (Some(name), true) = (path.file_stem(), path.extension().is_some_and(|e| e == extension)) else { continue };
        if NOT_USED.iter().any(|n| name == *n) {
            continue;
        }
        let read = fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|text| parse(&text));
        match read {
            Ok(drawing) => all.push((name.to_string_lossy().into_owned(), drawing)),
            Err(e) => eprintln!("S-101 {}: {e}", path.display()),
        }
    }
    all.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(all)
}

impl Drawings {
    pub fn load(catalogue: &Path) -> Result<Self, String> {
        Ok(Self {
            symbols: folder(&catalogue.join("Symbols"), "svg", Symbol::parse)?,
            line_styles: folder(&catalogue.join("LineStyles"), "xml", LineStyle::parse)?,
            patterns: folder(&catalogue.join("AreaFills"), "xml", Pattern::parse)?,
        })
    }

    pub fn symbol(&self, name: &str) -> Option<&Symbol> {
        self.symbols.binary_search_by(|s| s.0.as_str().cmp(name)).ok().map(|i| &self.symbols[i].1)
    }
}

/// The colours of a palette, `day`, `dusk` or `night`, from its style sheet:
/// `.sCHBLK {stroke:#000000}`.
pub fn colours(catalogue: &Path, palette: &str) -> Result<Colours, String> {
    let path = catalogue.join("Symbols").join(format!("{palette}SvgStyle.css"));
    let css = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(css
        .lines()
        .filter_map(|line| {
            let (token, value) = line.trim().strip_prefix(".s")?.split_once("{stroke:#")?;
            let value = u32::from_str_radix(value.get(..6)?, 16).ok()?;
            let [_, r, g, b] = value.to_be_bytes();
            Some((token.trim().to_string(), [r, g, b]))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn colours() -> Colours {
        [("CHRED", [255, 0, 0]), ("CHBLK", [0, 0, 0])].map(|(n, c)| (n.to_string(), c)).into()
    }

    /// A 2 mm red square with a 0.4 mm black line around it, and the boxes
    /// that IHO symbols carry for their editors.
    const SQUARE: &str = r#"<svg><rect class="svgBox layout" x="-9" y="-9" width="18" height="18"/>
        <g class="layout"><circle class="fCHBLK" cx="0" cy="0" r="8"/></g>
        <path d=" M -1,-1 L 1,-1 L 1,1 h -2 Z" class="sl fCHRED sCHBLK" stroke-width="0.4"/>
        <circle class="pivotPoint layout" fill="none" cx="0" cy="0" r="5"/></svg>"#;

    #[test]
    fn a_symbol_is_filled_and_outlined_without_its_layout() {
        let symbol = Symbol::parse(SQUARE).unwrap();
        assert_eq!(symbol.shapes.len(), 1);
        assert_eq!(symbol.bounds(), [-1.2, -1.2, 1.2, 1.2]);
        let picture = symbol.picture(&colours(), [-2.0, -2.0], [40, 40], 10.0);
        let at = |x: f64, y: f64| {
            let i = (((y + 2.0) * 10.0) as usize * 40 + ((x + 2.0) * 10.0) as usize) * 4;
            <[u8; 4]>::try_from(&picture.rgba[i..i + 4]).unwrap()
        };
        assert_eq!(at(0.05, 0.05), [255, 0, 0, 255], "the middle is red");
        for side in [[1.0, 0.05], [-1.0, 0.05], [0.05, 1.0], [0.05, -1.0]] {
            assert_eq!(at(side[0], side[1]), [0, 0, 0, 255], "the line is black at {side:?}");
        }
        assert_eq!(at(1.55, 0.05)[3], 0, "nothing outside");
    }

    #[test]
    fn a_path_it_cannot_draw_is_refused() {
        assert!(Symbol::parse(r#"<svg><path d="M 0,0 C 1,1 2,2 3,3" class="sCHBLK"/></svg>"#).is_err());
        assert!(Symbol::parse(r#"<svg><path d="M 0" class="sCHBLK"/></svg>"#).is_err());
    }

    /// The layout of S-100 Part 9, "S100LineStyle" and "S100AreaFill".
    #[test]
    fn line_styles_and_patterns_are_read() {
        let style = LineStyle::parse(
            r#"<ls:lineStyle xmlns:ls="x"><intervalLength>21.6</intervalLength><pen width="1.28"><color>CHGRD</color></pen>
            <dash><start>0</start><length>3.6</length></dash><dash><start>10.8</start><length>2</length></dash>
            <symbol reference="EMCBLOH1"><position>7.45</position></symbol></ls:lineStyle>"#,
        )
        .unwrap();
        assert_eq!(
            style,
            LineStyle {
                interval: 21.6,
                width: 1.28,
                colour: "CHGRD".into(),
                dashes: vec![[0.0, 3.6], [10.8, 2.0]],
                symbols: vec![("EMCBLOH1".into(), 7.45)],
            }
        );
        let pattern = Pattern::parse(
            r#"<af:symbolFill xmlns:af="x"><symbol reference="DQUALA11P"/><v1><x>30.97</x><y>0.0</y></v1>
            <v2><x>16.97</x><y>25.84</y></v2></af:symbolFill>"#,
        )
        .unwrap();
        assert_eq!(pattern, Pattern { symbol: "DQUALA11P".into(), across: [30.97, 0.0], down: [16.97, 25.84] });
    }
}
