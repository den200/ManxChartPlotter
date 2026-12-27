//! What a passage is made of: waypoints, routes and legs.
//!
//! This is the routing spec's §4 data model, faithfully — geographic positions
//! are `f64` degrees WGS84 everywhere, ids are UUIDs, legs are derived from
//! the waypoint sequence rather than stored facts of their own. One addition
//! the spec's interchange rule forces: waypoints and routes carry the raw XML
//! of any *foreign* GPX extensions they arrived with, so a route that came
//! from OpenCPN goes back to OpenCPN with OpenCPN's own bookkeeping intact.

use chrono::{DateTime, Utc};
use std::collections::BTreeMap;
use uuid::Uuid;

use crate::geo::{self, LatLon, METRES_PER_NM};

/// A named position.
#[derive(Debug, Clone, PartialEq)]
pub struct Waypoint {
    pub id: Uuid,
    pub name: String,
    pub position: LatLon,
    /// GPX `<sym>`, e.g. `diamond`.
    pub symbol: Option<String>,
    pub description: Option<String>,
    /// Overrides the global arrival circle for this waypoint.
    pub arrival_radius_nm: Option<f64>,
    /// Foreign GPX `<extensions>` children, verbatim — another plotter's
    /// bookkeeping, preserved so a round-trip loses nothing. Never Manx's
    /// own elements; those are parsed into the fields above and re-emitted.
    pub foreign_extensions: String,
}

impl Waypoint {
    pub fn new(name: impl Into<String>, lat: f64, lon: f64) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            position: LatLon::new(lat, lon),
            symbol: None,
            description: None,
            arrival_radius_nm: None,
            foreign_extensions: String::new(),
        }
    }
}

impl Waypoint {
    /// The mark as a note: its name and, below it, its description.
    pub fn note(&self) -> String {
        let more = self.description.as_deref().filter(|d| *d != self.name).unwrap_or_default();
        format!("{}\n{more}", self.name).trim().to_string()
    }

    /// The first line is the name, which other plotters write beside the
    /// mark; the rest is the description.
    pub fn set_note(&mut self, text: &str) {
        let (name, more) = text.trim().split_once('\n').unwrap_or((text.trim(), ""));
        self.name = name.trim().to_string();
        self.description = Some(more.trim().to_string()).filter(|m| !m.is_empty());
    }
}

/// The waypoints a store knows, by id.
///
/// A `BTreeMap` rather than a hash map so iteration order is stable: the
/// waypoints file writes in the same order every save, and diffs of it mean
/// something.
#[derive(Debug, Clone, Default)]
pub struct WaypointSet {
    by_id: BTreeMap<Uuid, Waypoint>,
}

impl WaypointSet {
    pub fn insert(&mut self, wp: Waypoint) -> Uuid {
        let id = wp.id;
        self.by_id.insert(id, wp);
        id
    }
    pub fn get(&self, id: Uuid) -> Option<&Waypoint> {
        self.by_id.get(&id)
    }
    pub fn get_mut(&mut self, id: Uuid) -> Option<&mut Waypoint> {
        self.by_id.get_mut(&id)
    }
    pub fn remove(&mut self, id: Uuid) -> Option<Waypoint> {
        self.by_id.remove(&id)
    }
    pub fn iter(&self) -> impl Iterator<Item = &Waypoint> {
        self.by_id.values()
    }
    pub fn len(&self) -> usize {
        self.by_id.len()
    }
    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }
}

/// How a leg is sailed, which decides how its distance and bearing are figured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum LegKind {
    /// The shortest path. Distance and initial bearing from the geodesic.
    /// Only for a leg that asks for it: on the chart it is a curve.
    GreatCircle,
    /// Constant bearing: the straight line on the chart, the one drawn there
    /// and checked against it (and OpenCPN's too). 60 miles along 56°N, the
    /// great circle is 360 m off it.
    #[default]
    RhumbLine,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TackState {
    Port,
    Starboard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PointOfSail {
    CloseHauled,
    CloseReach,
    BeamReach,
    BroadReach,
    Run,
    /// Under engine — the routing engine's motoring legs.
    Motor,
}

/// What the weather router planned for one leg. Absent on hand-drawn routes.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LegPlan {
    pub eta: DateTime<Utc>,
    pub twa_deg: f64,
    pub tws_kt: f64,
    pub point_of_sail: PointOfSail,
    pub expected_stw_kt: f64,
    pub tack_state: TackState,
}

/// One step of a route, derived from its two endpoints.
#[derive(Debug, Clone, PartialEq)]
pub struct Leg {
    pub from: Uuid,
    pub to: Uuid,
    pub kind: LegKind,
    pub distance_nm: f64,
    pub initial_bearing_deg: f64,
    /// Populated only by the weather router.
    pub plan: Option<LegPlan>,
}

/// How an auto-generated route came to be, kept for reproducibility.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RouteProvenance {
    pub generated_at: DateTime<Utc>,
    pub grib_source: Option<String>,
    pub grib_run: Option<DateTime<Utc>>,
    pub polar: String,
    pub engine_params: RoutingConfig,
}

/// The routing engine's knobs, with the defaults the spec derives in §8.3.
/// Defaults, not constants — every one is meant to be user-configurable.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct RoutingConfig {
    pub dt_coastal_s: u32,
    pub dt_offshore_s: u32,
    pub heading_step_deg: f32,
    pub max_diverted_deg: f32,
    pub tack_penalty_day_s: u32,
    pub tack_penalty_night_s: u32,
    pub gybe_penalty_day_s: u32,
    pub gybe_penalty_night_s: u32,
    pub n_sectors: u32,
    pub arrival_radius_nm: f64,
    pub reroute_margin: f64,
    pub max_tws_kt: f64,
    pub max_gust_kt: f64,
    pub max_wave_m: f64,
    /// Wind against current, which heaps up a short, breaking sea: the wind
    /// speed times the part of the current that runs against it, both in
    /// knots (§7.5, as OpenCPN has it). 40 is 20 kn of wind over 2 kn.
    pub max_opposed: f64,
    /// How much of the polar's speed the crew gets out of the boat, by day
    /// and by night. The engine is not slowed by it.
    pub polar_day: f64,
    pub polar_night: f64,
    /// Waves slow a boat; the polar does not know it. The heuristic —
    /// stw × 1/(1 + c·Hs²) — is the standard quadratic drag guess, not
    /// physics: at the default c = 0.03 a 2 m sea costs ~11 % of boat speed
    /// and a 4 m sea ~32 %. Owners who know their boat's real behaviour tune
    /// c; zero turns the penalty off.
    pub wave_penalty_coef: f64,
    pub offing_min_nm: f64,
    pub simplify_tolerance_nm: f64,
    /// Engine speed, if the boat will motor when sailing crawls. `None`
    /// means sail or stay: the spec left this open and the decision fell to
    /// the architect — minimal support, off by default.
    pub motor_speed_kt: Option<f64>,
    /// Below this sailing speed toward the mark, the motor candidate joins
    /// the fan.
    pub motor_threshold_kt: f64,
}

/// How much weather the crew will go out in: one choice instead of three
/// numbers. No authority publishes operating limits for a cruising yacht;
/// these are Manx's own, chosen on the careful side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum Comfort {
    Cautious,
    #[default]
    Normal,
    Tough,
}

/// The weather a route may not pass through.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WeatherLimits {
    pub wind_kt: f64,
    pub gust_kt: f64,
    pub wave_m: f64,
    /// See [`RoutingConfig::max_opposed`].
    pub opposed: f64,
}

/// The share of the polar a cruising crew is taken to sail, by day and by
/// night, until the owner says otherwise. Polars are worked out for a racing
/// crew, a clean bottom and full attention; no authority publishes a figure
/// for the rest of us, so these are Manx's own.
pub const CREW_POLAR: (f64, f64) = (0.9, 0.8);

impl Comfort {
    pub const ALL: [Comfort; 3] = [Comfort::Cautious, Comfort::Normal, Comfort::Tough];

    pub fn label(self) -> &'static str {
        match self {
            Comfort::Cautious => "Cautious",
            Comfort::Normal => "Normal",
            Comfort::Tough => "Tough",
        }
    }

    /// The limits for a boat `loa_m` long (zero: not known, taken as 10 m).
    /// A smaller boat is stopped by a smaller sea, so waves go by length, up
    /// to a ceiling that no length raises.
    pub fn limits(self, loa_m: f64) -> WeatherLimits {
        let loa = if loa_m > 0.0 { loa_m } else { 10.0 };
        let (wind_kt, per_metre, ceiling, opposed) = match self {
            Comfort::Cautious => (20.0, 0.20, 2.5, 30.0),
            Comfort::Normal => (25.0, 0.25, 3.0, 40.0),
            Comfort::Tough => (30.0, 0.35, 4.0, 60.0),
        };
        WeatherLimits {
            wind_kt,
            gust_kt: wind_kt + 10.0,
            wave_m: (loa * per_metre).min(ceiling),
            opposed,
        }
    }
}

impl Default for RoutingConfig {
    fn default() -> Self {
        let limits = Comfort::default().limits(0.0);
        Self {
            dt_coastal_s: 3600,
            dt_offshore_s: 10800,
            heading_step_deg: 5.0,
            max_diverted_deg: 100.0,
            tack_penalty_day_s: 240,
            tack_penalty_night_s: 600,
            gybe_penalty_day_s: 240,
            gybe_penalty_night_s: 600,
            n_sectors: 256,
            arrival_radius_nm: 0.1,
            reroute_margin: 0.02,
            max_tws_kt: limits.wind_kt,
            max_gust_kt: limits.gust_kt,
            max_wave_m: limits.wave_m,
            max_opposed: limits.opposed,
            polar_day: 1.0,
            polar_night: 1.0,
            wave_penalty_coef: 0.03,
            offing_min_nm: 0.2,
            simplify_tolerance_nm: 0.1,
            motor_speed_kt: None,
            motor_threshold_kt: 2.0,
        }
    }
}

/// An ordered passage through waypoints.
#[derive(Debug, Clone, PartialEq)]
pub struct Route {
    pub id: Uuid,
    pub name: String,
    /// Ordered. The legs are derived from this sequence.
    pub waypoints: Vec<Uuid>,
    pub legs: Vec<Leg>,
    /// `Some` when the route was generated rather than drawn.
    pub generated: Option<RouteProvenance>,
    /// Foreign GPX route-level extensions, verbatim. See [`Waypoint`].
    pub foreign_extensions: String,
}

impl Route {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            waypoints: Vec::new(),
            legs: Vec::new(),
            generated: None,
            foreign_extensions: String::new(),
        }
    }

    /// Rebuild the legs from the waypoint sequence.
    ///
    /// Existing [`LegPlan`]s survive only where a leg still joins the same two
    /// waypoints — editing the middle of a route must not leave stale plans
    /// claiming ETAs for legs that no longer exist.
    /// Make every leg a rhumb line, and measure it as one.
    ///
    /// For routes the planners generate: they prove a leg clear of hazards
    /// along the straight line on the Mercator chart, which is the rhumb
    /// line. Followed as a great circle instead, a 30-mile east–west leg at
    /// 56°N would have the boat 90 m off the line that was checked while
    /// the cross-track error read zero.
    pub fn make_legs_rhumb(&mut self, set: &WaypointSet) {
        for leg in &mut self.legs {
            leg.kind = LegKind::RhumbLine;
        }
        self.recompute_legs(set);
    }

    pub fn recompute_legs(&mut self, set: &WaypointSet) {
        let old: Vec<Leg> = std::mem::take(&mut self.legs);
        self.legs = self
            .waypoints
            .windows(2)
            .filter_map(|pair| {
                let (from, to) = (pair[0], pair[1]);
                let (a, b) = (set.get(from)?, set.get(to)?);
                let kind = old
                    .iter()
                    .find(|l| l.from == from && l.to == to)
                    .map(|l| l.kind)
                    .unwrap_or_default();
                let (distance_nm, initial_bearing_deg) =
                    leg_measure(kind, a.position, b.position);
                // The times and wind of a leg are of that leg: with a mark
                // moved it is another.
                let same = |l: &&Leg| {
                    let turned = (l.initial_bearing_deg - initial_bearing_deg + 180.0).rem_euclid(360.0) - 180.0;
                    // Great circle or rhumb line, it is the same leg.
                    let slack = (0.01 * distance_nm).max(0.05);
                    (l.distance_nm - distance_nm).abs() < slack && (turned.to_radians() * distance_nm).abs() < slack
                };
                let plan = old
                    .iter()
                    .find(|l| l.from == from && l.to == to)
                    .filter(same)
                    .and_then(|l| l.plan.clone());
                Some(Leg {
                    from,
                    to,
                    kind,
                    distance_nm,
                    initial_bearing_deg,
                    plan,
                })
            })
            .collect();
    }

    pub fn total_distance_nm(&self) -> f64 {
        // From plain zero: the sum of no legs at all is a negative zero,
        // which printed as "-0.0 NM".
        self.legs.iter().fold(0.0, |nm, l| nm + l.distance_nm)
    }
}

/// Distance in nautical miles and initial bearing in degrees for one leg.
pub fn leg_measure(kind: LegKind, from: LatLon, to: LatLon) -> (f64, f64) {
    match kind {
        LegKind::GreatCircle => {
            let (m, bearing) = geo::range_bearing(from, to);
            (m / METRES_PER_NM, bearing.to_degrees())
        }
        LegKind::RhumbLine => {
            let (m, bearing) = rhumb(from, to);
            (m / METRES_PER_NM, bearing.to_degrees())
        }
    }
}

/// Rhumb-line distance (metres) and constant bearing (radians).
///
/// The straight line on the chart, which is a sphere's Mercator, measured on
/// the ellipsoid: a degree north and a degree east have their own length
/// there. The standard loxodrome formulas otherwise: the meridional-parts
/// stretch, and the mean-latitude correction `q` for the east–west term.
pub(crate) fn rhumb(a: LatLon, b: LatLon) -> (f64, f64) {
    let phi1 = a.lat.to_radians();
    let phi2 = b.lat.to_radians();
    let dphi = phi2 - phi1;
    // Wrap Δλ to ±π: a rhumb line never goes the long way round.
    let mut dlambda = (b.lon - a.lon).to_radians();
    if dlambda > std::f64::consts::PI {
        dlambda -= 2.0 * std::f64::consts::PI;
    } else if dlambda < -std::f64::consts::PI {
        dlambda += 2.0 * std::f64::consts::PI;
    }

    let dpsi = ((std::f64::consts::FRAC_PI_4 + phi2 / 2.0).tan()
        / (std::f64::consts::FRAC_PI_4 + phi1 / 2.0).tan())
    .ln();
    // Along a parallel Δψ → 0 and the ratio degenerates; cos φ is its limit.
    let q = if dpsi.abs() > 1e-12 { dphi / dpsi } else { phi1.cos() };

    let (north_r, east_r) = earth_radii((phi1 + phi2) / 2.0);
    let (north, east) = (dphi * north_r, q * dlambda * east_r);
    (north.hypot(east), east.atan2(north).rem_euclid(std::f64::consts::TAU))
}

/// How the WGS 84 ellipsoid curves at a latitude (radians): the radius, in
/// metres, for a step north and for one east.
pub(crate) fn earth_radii(lat: f64) -> (f64, f64) {
    const A: f64 = 6_378_137.0;
    const E2: f64 = 0.006_694_379_990_141;
    let w = 1.0 - E2 * lat.sin().powi(2);
    (A * (1.0 - E2) / w.powf(1.5), A / w.sqrt())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each step up allows more of everything; a longer boat takes a bigger
    /// sea, up to its ceiling; no length means the 10 m boat of the built-in
    /// polar.
    #[test]
    fn weather_limits_grow_with_the_choice_and_the_boat() {
        for loa in [0.0, 6.0, 10.0, 15.0, 30.0] {
            for w in Comfort::ALL.windows(2) {
                let (a, b) = (w[0].limits(loa), w[1].limits(loa));
                assert!(a.wind_kt < b.wind_kt && a.gust_kt < b.gust_kt && a.wave_m < b.wave_m && a.opposed < b.opposed);
            }
        }
        let normal = |loa| Comfort::Normal.limits(loa).wave_m;
        assert!(normal(8.0) < normal(12.0));
        assert_eq!(normal(12.0), normal(30.0));
        assert_eq!(normal(0.0), normal(10.0));
    }

    #[test]
    fn a_route_without_legs_is_zero_long() {
        assert_eq!(format!("{:.1}", Route::new("one mark").total_distance_nm()), "0.0");
    }

    fn set_of(points: &[(&str, f64, f64)]) -> (WaypointSet, Vec<Uuid>) {
        let mut set = WaypointSet::default();
        let ids = points
            .iter()
            .map(|(n, lat, lon)| set.insert(Waypoint::new(*n, *lat, *lon)))
            .collect();
        (set, ids)
    }

    #[test]
    fn legs_derive_from_the_waypoint_sequence() {
        let (set, ids) = set_of(&[
            ("start", 56.0, 11.0),
            ("mid", 56.5, 11.5),
            ("finish", 57.0, 11.0),
        ]);
        let mut route = Route::new("test");
        route.waypoints = ids.clone();
        route.recompute_legs(&set);

        assert_eq!(route.legs.len(), 2);
        assert_eq!(route.legs[0].from, ids[0]);
        assert_eq!(route.legs[0].to, ids[1]);
        // Each leg is about 34 nm (half a degree of lat and lon at 56 N),
        // and the total is their sum.
        assert!((33.5..35.0).contains(&route.legs[0].distance_nm), "{}", route.legs[0].distance_nm);
        let total = route.total_distance_nm();
        assert!((total - route.legs[0].distance_nm - route.legs[1].distance_nm).abs() < 1e-9);
        // First leg heads north-east, second north-west.
        assert!((0.0..90.0).contains(&route.legs[0].initial_bearing_deg));
        assert!((270.0..360.0).contains(&route.legs[1].initial_bearing_deg));
    }

    #[test]
    fn editing_the_route_does_not_leave_stale_plans() {
        let (set, ids) = set_of(&[("a", 56.0, 11.0), ("b", 56.5, 11.5), ("c", 57.0, 11.0)]);
        let mut route = Route::new("test");
        route.waypoints = ids.clone();
        route.recompute_legs(&set);
        route.legs[0].plan = Some(LegPlan {
            eta: DateTime::<Utc>::from_timestamp(1_700_000_000, 0).unwrap(),
            twa_deg: 45.0,
            tws_kt: 12.0,
            point_of_sail: PointOfSail::CloseHauled,
            expected_stw_kt: 6.0,
            tack_state: TackState::Starboard,
        });

        // Removing the middle waypoint destroys both old legs; the plan for
        // a leg that no longer exists must not survive onto the new one.
        route.waypoints.remove(1);
        route.recompute_legs(&set);
        assert_eq!(route.legs.len(), 1);
        assert!(route.legs[0].plan.is_none());

        // But a leg whose two marks survive keeps its plan and its kind,
        // even when an edit elsewhere renumbers the legs: here a new first
        // mark pushes b→c from leg 1 to leg 2.
        let (mut set, ids) = set_of(&[("a", 56.0, 11.0), ("b", 56.5, 11.5), ("c", 57.0, 11.0)]);
        let mut route = Route::new("again");
        route.waypoints = ids.clone();
        route.recompute_legs(&set);
        route.legs[1].kind = LegKind::RhumbLine;
        route.legs[1].plan = Some(LegPlan {
            eta: DateTime::<Utc>::from_timestamp(1_700_000_000, 0).unwrap(),
            twa_deg: 90.0,
            tws_kt: 10.0,
            point_of_sail: PointOfSail::BeamReach,
            expected_stw_kt: 6.5,
            tack_state: TackState::Port,
        });
        let new_first = set.insert(Waypoint::new("z", 55.5, 11.0));
        route.waypoints.insert(0, new_first);
        route.recompute_legs(&set);
        assert_eq!(route.legs.len(), 3);
        assert!(route.legs[0].plan.is_none() && route.legs[1].plan.is_none());
        assert_eq!((route.legs[2].from, route.legs[2].to), (ids[1], ids[2]));
        assert_eq!(route.legs[2].plan.as_ref().map(|p| p.tws_kt), Some(10.0));
        assert_eq!(route.legs[2].kind, LegKind::RhumbLine);
    }

    #[test]
    fn rhumb_agrees_with_the_geodesic_where_they_must() {
        // Along a meridian the rhumb line IS the geodesic.
        let a = LatLon::new(55.0, 11.0);
        let b = LatLon::new(57.0, 11.0);
        let (rm, rb) = rhumb(a, b);
        let (gm, _) = geo::range_bearing(a, b);
        assert!((rm - gm).abs() / gm < 1e-5, "rhumb {rm} vs geodesic {gm}");
        assert!(rb.to_degrees() < 0.01 || rb.to_degrees() > 359.99);

        // Due east along a parallel: bearing exactly 090, distance the
        // parallel's arc, and the Δψ→0 degenerate branch exercised.
        let a = LatLon::new(56.0, 11.0);
        let b = LatLon::new(56.0, 12.0);
        let (rm, rb) = rhumb(a, b);
        assert!((rb.to_degrees() - 90.0).abs() < 1e-9);
        let expected: f64 = (0..100)
            .map(|i| 11.0 + i as f64 / 100.0)
            .map(|lon| geo::distance_m(LatLon::new(56.0, lon), LatLon::new(56.0, lon + 0.01)))
            .sum();
        assert!((rm - expected).abs() < 0.1, "{rm} vs {expected}");

        // Aslant: again the sum of short geodesics between points on the
        // line, and the bearing of any of them.
        let (a, b) = (LatLon::new(54.0, 10.0), LatLon::new(56.0, 13.0));
        let north = |lat: f64| (std::f64::consts::FRAC_PI_4 + lat.to_radians() / 2.0).tan().ln();
        let on_line = |f: f64| {
            let y = north(a.lat) + f * (north(b.lat) - north(a.lat));
            LatLon::new(2.0 * y.exp().atan().to_degrees() - 90.0, a.lon + 3.0 * f)
        };
        let parts: Vec<_> = (0..200).map(|i| geo::range_bearing(on_line(i as f64 / 200.0), on_line((i + 1) as f64 / 200.0))).collect();
        let (rm, rb) = rhumb(a, b);
        let sum: f64 = parts.iter().map(|p| p.0).sum();
        assert!((rm - sum).abs() < 2.0, "{rm} vs {sum}");
        assert!((rb - parts[100].1).to_degrees().abs() < 0.02, "{rb} vs {}", parts[100].1);

        // Crossing the antimeridian goes the short way: east, one degree of
        // the equator, not 359 of them west.
        let (rm, rb) = rhumb(LatLon::new(0.0, 179.5), LatLon::new(0.0, -179.5));
        assert!((rb.to_degrees() - 90.0).abs() < 1e-9, "{}", rb.to_degrees());
        let one_degree = 6_378_137.0 * 1f64.to_radians();
        assert!((rm - one_degree).abs() < 1.0, "{rm} vs {one_degree}");
        // And back the other way, west.
        let (_, rb) = rhumb(LatLon::new(0.0, -179.5), LatLon::new(0.0, 179.5));
        assert!((rb.to_degrees() - 270.0).abs() < 1e-9, "{}", rb.to_degrees());
    }

    #[test]
    fn the_routing_defaults_are_the_specs() {
        let c = RoutingConfig::default();
        assert_eq!(c.dt_coastal_s, 3600);
        assert_eq!(c.heading_step_deg, 5.0);
        assert_eq!(c.n_sectors, 256);
        assert_eq!(c.arrival_radius_nm, 0.1);
        assert_eq!(c.reroute_margin, 0.02);
        // And the whole thing serializes, because provenance embeds it.
        let json = serde_json::to_string(&c).unwrap();
        let back: RoutingConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back, c);
    }
}
