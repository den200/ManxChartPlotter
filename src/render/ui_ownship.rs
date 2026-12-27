//! Own ship.
//!
//! The boat is drawn here too, not with `OWNSHP01`: S-52's two thin rings
//! are lost among the buoys of a harbour, and where you are is the first
//! thing anyone looks for. A filled hull with a pale edge, bow to the
//! heading; a disc when neither heading nor course is known.
//!
//! - **The heading line** extends the hull's aim, so it can be read against a
//!   chart feature further off than the symbol itself.
//! - **The course vector** points along COG and reaches as far as the boat
//!   will travel in six minutes, ticked each minute. Heading and course differ
//!   whenever there is tide or leeway, and that difference is the single most
//!   useful thing on the display when closing a hazard.
//! - **A dead fix** greys the line and says NO FIX, and the hull goes: a boat sitting confidently on a chart while the GPS is
//!   dead is the worst thing a plotter can draw.

use crate::geo::LatLon;
use crate::render::chart_view::ChartView;
use egui::{Context, FontId, Stroke, Vec2};

/// Everything the overlay needs to know of the boat.
#[derive(Debug, Clone, Copy)]
pub struct OwnShip {
    pub at: LatLon,
    /// Heading, radians true.
    pub heading: Option<f64>,
    /// Course over ground, radians true.
    pub cog: Option<f64>,
    /// Speed over ground in m/s, for the length of the course vector.
    pub sog: Option<f32>,
    /// The fix has not been refreshed lately.
    pub stale: bool,
}

/// How far ahead the course vector reaches, in minutes of travel.
const VECTOR_MINUTES: f32 = 6.0;
/// The marker's half-length in points.
const HULL: f32 = 18.0;
/// A hull seen from above, in half-lengths forward and to starboard.
const HULL_SHAPE: [(f32, f32); 7] =
    [(1.0, 0.0), (0.45, 0.36), (-0.2, 0.46), (-1.0, 0.34), (-1.0, -0.34), (-0.2, -0.46), (0.45, -0.36)];

pub fn draw(ctx: &Context, chart: &ChartView, ship: &OwnShip) {
    let pos = chart.at(ship.at);
    // On the ground at the boat, so the course vector is a real distance
    // whatever the latitude and pixel density.
    let mpp = chart.metres_per_point(ship.at.lat);
    let (heading, cog) = (ship.heading.map(|h| chart.bearing(h)), ship.cog.map(|c| chart.bearing(c)));
    // Off-screen by more than its own size: nothing to draw, and the vector
    // would otherwise be painted across the whole display from a phantom.
    let screen = ctx.screen_rect().expand(HULL * 4.0);
    if !screen.contains(pos) {
        return;
    }

    let painter = ctx.layer_painter(egui::LayerId::background());

    // Same ink as the AIS overlay: near-black on the day chart would vanish
    // against the dusk and night palettes.
    let theme = crate::render::theme::current();
    let line = if ship.stale { theme.ink_dim } else { theme.ink };

    // Course vector first, so the hull sits on top of it.
    if let (Some(cog), Some(sog)) = (cog, ship.sog) {
        if sog > 0.2 && mpp > 0.0 {
            let metres = sog * VECTOR_MINUTES * 60.0;
            let length = metres / mpp;
            if length > HULL {
                let end = pos + unit(cog) * length;
                painter.line_segment(
                    [pos, end],
                    Stroke::new(2.0_f32, line.gamma_multiply(0.8)),
                );
                // A tick at each minute, so distance-to-go can be read off the
                // vector without measuring it.
                for minute in 1..VECTOR_MINUTES as i32 {
                    let at = pos + unit(cog) * (length * minute as f32 / VECTOR_MINUTES);
                    let across = unit(cog + std::f32::consts::FRAC_PI_2) * 3.0;
                    painter.line_segment([at - across, at + across], Stroke::new(1.5_f32, line));
                }
                painter.text(
                    end + unit(cog) * 8.0,
                    egui::Align2::CENTER_CENTER,
                    format!("{VECTOR_MINUTES:.0} min"),
                    FontId::proportional(10.0),
                    line,
                );
            }
        }
    }

    if let Some(b) = heading.or(cog) {
        painter.line_segment(
            [pos + unit(b) * HULL, pos + unit(b) * (HULL * 3.5)],
            Stroke::new(2.0_f32, line),
        );
    }

    if !ship.stale {
        let edge = Stroke::new(2.5_f32, theme.dim(egui::Color32::WHITE));
        match heading.or(cog) {
            Some(b) => {
                let (ahead, right) = (unit(b), unit(b + std::f32::consts::FRAC_PI_2));
                let hull = HULL_SHAPE.map(|(y, x)| pos + ahead * (HULL * y) + right * (HULL * x)).to_vec();
                painter.add(egui::Shape::convex_polygon(hull, theme.accent, edge));
            }
            None => {
                painter.circle(pos, HULL * 0.6, theme.accent, edge);
            }
        }
    }

    if ship.stale {
        painter.text(
            pos + Vec2::new(0.0, HULL + 12.0),
            egui::Align2::CENTER_CENTER,
            "NO FIX",
            FontId::proportional(11.0),
            crate::render::theme::current().amber,
        );
    }
}

/// A unit vector for a compass bearing in radians, in screen coordinates where
/// y grows downward and 0 is north.
fn unit(bearing: f32) -> Vec2 {
    Vec2::new(bearing.sin(), -bearing.cos())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The four cardinal points land exactly where the screen puts them —
    /// y grows downward, so north is negative y. Exact components rather
    /// than signs, so a vector of the wrong length (a heading line drawn at
    /// twice its reach) fails too.
    #[test]
    fn bearings_map_to_screen_directions() {
        use std::f32::consts::{FRAC_PI_2, PI};
        for (bearing, want) in [
            (0.0, Vec2::new(0.0, -1.0)),
            (FRAC_PI_2, Vec2::new(1.0, 0.0)),
            (PI, Vec2::new(0.0, 1.0)),
            (3.0 * FRAC_PI_2, Vec2::new(-1.0, 0.0)),
            (PI / 4.0, Vec2::new(0.5f32.sqrt(), -(0.5f32.sqrt()))),
        ] {
            let got = unit(bearing);
            assert!((got - want).length() < 1e-6, "{bearing} rad: {got:?}, wanted {want:?}");
        }
    }

    /// Her hull is drawn with a heading, a disc without one, and with a dead
    /// fix no boat at all.
    #[test]
    fn a_dead_fix_draws_no_boat() {
        let at = LatLon::new(42.3, -70.9);
        let (x, y) = crate::render::Projection::to_mercator(at.lat, at.lon);
        let size = egui::vec2(800.0, 480.0);
        let camera = crate::render::camera::Camera::new(x, y, 10.0, size.x, size.y);
        let chart = ChartView { camera, ppp: 1.0 };
        let boats = |heading: Option<f64>, stale: bool| {
            let ctx = Context::default();
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                ..Default::default()
            };
            let ship = OwnShip { at, heading, cog: None, sog: None, stale };
            let out = ctx.run(input, |ctx| draw(ctx, &chart, &ship));
            let count = |hull: bool| {
                out.shapes
                    .iter()
                    .filter(|s| match &s.shape {
                        egui::Shape::Path(p) => hull && p.closed,
                        egui::Shape::Circle(_) => !hull,
                        _ => false,
                    })
                    .count()
            };
            (count(true), count(false))
        };
        assert_eq!(boats(Some(1.0), false), (1, 0));
        assert_eq!(boats(None, false), (0, 1));
        assert_eq!(boats(Some(1.0), true), (0, 0));
    }
}
