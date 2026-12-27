//! How this screen is looking at the chart: what turns a position into a
//! point on the glass. The overlays carry positions and are placed with
//! this as they are drawn, so they stay on the chart however old they are.

use crate::geo::LatLon;
use crate::render::camera::Camera;
use crate::render::projection::Projection;

#[derive(Debug, Clone)]
pub struct ChartView {
    pub camera: Camera,
    /// Pixels in a logical point.
    pub ppp: f32,
}

impl ChartView {
    /// Where a position is, in logical points.
    pub fn at(&self, p: LatLon) -> egui::Pos2 {
        let (x, y) = Projection::to_mercator(p.lat, p.lon);
        let s = self.camera.world_to_screen(x, y);
        egui::pos2(s.x / self.ppp, s.y / self.ppp)
    }

    /// A line over the chart, in logical points: one piece, or more where a
    /// tilted view's eye stands in front of some of it.
    pub fn line(&self, points: &[LatLon]) -> Vec<Vec<egui::Pos2>> {
        if self.camera.tilt <= 0.0 {
            return vec![points.iter().map(|p| self.at(*p)).collect()];
        }
        let mut pieces: Vec<Vec<egui::Pos2>> = Vec::new();
        for leg in points.windows(2).filter_map(|w| self.leg(w[0], w[1])) {
            match pieces.last_mut() {
                Some(piece) if piece.last() == Some(&leg[0]) => piece.push(leg[1]),
                _ => pieces.push(leg.to_vec()),
            }
        }
        pieces
    }

    /// One straight stretch of it.
    pub fn leg(&self, from: LatLon, to: LatLon) -> Option<[egui::Pos2; 2]> {
        let world = |p: LatLon| {
            let (x, y) = Projection::to_mercator(p.lat, p.lon);
            glam::DVec2::new(x, y)
        };
        let ends = self.camera.segment_to_screen(world(from), world(to))?;
        Some(ends.map(|s| egui::pos2(s.x / self.ppp, s.y / self.ppp)))
    }

    /// A true direction (radians) as it lies on the screen, clockwise from
    /// up: up is not north once the chart is turned.
    pub fn bearing(&self, radians: f64) -> f32 {
        (radians - self.camera.rotation) as f32
    }

    /// Metres on the ground in a logical point, at a latitude.
    pub fn metres_per_point(&self, lat_deg: f64) -> f32 {
        self.camera.ground_metres_per_pixel(lat_deg) * self.ppp
    }

    /// The same in the middle of the view.
    pub fn metres_per_point_here(&self) -> f32 {
        self.metres_per_point(Projection::y_to_lat(self.camera.position.y))
    }

    /// A distance on the ground, in logical points.
    pub fn points(&self, metres: f64, lat_deg: f64) -> f32 {
        (metres / lat_deg.to_radians().cos() / self.camera.zoom as f64 / self.ppp as f64) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(lat: f64, lon: f64, rotation: f64) -> ChartView {
        let (x, y) = Projection::to_mercator(lat, lon);
        let mut camera = Camera::new(x, y, 10.0, 800.0, 600.0);
        camera.rotation = rotation;
        ChartView { camera, ppp: 2.0 }
    }

    /// The middle of an 800 by 600 pixel view is 200, 150 in points of two
    /// pixels, and one nautical mile north of it lies as far up as `points`
    /// says a mile is long: a minute of latitude is a mile.
    #[test]
    fn a_position_lands_where_its_distance_says() {
        let v = view(56.0, 10.0, 0.0);
        let mid = v.at(LatLon::new(56.0, 10.0));
        assert!((mid - egui::pos2(200.0, 150.0)).length() < 0.01, "{mid:?}");
        let north = v.at(LatLon::new(56.0 + 1.0 / 60.0, 10.0));
        let up = mid.y - north.y;
        let mile = v.points(1852.0, 56.0);
        assert!((up - mile).abs() < 0.01 * mile, "{up} up, a mile is {mile}");
        assert!((mile * v.metres_per_point(56.0) - 1852.0).abs() < 1.0);
    }

    /// Tilted, the eye stands behind the boat, and what lies behind the eye
    /// is not on the screen. The line to it leaves by the bottom: to the
    /// left for a mark behind to the left. Mirrored, it ran up to the right.
    #[test]
    fn a_line_to_a_mark_behind_the_eye_leaves_by_the_bottom_of_a_tilted_view() {
        let mut v = view(56.0, 10.0, 0.0);
        v.camera.tilt = 60f32.to_radians();
        let (boat, mark) = (LatLon::new(56.0, 10.0), LatLon::new(55.5, 9.95));
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0));
        assert!(!screen.contains(v.at(mark)), "{:?}", v.at(mark));
        for [near, far] in [v.leg(boat, mark).unwrap(), v.leg(mark, boat).map(|[a, b]| [b, a]).unwrap()] {
            assert!((near - egui::pos2(200.0, 150.0)).length() < 0.5, "{near:?}");
            assert!(far.y > 300.0 && far.x < 200.0, "{far:?}");
        }
        assert_eq!(v.line(&[boat, mark, LatLon::new(56.0, 10.01)]).len(), 2);
        assert!(v.leg(mark, LatLon::new(55.4, 10.1)).is_none());
        // Ahead, and seen flat, nothing is cut.
        let ahead = LatLon::new(56.01, 10.0);
        assert_eq!(v.line(&[boat, ahead, boat]).len(), 1);
        v.camera.tilt = 0.0;
        assert_eq!(v.line(&[boat, mark, boat])[0].len(), 3);
    }

    /// Turned so that east is up, a course of east points up, and a position
    /// to the east is above the middle.
    #[test]
    fn a_turned_chart_turns_courses_and_positions_together() {
        let east = std::f64::consts::FRAC_PI_2;
        let v = view(56.0, 10.0, east);
        assert!(v.bearing(east).abs() < 1e-6);
        let p = v.at(LatLon::new(56.0, 10.02));
        assert!(p.y < 149.0 && (p.x - 200.0).abs() < 0.5, "{p:?}");
    }
}
