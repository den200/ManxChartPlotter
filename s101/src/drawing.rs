//! The drawing instructions of the rules (S-100 Part 9a), as things to draw.
//!
//! The rules answer with one text for each object: `Key:value` pairs that
//! either set something (`FontColor:CHBLK`) or draw something with what is set
//! (`TextInstruction:Kiel`).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Solid,
    Dashed,
    Dotted,
}

/// A plain line. The width is in millimetres.
#[derive(Debug, Clone, PartialEq)]
pub struct Stroke {
    pub kind: LineKind,
    pub width: f64,
    pub colour: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Draw {
    /// Fills the area. A transparency of 0 hides what is below.
    Fill { colour: String, transparency: f64 },
    Pattern(String),
    /// Along the object, or along `edges` of the chart when there are some.
    Stroke { stroke: Stroke, edges: Vec<u32> },
    /// A line made of symbols.
    LineStyle(String),
    Symbol { name: String, rotation: f64, true_north: bool },
    Text(Text),
    /// Lengths in millimetres from the object, angles in degrees from true north.
    Ray { stroke: Stroke, bearing: f64, length: f64 },
    Arc { stroke: Stroke, radius: f64, start: f64, sweep: f64 },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Text {
    pub text: String,
    pub colour: String,
    /// In points.
    pub size: f64,
    pub italic: bool,
    /// Millimetres to the right and down.
    pub offset: [f64; 2],
    /// -1 starts at the point, 0 is centred on it, 1 ends at it.
    pub horizontal: i8,
    /// -1 is below the point, 0 is centred on it, 1 stands on it.
    pub vertical: i8,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// What the mariner can switch on and off. The first is the main one.
    pub groups: Vec<u32>,
    /// 0 to 30. The higher is on top.
    pub priority: u8,
    /// Shown however far the chart is zoomed out.
    pub at_every_scale: bool,
    pub draw: Draw,
}

/// `ScaleMinimum` of the rules for "at every scale".
const EVERY_SCALE: &str = "2147483647";

#[derive(Default)]
struct State {
    groups: Vec<u32>,
    priority: u8,
    at_every_scale: bool,
    stroke: Option<Stroke>,
    rotation: f64,
    true_north: bool,
    offset: [f64; 2],
    line_offset: f64,
    colour: String,
    size: f64,
    italic: bool,
    horizontal: i8,
    vertical: i8,
    /// The part of the object to draw on. Empty is the whole.
    edges: Vec<u32>,
    ray: Option<(f64, f64)>,
    arc: Option<(f64, f64, f64)>,
}

pub(crate) fn parse(stream: &str) -> Vec<Item> {
    let mut s = State { size: 10.0, horizontal: -1, vertical: 1, colour: "CHBLK".into(), ..Default::default() };
    let mut out: Vec<Item> = Vec::new();
    for instruction in stream.split(';') {
        let (key, value) = instruction.split_once(':').unwrap_or((instruction, ""));
        let mut parts = value.split(',');
        let mut part = || parts.next().unwrap_or("").trim();
        let number = |v: &str| v.trim().parse::<f64>().unwrap_or(0.0);
        let mut draws = Vec::new();
        match key.trim() {
            "ViewingGroup" => s.groups = value.split(',').filter_map(|v| v.trim().parse().ok()).collect(),
            "DrawingPriority" => s.priority = number(value).clamp(0.0, 30.0) as u8,
            "ScaleMinimum" => s.at_every_scale = value == EVERY_SCALE,
            "LineStyle" => {
                let (_, interval, width, colour) = (part(), number(part()), number(part()), part());
                let kind = match interval {
                    i if i <= 0.0 => LineKind::Solid,
                    i if i < 3.6 => LineKind::Dotted,
                    _ => LineKind::Dashed,
                };
                s.stroke = Some(Stroke { kind, width, colour: colour.into() });
            }
            "Rotation" => (s.true_north, s.rotation) = (part() == "GeographicCRS", number(part())),
            "LocalOffset" => s.offset = [number(part()), number(part())],
            "TextVerticalOffset" => s.line_offset = number(value),
            "FontColor" => s.colour = part().into(),
            "FontSize" => s.size = number(value),
            "FontSlant" => s.italic = value == "Italics",
            "TextAlignHorizontal" => s.horizontal = match value {
                "Start" => -1,
                "End" => 1,
                _ => 0,
            },
            "TextAlignVertical" => s.vertical = match value {
                "Top" => -1,
                "Bottom" => 1,
                _ => 0,
            },
            "SpatialReference" => {
                // `E12`: a chart edge, by its name in host.lua. Any other
                // name there is that of the whole object.
                s.edges.extend(part().strip_prefix('E').and_then(|e| e.parse::<u32>().ok()));
            }
            // The rays with a length on the ground are for lights that are
            // switched to their full range.
            "AugmentedRay" => {
                let (_, bearing, unit, length) = (part(), number(part()), part(), number(part()));
                (s.ray, s.arc) = ((unit == "LocalCRS").then_some((bearing, length)), None);
            }
            "ArcByRadius" => {
                let (_, _, radius, start, sweep) = (part(), part(), number(part()), number(part()), number(part()));
                (s.ray, s.arc) = (None, Some((radius, start, sweep)));
            }
            "ClearGeometry" => {
                s.edges.clear();
                (s.ray, s.arc) = (None, None);
            }
            "ColorFill" => draws.push(Draw::Fill { colour: part().into(), transparency: number(part()) }),
            "AreaFillReference" => draws.push(Draw::Pattern(part().into())),
            "LineInstruction" | "LineInstructionUnsuppressed" => {
                for name in value.split(',').map(str::trim) {
                    if name != "_simple_" {
                        draws.push(Draw::LineStyle(name.into()));
                        continue;
                    }
                    let Some(stroke) = s.stroke.clone() else { continue };
                    draws.push(if let Some((bearing, length)) = s.ray {
                        Draw::Ray { stroke, bearing, length }
                    } else if let Some((radius, start, sweep)) = s.arc {
                        Draw::Arc { stroke, radius, start, sweep }
                    } else {
                        Draw::Stroke { stroke, edges: s.edges.clone() }
                    });
                }
            }
            "PointInstruction" => {
                draws.push(Draw::Symbol { name: part().into(), rotation: s.rotation, true_north: s.true_north })
            }
            "TextInstruction" if !value.is_empty() => draws.push(Draw::Text(Text {
                text: decode(value),
                colour: s.colour.clone(),
                size: s.size,
                italic: s.italic,
                // Up is positive in S-100.
                offset: [s.offset[0], -(s.offset[1] + s.line_offset)],
                horizontal: s.horizontal,
                vertical: s.vertical,
            })),
            _ => {}
        }
        out.extend(draws.into_iter().map(|draw| Item {
            groups: s.groups.clone(),
            priority: s.priority,
            at_every_scale: s.at_every_scale,
            draw,
        }));
    }
    out
}

/// The marks of the instructions are written in another way inside a text.
fn decode(text: &str) -> String {
    text.replace("&s", ";").replace("&c", ":").replace("&m", ",").replace("&a", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// S-100 Part 9a, 11: what is set stays set for the instructions after it.
    #[test]
    fn what_is_set_holds_for_what_is_drawn_after_it() {
        let items = parse(
            "ViewingGroup:27010,25020;DrawingPriority:24;ScaleMinimum:2147483647;Rotation:GeographicCRS,45;\
             PointInstruction:LIGHTS11;ScaleMinimum:90000;DrawingPriority:3;ColorFill:DEPVS,0.5",
        );
        let symbol = Draw::Symbol { name: "LIGHTS11".into(), rotation: 45.0, true_north: true };
        assert_eq!(items[0], Item { groups: vec![27010, 25020], priority: 24, at_every_scale: true, draw: symbol });
        let fill = Draw::Fill { colour: "DEPVS".into(), transparency: 0.5 };
        assert_eq!(items[1], Item { groups: vec![27010, 25020], priority: 3, at_every_scale: false, draw: fill });
    }

    #[test]
    fn a_line_can_run_along_a_part_of_an_object() {
        let items = parse(
            "LineStyle:_simple_,0,0.64,DEPSC;SpatialReference:E12;SpatialReference:E7,false;LineInstruction:_simple_;\
             ClearGeometry;LineStyle:_simple_,5.4,0.32,CHGRD;LineInstruction:_simple_,CTNARE51",
        );
        let stroke = |kind, width, colour: &str| Stroke { kind, width, colour: colour.into() };
        let draws: Vec<_> = items.into_iter().map(|i| i.draw).collect();
        assert_eq!(
            draws,
            [
                Draw::Stroke { stroke: stroke(LineKind::Solid, 0.64, "DEPSC"), edges: vec![12, 7] },
                Draw::Stroke { stroke: stroke(LineKind::Dashed, 0.32, "CHGRD"), edges: vec![] },
                Draw::LineStyle("CTNARE51".into()),
            ]
        );
    }

    /// S-100 Part 9a, 11: up is positive, and `;` `:` `,` `&` are written
    /// `&s` `&c` `&m` `&a`.
    #[test]
    fn a_text_gets_its_marks_back_and_its_offset_points_down() {
        let items = parse("LocalOffset:3.51,7.02;FontColor:CHBLK;TextAlignHorizontal:End;TextInstruction:a&sb&cc&md&ae");
        let Draw::Text(text) = &items[0].draw else { panic!("no text: {items:?}") };
        assert_eq!((text.text.as_str(), text.offset, text.horizontal), ("a;b:c,d&e", [3.51, -7.02], 1));
        assert!(parse("TextInstruction:").is_empty(), "an empty text is nothing");
    }
}
