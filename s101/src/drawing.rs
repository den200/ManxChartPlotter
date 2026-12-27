//! The drawing instructions of the rules (S-100 Part 9a), as things to draw.
//!
//! The rules answer with one text for each object: `Key:value` pairs that
//! either set something (`FontColor:CHBLK`) or draw something with what is set
//! (`TextInstruction:Kiel`).

/// The legs of light sectors, in millimetres (the rule LightSectored).
const LEG_MM: f64 = 25.0;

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
    /// When the object is there. Empty is always.
    pub dates: Vec<Dates>,
    pub draw: Draw,
}

/// The first and the last day, as `20260401`, or `----0401` for every year.
/// An unknown part is written `-`, and an unknown day is empty.
pub type Dates = [String; 2];

impl Item {
    /// Whether the object is there on a day, written `20261225`. A season
    /// can run over the new year.
    pub fn is_there_on(&self, today: &str) -> bool {
        let every_year = |d: &Dates| d.iter().any(|day| day.starts_with("----"));
        let within = |[first, last]: &Dates| {
            let from = if every_year(&[first.clone(), last.clone()]) { 4 } else { 0 };
            let part = |day: &str| day.get(from..).unwrap_or("").to_owned();
            let (today, first) = (part(today), part(&first.replace('-', "0")));
            let last = if last.is_empty() { "9".repeat(8) } else { last.replace('-', "9") };
            let last = part(&last);
            if first > last { today >= first || today <= last } else { (first..=last).contains(&today) }
        };
        // One of the seasons, in one of the years.
        [true, false].into_iter().all(|kind| {
            let mut of_kind = self.dates.iter().filter(|d| every_year(d) == kind).peekable();
            of_kind.peek().is_none() || of_kind.any(within)
        })
    }
}

/// `ScaleMinimum` of the rules for "at every scale".
const EVERY_SCALE: &str = "2147483647";

#[derive(Default)]
struct State {
    groups: Vec<u32>,
    priority: u8,
    at_every_scale: bool,
    dates: Vec<Dates>,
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
            "Date" => s.dates.push([part().into(), part().into()]),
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
            // The ray of a directional light is as long as the light reaches,
            // in metres on the ground. It is drawn like the leg of a sector.
            "AugmentedRay" => {
                let (_, bearing, unit, length) = (part(), number(part()), part(), number(part()));
                (s.ray, s.arc) = (Some((bearing, if unit == "LocalCRS" { length } else { LEG_MM })), None);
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
            dates: s.dates.clone(),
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
        assert_eq!(items[0], Item { groups: vec![27010, 25020], priority: 24, at_every_scale: true, dates: vec![], draw: symbol });
        let fill = Draw::Fill { colour: "DEPVS".into(), transparency: 0.5 };
        assert_eq!(items[1], Item { groups: vec![27010, 25020], priority: 3, at_every_scale: false, dates: vec![], draw: fill });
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

    /// S-57 PERSTA and PEREND, DATSTA and DATEND: a season comes back every
    /// year and can run over the new year; the days named belong to it.
    #[test]
    fn an_object_is_there_in_its_season() {
        let there = |stream: &str, day: &str| parse(&format!("{stream};PointInstruction:X"))[0].is_there_on(day);
        assert!(there("", "20261225"));
        let summer = "Date:----0401,----1015;TimeValid:closedInterval";
        for (day, is) in [("20260331", false), ("20260401", true), ("20291015", true), ("20261016", false)] {
            assert_eq!(there(summer, day), is, "{day}");
        }
        let winter = "Date:----1101,----0315;TimeValid:closedInterval";
        for (day, is) in [("20261225", true), ("20270315", true), ("20270316", false), ("20261031", false)] {
            assert_eq!(there(winter, day), is, "{day}");
        }
        // A month with no day is all of the month.
        assert!(there("Date:----04--,----09--", "20260930"));
        assert!(!there("Date:----04--,----09--", "20261001"));
        assert!(!there("Date:20270101;TimeValid:geSemiInterval", "20261225"));
        assert!(there("Date:20270101;TimeValid:geSemiInterval", "20270101"));
        assert!(there("Date:,20261225;TimeValid:leSemiInterval", "20261225"));
        assert!(!there("Date:,20261224;TimeValid:leSemiInterval", "20261225"));
        // In summer, and no more after 2026.
        let last = format!("{summer};Date:,2026----;TimeValid:leSemiInterval");
        assert!(there(&last, "20260701") && !there(&last, "20261225") && !there(&last, "20270701"));
    }
}
