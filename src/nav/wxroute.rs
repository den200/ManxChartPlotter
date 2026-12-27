//! Weather routing, end to end: forecast + polar + charts → a Route whose
//! legs carry their plan.
//!
//! This is the M5 orchestration. The pieces stay where they belong — GRIB in
//! [`super::grib`], the engine in [`super::isochrone`], hazards in
//! [`super::autoroute`] — and this module only wires a job: fetch the wind
//! over the passage box, quilt the same hazard grid the M3 router uses (both
//! routers must forbid exactly the same water), solve, and dress the result
//! as an ordinary [`Route`] with a [`LegPlan`] per leg and provenance enough
//! to reproduce it.

use chrono::{DateTime, TimeZone, Utc};

use crate::geo::LatLon;
use crate::render::projection::Projection;

use super::autoroute::{self, ChartSource, SafetyConfig};
use super::grib::{GribForecast, WaveForecast};
use super::isochrone::{self, IsochroneInput};
use super::model::{LegPlan, PointOfSail, Route, RouteProvenance, RoutingConfig, Waypoint};
use super::polar::Polar;
use super::water::{Shift, WaterLevel};

/// The polar Manx ships: a generic ~10 m performance cruiser, for trying
/// the feature before feeding in the real boat's numbers.
pub const DEFAULT_POLAR: &str = include_str!("../../assets/polars/default.pol");

#[derive(Debug)]
pub enum WxError {
    Grib(super::grib::GribError),
    Engine(super::isochrone::IsoError),
    Polar(super::polar::PolarError),
    /// The way there passes through more weather than the crew's limits
    /// allow, at the time the boat would be there.
    OverLimit {
        broken: isochrone::LimitBroken,
        at: LatLon,
        time_ms: i64,
    },
}

impl std::fmt::Display for WxError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WxError::Grib(e) => write!(f, "{e}"),
            WxError::Engine(e) => write!(f, "{e}"),
            WxError::Polar(e) => write!(f, "{e}"),
            WxError::OverLimit { broken, at, time_ms } => write!(
                f,
                "No route within your limits if you leave now: {broken}, near {} on {}. \
                 Leave later, or change the limits under Boat.",
                crate::nav::pointfx::place_label(at.lat, at.lon),
                local_time(*time_ms)
            ),
        }
    }
}

impl std::error::Error for WxError {}

/// Which limit, where and when, if that is what stopped the plan.
fn over_limit(e: &WxError) -> Option<String> {
    let WxError::OverLimit { broken, at, time_ms } = e else { return None };
    Some(format!("{broken}, near {} on {}", crate::nav::pointfx::place_label(at.lat, at.lon), local_time(*time_ms)))
}

fn local_time(ms: i64) -> String {
    Utc.timestamp_millis_opt(ms)
        .single()
        .map(|t| t.with_timezone(&chrono::Local).format("%a %d %b %H:%M").to_string())
        .unwrap_or_default()
}

pub struct WxJob<'a> {
    /// The safe corridor, found first: it decides where the boat may go,
    /// and the forecast decides how fast she gets there.
    pub corridor: &'a autoroute::Corridor,
    pub depart: DateTime<Utc>,
    pub polar: &'a Polar,
    /// For provenance: what to call the polar in the route's record.
    pub polar_name: &'a str,
    pub forecast: &'a GribForecast,
    /// Sea state, when the wave fetch succeeded. Waves are a refinement:
    /// a passage plans without them, never without wind.
    pub waves: Option<&'a WaveForecast>,
    /// Surface currents, same rule as waves.
    pub currents: Option<&'a super::currents::CurrentForecast>,
    pub config: &'a RoutingConfig,
    pub safety: &'a SafetyConfig,
}

pub struct WxPlanned {
    pub route: Route,
    pub waypoints: Vec<Waypoint>,
    pub arrival: DateTime<Utc>,
    pub warnings: Vec<String>,
    /// How well the weather models agree on it, where they do.
    pub agreement: Option<String>,
}

/// Open water, for the weather router: at least this far from anything the
/// chart calls unsafe, all along the corridor.
const OPEN_WATER_NM: f64 = 0.5;
/// An open stretch shorter than this is not worth an isochrone: it is timed
/// along the corridor with the rest of the confined water around it.
const MIN_OPEN_STRETCH_NM: f64 = 5.0;

/// Plan a sailing passage along a corridor.
///
/// The isochrone method is time-optimal where the water is open, and blind
/// in the rest of it: its steps are miles long and straight, and a dredged
/// channel or a harbour entrance is narrower than one of them. So the work
/// is split along the corridor the chart search already proved safe —
/// open stretches are sailed by isochrones, free to leave the corridor for
/// better wind; confined stretches follow it, timed through the polar with
/// the wind, current and sea of the hour they are sailed in. A route
/// therefore exists whenever safe water connects the ends, and is never
/// worse than the corridor sailed well.
pub fn plan(job: &WxJob<'_>, name: &str) -> Result<WxPlanned, WxError> {
    let c = job.corridor;
    let mut warnings = c.warnings.clone();
    let depart_ms = job.depart.timestamp_millis();

    let base = IsochroneInput {
        polar: job.polar,
        wind: job.forecast,
        grid: Some(&c.grid),
        start: c.start,
        finish: c.finish,
        depart_ms,
        config: job.config,
        dt_s: job.config.dt_coastal_s,
        offing_min_m: job.safety.offing_min_nm * crate::geo::METRES_PER_NM,
        current: job
            .currents
            .map(|c| c as &dyn isochrone::CurrentField),
        waves: job.waves.map(|w| w as &dyn isochrone::WaveField),
        // Gates await a UI.
        gates: &[],
    };

    let mut points = vec![isochrone::PlannedPoint {
        pos: c.start,
        time_ms: depart_ms,
        heading_deg: 0.0,
        twa_deg: 0.0,
        tws_kt: 0.0,
        stw_kt: 0.0,
        tack: super::model::TackState::Starboard,
        motoring: false,
    }];
    let mut t = depart_ms;
    let nm = crate::geo::METRES_PER_NM * c.k;
    let mut stretch_count = (0usize, 0usize);
    for stretch in stretches(c, OPEN_WATER_NM * nm, MIN_OPEN_STRETCH_NM * nm) {
        if isochrone::this_plan_cancelled() {
            return Err(WxError::Engine(isochrone::IsoError::Cancelled));
        }
        let (from, to) = (stretch.pts[0], *stretch.pts.last().unwrap());
        let mut sailed = false;
        if stretch.open {
            let len_nm = polyline_len(&stretch.pts) / nm;
            // Π₃, bounded: the configured step, but short enough that the
            // stretch takes several rings — a step as long as the stretch
            // has nothing to choose between.
            let configured = if len_nm < 60.0 {
                job.config.dt_coastal_s
            } else {
                job.config.dt_offshore_s
            };
            let dt_s = configured
                .min((len_nm / 6.0 / 8.0 * 3600.0) as u32)
                .max(600);
            let input = IsochroneInput {
                start: to_latlon(from),
                finish: to_latlon(to),
                depart_ms: t,
                dt_s,
                ..base
            };
            match isochrone::solve(&input) {
                Ok(iso) => {
                    t = iso.arrival_ms;
                    points.extend(iso.points.into_iter().skip(1));
                    sailed = true;
                    stretch_count.0 += 1;
                }
                Err(isochrone::IsoError::Cancelled) => {
                    return Err(WxError::Engine(isochrone::IsoError::Cancelled));
                }
                Err(e) => {
                    log::info!("wxroute: open stretch of {len_nm:.1} nm not solved: {e}");
                    warnings.push(format!(
                        "no better way was found across {len_nm:.0} NM of open water \
                         near {}; that stretch follows the charted route",
                        crate::nav::pointfx::place_label(to_latlon(from).lat, to_latlon(from).lon)
                    ));
                }
            }
        }
        if !sailed {
            for (pts, canal) in canal_runs(c, &stretch.pts) {
                let water = match (canal, stretch.open) {
                    (true, _) => Water::Canal,
                    (false, true) => Water::Open,
                    (false, false) => Water::Narrow,
                };
                let timed = time_polyline(&base, &pts, t, water, &mut warnings)?;
                if let Some(last) = timed.last() {
                    t = last.time_ms;
                }
                points.extend(timed);
            }
            stretch_count.1 += 1;
        }
    }
    log::info!(
        "wxroute: {} open stretch(es) by isochrone, {} along the corridor",
        stretch_count.0,
        stretch_count.1
    );
    // Stretch boundaries fall wherever the water changes, so a boundary can
    // leave a leg of a few metres. A point closer than a cable to the one
    // before goes, where the leg that replaces it is itself clear.
    let cable = 0.1 * nm;
    let mut i = 1;
    while i + 1 < points.len() {
        let (a, b, n) = (
            merc(points[i - 1].pos),
            merc(points[i].pos),
            merc(points[i + 1].pos),
        );
        // Not beside an opening bridge, where the points line the boat up.
        let at_gate = c.params.gates.near(b) < 1.0;
        // Nor where the engine starts or stops.
        let engine = points[i].motoring != points[i + 1].motoring;
        if !at_gate && !engine && (b[0] - a[0]).hypot(b[1] - a[1]) < cable && c.grid.segment_clear_by(a, n, &c.params) {
            points.remove(i);
        } else {
            i += 1;
        }
    }
    // The isochrones may leave the corridor for better wind, and they see
    // only what is forbidden, not what asks for care.
    if !warnings.iter().any(|w| w == autoroute::CAUTION_AREA_NOTE)
        && points
            .windows(2)
            .any(|w| c.grid.segment_asks_care(merc(w[0].pos), merc(w[1].pos)))
    {
        warnings.push(autoroute::CAUTION_AREA_NOTE.into());
    }
    let sailed: Vec<[f64; 2]> = points.iter().map(|p| merc(p.pos)).collect();
    warnings.splice(0..0, c.notes_on_the_way(&sailed));
    if let Ok(out) = std::env::var("MANX_ROUTE_DEBUG") {
        c.grid
            .debug_png(&sailed, std::path::Path::new(&format!("{out}.sailed.png")), 1600);
    }
    let iso = Isoroute2 {
        points,
        arrival_ms: t,
    };

    warnings.extend(beyond_the_forecast(job, iso.arrival_ms));

    // Dress the engine's points as a Route. Leg i runs point i → i+1, and the
    // engine stores the conditions of a leg on its END point.
    let mut route = Route::new(name);
    let mut waypoints = Vec::new();
    for (i, p) in iso.points.iter().enumerate() {
        let wpname = if i == 0 {
            "Start".to_string()
        } else if i + 1 == iso.points.len() {
            "Finish".to_string()
        } else {
            format!("WX-{i:02}")
        };
        let wp = Waypoint::new(wpname, p.pos.lat, p.pos.lon);
        route.waypoints.push(wp.id);
        waypoints.push(wp);
    }
    {
        let mut set = super::model::WaypointSet::default();
        for wp in &waypoints {
            set.insert(wp.clone());
        }
        route.recompute_legs(&set);
        // The engine clears its legs along straight Mercator segments.
        route.make_legs_rhumb(&set);
    }
    for (leg, end) in route.legs.iter_mut().zip(iso.points.iter().skip(1)) {
        leg.plan = Some(LegPlan {
            eta: Utc
                .timestamp_millis_opt(end.time_ms)
                .single()
                .unwrap_or(job.depart),
            twa_deg: end.twa_deg,
            tws_kt: end.tws_kt,
            point_of_sail: if end.motoring {
                PointOfSail::Motor
            } else {
                isochrone::point_of_sail(end.twa_deg.abs())
            },
            expected_stw_kt: end.stw_kt,
            tack_state: end.tack,
        });
    }
    route.generated = Some(RouteProvenance {
        generated_at: Utc::now(),
        grib_source: Some({
            let mut s = job.forecast.label.clone();
            if job.waves.is_some() {
                s.push_str(" + waves");
            }
            if job.currents.is_some() {
                s.push_str(" + currents");
            }
            s
        }),
        grib_run: job.forecast.run,
        polar: job.polar_name.to_string(),
        engine_params: job.config.clone(),
    });

    Ok(WxPlanned {
        route,
        waypoints,
        arrival: Utc
            .timestamp_millis_opt(iso.arrival_ms)
            .single()
            .unwrap_or(job.depart),
        warnings,
        agreement: None,
    })
}

/// What the forecast does not see of a passage that arrives then.
fn beyond_the_forecast(job: &WxJob<'_>, arrival_ms: i64) -> Vec<String> {
    let mut out = Vec::new();
    if job.forecast.valid_span().is_some_and(|(_, last)| arrival_ms > last) {
        out.push("the passage outruns the forecast — the last steps sail on its final field".into());
    }
    let ends = [
        ("waves", job.waves.and_then(|w| w.steps().last())),
        ("currents", job.currents.and_then(|c| c.steps().last())),
    ];
    for (what, last) in ends {
        if let Some(last) = last.filter(|t| arrival_ms > **t) {
            out.push(format!(
                "the {what} are forecast only to {} — after that the last ones known are used",
                local_time(*last)
            ));
        }
    }
    out
}

/// Sail a given way in a given wind: when it arrives, or what stops it.
/// What there is to say of it is added to `warnings`.
fn retime(
    job: &WxJob<'_>,
    wind: &GribForecast,
    pts: &[[f64; 2]],
    water: &[Water],
    waves: bool,
    warnings: &mut Vec<String>,
) -> Result<i64, WxError> {
    let base = IsochroneInput {
        polar: job.polar,
        wind,
        grid: None,
        start: job.corridor.start,
        finish: job.corridor.finish,
        depart_ms: job.depart.timestamp_millis(),
        config: job.config,
        dt_s: job.config.dt_coastal_s,
        offing_min_m: 0.0,
        current: job.currents.map(|c| c as &dyn isochrone::CurrentField),
        waves: job.waves.filter(|_| waves).map(|w| w as &dyn isochrone::WaveField),
        gates: &[],
    };
    let mut t = base.depart_ms;
    let mut i = 0;
    while i < water.len() {
        let n = water[i..].iter().take_while(|w| **w == water[i]).count();
        let done = time_polyline(&base, &pts[i..=i + n], t, water[i], warnings)?;
        t = done.last().map_or(t, |p| p.time_ms);
        i += n;
    }
    Ok(t)
}

/// What each leg of a planned way runs through, by the engine it was given.
fn water_of(c: &autoroute::Corridor, pts: &[[f64; 2]], motored: impl Iterator<Item = bool>) -> Vec<Water> {
    pts.windows(2)
        .zip(motored)
        .map(|(w, motored)| match (c.in_canal(lerp(w[0], w[1], 0.5)), motored) {
            (true, _) => Water::Canal,
            (false, true) => Water::Narrow,
            (false, false) => Water::Open,
        })
        .collect()
}

fn motored(leg: &super::model::Leg) -> bool {
    leg.plan.as_ref().is_some_and(|p| p.point_of_sail == PointOfSail::Motor)
}

/// Sail the finished route again on each weather model by itself. The plan
/// is made on the best local one and then their median: this says how far
/// apart they are, and which of them expect more than the crew's limits.
fn check_against_models(
    job: &WxJob<'_>,
    planned: &mut WxPlanned,
    members: &[(&'static str, GribForecast)],
) {
    let c = job.corridor;
    let pts: Vec<[f64; 2]> = planned.waypoints.iter().map(|w| merc(w.position)).collect();
    let water = water_of(c, &pts, planned.route.legs.iter().map(motored));
    let mut arrivals: Vec<(i64, &str)> = Vec::new();
    let mut over: Vec<String> = Vec::new();
    let mut short = 0;
    for (name, wind) in members {
        let Some((_, last)) = wind.valid_span() else { continue };
        // The sea is the same for all of them, and was looked at already.
        match retime(job, wind, &pts, &water, false, &mut Vec::new()) {
            // One that ends before the passage does has no say in when it
            // ends, only in the weather until then.
            Ok(_) if last < planned.arrival.timestamp_millis() => short += 1,
            Err(WxError::OverLimit { time_ms, .. }) if time_ms > last => short += 1,
            Ok(t) => arrivals.push((t, name)),
            Err(e) => over.extend(over_limit(&e).map(|why| format!("{name}: {why}"))),
        }
    }
    if !over.is_empty() {
        planned.warnings.insert(
            0,
            format!("{} OF {} WEATHER MODELS GO OVER YOUR LIMITS — {}", over.len(), arrivals.len() + short + over.len(), over.join("; ")),
        );
    }
    if arrivals.len() + over.len() < 2 {
        return;
    }
    let (Some(first), Some(last)) = (arrivals.iter().min(), arrivals.iter().max()) else { return };
    let apart = last.0 - first.0;
    let passage = (planned.arrival - job.depart).num_milliseconds();
    if apart > (passage * 15 / 100).max(3_600_000) {
        planned.warnings.push(format!(
            "the weather models disagree: arrival between {} ({}) and {} ({})",
            local_time(first.0),
            first.1,
            local_time(last.0),
            last.1
        ));
    } else if over.is_empty() {
        planned.agreement = Some(format!(
            "{} weather models agree within {} min",
            arrivals.len(),
            (apart as f64 / 60_000.0).ceil().max(1.0)
        ));
    }
}

/// The assembled plan: [`isochrone::PlannedPoint`]s start to finish.
struct Isoroute2 {
    points: Vec<isochrone::PlannedPoint>,
    arrival_ms: i64,
}

/// A piece of the corridor: open water (sailed by isochrones) or not.
struct Stretch {
    pts: Vec<[f64; 2]>,
    open: bool,
}

fn polyline_len(pts: &[[f64; 2]]) -> f64 {
    pts.windows(2)
        .map(|w| (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]))
        .sum()
}

fn to_latlon(p: [f64; 2]) -> LatLon {
    let (lat, lon) = Projection::to_wgs84(p[0], p[1]);
    LatLon::new(lat, lon)
}

/// Split the corridor where it passes from open water to confined and back.
///
/// Walked a cell at a time: a sample is open when the chart has nothing
/// unsafe within `open_m` of it. Open runs shorter than `min_open_m` count
/// as confined — an isochrone across a few miles gains nothing and risks
/// the most. Every boundary lies on the corridor, so the pieces join.
fn stretches(c: &autoroute::Corridor, open_m: f64, min_open_m: f64) -> Vec<Stretch> {
    // (position, index of the corridor vertex it follows, open, arc length)
    let mut samples: Vec<([f64; 2], usize, bool, f64)> = Vec::new();
    let mut arc = 0.0;
    for (vi, w) in c.points.windows(2).enumerate() {
        let len = (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
        let n = ((len / c.grid.res).ceil() as usize).max(1);
        for i in 0..n {
            let f = i as f64 / n as f64;
            let p = [w[0][0] + (w[1][0] - w[0][0]) * f, w[0][1] + (w[1][1] - w[0][1]) * f];
            let open = c
                .grid
                .cell_of(p)
                .is_some_and(|(x, y)| c.grid.hazard_distance(x, y) >= open_m)
                && !c.in_canal(p);
            samples.push((p, vi, open, arc + len * f));
        }
        arc += len;
    }
    let last = *c.points.last().unwrap();
    samples.push((last, c.points.len() - 1, false, arc));
    // The ends are confined by definition: a harbour, or a mark inshore.
    if let Some(first) = samples.first_mut() {
        first.2 = false;
    }

    // Runs of equal openness, as sample index ranges.
    let mut runs: Vec<(usize, usize, bool)> = Vec::new();
    for (i, s) in samples.iter().enumerate() {
        match runs.last_mut() {
            Some(r) if r.2 == s.2 => r.1 = i,
            _ => runs.push((i, i, s.2)),
        }
    }
    for r in runs.iter_mut() {
        if r.2 && samples[r.1].3 - samples[r.0].3 < min_open_m {
            r.2 = false;
        }
    }
    let mut merged: Vec<(usize, usize, bool)> = Vec::new();
    for r in runs {
        match merged.last_mut() {
            Some(m) if m.2 == r.2 => m.1 = r.1,
            _ => merged.push(r),
        }
    }

    // Each run becomes a polyline: its first sample, the corridor's own
    // vertices inside it, and the next run's first sample — so consecutive
    // stretches share their boundary point.
    let mut out = Vec::new();
    for (ri, &(a, b, open)) in merged.iter().enumerate() {
        let end = if ri + 1 < merged.len() { merged[ri + 1].0 } else { b };
        let mut pts = vec![samples[a].0];
        for v in (samples[a].1 + 1)..=samples[end].1 {
            if v < c.points.len() && samples[end].3 > 0.0 {
                let pv = c.points[v];
                if pv != samples[end].0 {
                    pts.push(pv);
                }
            }
        }
        pts.push(samples[end].0);
        pts.dedup_by(|p, q| (p[0] - q[0]).hypot(p[1] - q[1]) < 1.0);
        if pts.len() >= 2 {
            out.push(Stretch { pts, open });
        }
    }
    out
}

/// Sail a polyline in the order given, timing each leg through the polar
/// with the wind, current and sea met on it. Legs are taken two miles at a
/// time so the weather moves on as the boat does; a leg the wind heads is
/// timed as the beat (or the run) it becomes, but drawn as the leg. In
/// `narrow` water there is no room to tack, so there such a leg is planned
/// under engine instead, unless the engine cannot stem the stream.
///
/// Returns one point per vertex after the first. Where the polar has nothing
/// — calm, or no data — the leg is timed under engine at the configured speed
/// (or 4 kn), and the route says so. Weather over the crew's limits anywhere
/// on the way is an error, never a route.
fn time_polyline(
    base: &IsochroneInput<'_>,
    pts: &[[f64; 2]],
    depart_ms: i64,
    water: Water,
    warnings: &mut Vec<String>,
) -> Result<Vec<isochrone::PlannedPoint>, WxError> {
    use super::model::TackState;
    const CHUNK_NM: f64 = 2.0;
    const FALLBACK_MOTOR_KT: f64 = 4.0;
    // The limits are checked here, at every chunk, so that breaking one is
    // named; the leg solver would only say the leg cannot be sailed.
    let within_limits = |p: [f64; 2], t: i64| match isochrone::limit_broken(base, p, t) {
        Some(broken) => Err(WxError::OverLimit { broken, at: to_latlon(p), time_ms: t }),
        None => Ok(()),
    };
    let mut relaxed = base.config.clone();
    relaxed.max_tws_kt = f64::INFINITY;
    relaxed.max_gust_kt = f64::INFINITY;
    relaxed.max_wave_m = f64::INFINITY;
    relaxed.max_opposed = f64::INFINITY;
    let input = IsochroneInput {
        grid: None,
        config: &relaxed,
        ..*base
    };
    let sail_only = RoutingConfig { motor_speed_kt: None, ..relaxed.clone() };
    let under_sail = IsochroneInput { config: &sail_only, ..input };
    let tack_pen = base.config.tack_penalty_day_s as i64 * 1000;
    let gybe_pen = base.config.gybe_penalty_day_s as i64 * 1000;

    let mut out = Vec::new();
    let mut t = depart_ms;
    // No tack until the first leg is sailed: leaving on either is free.
    let mut tack: Option<TackState> = None;
    let (mut warned_calm, mut warned_foul, mut warned_narrow, mut warned_stream) = (false, false, false, false);
    let engine_kt = base.config.motor_speed_kt.unwrap_or(FALLBACK_MOTOR_KT);
    for w in pts.windows(2) {
        let (a, b) = (w[0], w[1]);
        let (lat, _) = Projection::to_wgs84(a[0], a[1]);
        let k = 1.0 / lat.to_radians().cos();
        let len = (b[0] - a[0]).hypot(b[1] - a[1]);
        let chunks = ((len / (CHUNK_NM * crate::geo::METRES_PER_NM * k)).ceil() as usize).max(1);
        // What the leg is named by: its first chunk, or the first under
        // engine, which the skipper has to know about even where part of the
        // leg is sailed — and the strongest wind on the way.
        let mut first: Option<(f64, f64, f64, TackState, bool)> = None;
        let mut strongest = 0.0f64;
        for i in 0..chunks {
            let p = lerp(a, b, i as f64 / chunks as f64);
            let q = lerp(a, b, (i + 1) as f64 / chunks as f64);
            let k = 1.0 / Projection::to_wgs84(p[0], (p[1] + q[1]) / 2.0).0.to_radians().cos();
            let hs = base.waves.and_then(|w| w.wave_height_m(p, t));
            within_limits(p, t)?;
            let wave_f = match hs {
                Some(h) if h > 0.0 && base.config.wave_penalty_coef > 0.0 => {
                    1.0 / (1.0 + base.config.wave_penalty_coef * h * h)
                }
                _ => 1.0,
            };
            let current = base
                .current
                .map(|c| c.current(p, t))
                .unwrap_or((0.0, 0.0));
            let (over_ground, kt) = base.wind.wind(p, t);
            let (wind_from, tws) = isochrone::wind_on_water(over_ground, kt, current);
            strongest = strongest.max(tws);
            let ground_m = (q[0] - p[0]).hypot(q[1] - p[1]) / k;
            // How long the leg takes when still water would take `still_ms`:
            // the stream along it helps or hinders, and one across it takes
            // the part of her speed that holds her on the line. One the boat
            // cannot stem has no answer, and is said rather than hidden.
            let foul = std::cell::Cell::new(false);
            // It beats the sails, not (yet) the engine.
            let too_strong = std::cell::Cell::new(false);
            let in_stream = |still_ms: i64| -> i64 {
                if ground_m < 1.0 || still_ms <= 0 {
                    return still_ms;
                }
                let along = (current.0 * (q[0] - p[0]) + current.1 * (q[1] - p[1])) / (ground_m * k);
                let across = (current.0 * (q[1] - p[1]) - current.1 * (q[0] - p[0])) / (ground_m * k);
                let speed = ground_m / (still_ms as f64 / 1000.0);
                let over_ground = (speed * speed - across * across).max(0.0).sqrt() + along;
                // Less than half a knot made good is not a passage.
                if over_ground < 0.25 || across.abs() >= speed {
                    foul.set(true);
                    return still_ms;
                }
                (ground_m / over_ground * 1000.0) as i64
            };
            // With the stream folded in first; if the heading-against-drift
            // iteration will not settle (a cross-stream at the edge of the
            // no-go zone), the leg is timed on the wind, and the stream's
            // push along it, rather than written off as calm.
            let legs = isochrone::closing_legs(
                &input, p, t, tack, q, k, wind_from, tws, current, wave_f, tack_pen, gybe_pen,
            )
            // Nor is it one under sail, however long she would hold out.
            .filter(|legs| {
                let takes = legs.last().map_or(0, |l| l.end_time_ms - t) - tack_pen - gybe_pen;
                current == (0.0, 0.0) || takes as f64 / 1000.0 * 0.25 <= ground_m
            })
            .or_else(|| {
                let mut legs = isochrone::closing_legs(
                    &input, p, t, tack, q, k, wind_from, tws, (0.0, 0.0), wave_f, tack_pen,
                    gybe_pen,
                )?;
                if let Some(end) = legs.last_mut() {
                    end.end_time_ms = t + in_stream(end.end_time_ms - t);
                }
                // Sails that cannot stem it are no way along: the engine may.
                if foul.replace(false) {
                    too_strong.set(true);
                    return None;
                }
                Some(legs)
            });
            let engine_ms = (ground_m / (engine_kt * wave_f * crate::geo::METRES_PER_NM / 3600.0)
                * 1000.0) as i64;
            // Under sail alone, would she have to tack (or gybe) her way along?
            let must_tack = || {
                isochrone::closing_legs(
                    &under_sail, p, t, tack, q, k, wind_from, tws, current, wave_f, tack_pen, gybe_pen,
                )
                .is_some_and(|l| l.len() > 1)
            };
            if water == Water::Canal || (water == Water::Narrow && must_tack()) {
                let end = in_stream(engine_ms);
                if !foul.replace(false) {
                    t += end;
                    if !first.is_some_and(|f| f.4) {
                        first = Some((0.0, tws, engine_kt * wave_f, tack.unwrap_or(TackState::Starboard), true));
                    }
                    if !warned_narrow {
                        warned_narrow = true;
                        let at = to_latlon(p);
                        let why = if water == Water::Canal { CANAL_NOTE } else { NARROW_NOTE };
                        warnings.push(format!(
                            "{why} {} — planned under engine at {engine_kt:.0} kn",
                            crate::nav::pointfx::place_label(at.lat, at.lon)
                        ));
                    }
                    continue;
                }
            }
            match legs {
                Some(legs) if !legs.is_empty() => {
                    let l0 = &legs[0];
                    first.get_or_insert((l0.twa_deg, l0.tws_kt, l0.stw_kt, l0.tack, l0.motoring));
                    let end = legs.last().unwrap();
                    tack = Some(end.tack);
                    t = end.end_time_ms;
                }
                _ => {
                    if too_strong.get() {
                        if !warned_foul {
                            warned_foul = true;
                            let at = to_latlon(p);
                            warnings.push(format!(
                                "the wind is too light to sail against the stream near {}; that \
                                 part is timed at {engine_kt:.0} kn under engine",
                                crate::nav::pointfx::place_label(at.lat, at.lon)
                            ));
                        }
                    } else if !warned_calm {
                        warned_calm = true;
                        warnings.push(format!(
                            "too little wind to sail part of the route; that part is timed \
                             at {engine_kt:.0} kn under engine"
                        ));
                    }
                    t += in_stream(engine_ms);
                    if !first.is_some_and(|f| f.4) {
                        first = Some((0.0, tws, engine_kt * wave_f, tack.unwrap_or(TackState::Starboard), true));
                    }
                }
            }
            if foul.get() && !warned_stream {
                warned_stream = true;
                let at = to_latlon(p);
                warnings.push(format!(
                    "the stream near {} runs against the boat as fast as she sails, or \
                     faster — wait for it to turn; the times from there on leave it out",
                    crate::nav::pointfx::place_label(at.lat, at.lon)
                ));
            }
        }
        let (twa, _, stw, leg_tack, motoring) =
            first.unwrap_or((0.0, 0.0, 0.0, tack.unwrap_or(TackState::Starboard), false));
        let heading = (b[0] - a[0]).atan2(b[1] - a[1]).to_degrees().rem_euclid(360.0);
        out.push(isochrone::PlannedPoint {
            pos: to_latlon(b),
            time_ms: t,
            heading_deg: heading,
            twa_deg: twa,
            tws_kt: strongest,
            stw_kt: stw,
            tack: leg_tack,
            motoring,
        });
    }
    if let Some(end) = pts.last() {
        within_limits(*end, t)?;
    }
    Ok(out)
}

/// Begins the note about narrow water the boat would have to tack through.
const NARROW_NOTE: &str = "no room to tack in the narrow water near";
/// Begins the note about a canal or a lock, where sailing is rarely allowed.
const CANAL_NOTE: &str = "through the canal or lock near";

/// The water a stretch runs through, as it bears on sail or engine.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Water {
    Open,
    /// Sailed, but no tacking: the engine takes over where she would have to.
    Narrow,
    /// A canal or a lock: under engine all the way.
    Canal,
}

/// Cut a way where it enters and leaves canals: each piece, and whether it
/// is one. Looked at every 50 m.
fn canal_runs(c: &autoroute::Corridor, pts: &[[f64; 2]]) -> Vec<(Vec<[f64; 2]>, bool)> {
    let mut runs: Vec<(Vec<[f64; 2]>, bool)> = Vec::new();
    for w in pts.windows(2) {
        let len = (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
        let n = if c.canals.is_empty() { 1 } else { ((len / (50.0 * c.k)).ceil() as usize).max(1) };
        for i in 0..n {
            let canal = c.in_canal(lerp(w[0], w[1], (i as f64 + 0.5) / n as f64));
            if runs.last().is_none_or(|r| r.1 != canal) {
                let from = lerp(w[0], w[1], i as f64 / n as f64);
                if let Some(r) = runs.last_mut().filter(|r| r.0.last() != Some(&from)) {
                    r.0.push(from);
                }
                runs.push((vec![from], canal));
            }
        }
        if let Some(r) = runs.last_mut() {
            r.0.push(w[1]);
        }
    }
    runs
}

fn lerp(a: [f64; 2], b: [f64; 2], f: f64) -> [f64; 2] {
    [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f]
}

/// §8.4's re-route hysteresis: adopt a new plan only when it earns its keep.
///
/// Dead-nose wind makes port-first and starboard-first exactly degenerate, so
/// a fresh forecast can flip the whole route for a 0.1 % gain — and a route
/// that flips is a route the crew stops trusting. The exception is spelled
/// out by the spec: a plan that has become *illegal* under the new forecast
/// is replaced regardless.
pub fn should_adopt(
    new_arrival: DateTime<Utc>,
    current_arrival: DateTime<Utc>,
    depart: DateTime<Utc>,
    margin: f64,
    current_violates_hard_constraint: bool,
) -> bool {
    if current_violates_hard_constraint {
        return true;
    }
    let current = (current_arrival - depart).num_milliseconds().max(1) as f64;
    let new = (new_arrival - depart).num_milliseconds() as f64;
    new < current * (1.0 - margin)
}

/// Find the safe corridor between two points, loading the charts around
/// them — and, when the way round lies outside the first box (a peninsula,
/// an island group), searching wider boxes before giving up. The error then
/// says how far afield the search went.
///
/// The way is sought for the lowest and the highest water forecast in the
/// next `hours`. If there is none so deep, the one the chart alone would
/// allow is given, and says at the top how much less water it may have.
#[allow(clippy::too_many_arguments)]
pub fn find_corridor(
    chart_dir: &std::path::Path,
    start: LatLon,
    finish: LatLon,
    hours: u32,
    cache_dir: &std::path::Path,
    safety: &SafetyConfig,
    progress: &mut impl FnMut(String),
    under_cables: &mut Option<autoroute::CableWay>,
) -> Result<autoroute::Corridor, String> {
    progress("Getting the water level…".into());
    let mut water = if autoroute::crosses_date_line(start, finish) {
        Err(String::new())
    } else {
        WaterLevel::fetch(&[start, finish], hours, cache_dir)
    };
    let now = Utc::now().timestamp_millis();
    let shift_of = |water: &Result<WaterLevel, String>, us: bool| {
        water.as_ref().ok()?.shift(us, now, now + hours as i64 * 3_600_000).filter(|s| s.lower_m >= 0.1 || s.higher_m >= 0.1)
    };
    let mut met = None;
    let mut found = search_corridor(chart_dir, start, finish, safety, &|us| shift_of(&water, us), &mut met, progress, under_cables);
    // A way round a headland or an island goes through water that was not
    // asked about. If that falls lower or stands higher, look again.
    if let (Ok(c), Ok(asked)) = (&found, &water) {
        let way: Vec<LatLon> = c.points.iter().map(|p| to_latlon(*p)).collect();
        if !way.iter().all(|p| asked.reaches(*p)) {
            let wider = WaterLevel::fetch(&way, hours, cache_dir);
            match &wider {
                Err(why) => {
                    if let Ok(c) = found.as_mut() {
                        c.warnings.push(format!("THE WATER LEVEL IS KNOWN ONLY NEAR THE ENDS ({why}). Check the tide on the way"));
                    }
                }
                Ok(_) if [false, true].into_iter().any(|us| is_worse(shift_of(&wider, us), shift_of(&water, us))) => {
                    water = wider;
                    found = search_corridor(chart_dir, start, finish, safety, &|us| shift_of(&water, us), &mut met, progress, under_cables);
                }
                Ok(_) => {}
            }
        }
    }
    let Some(met) = met else {
        return found.map(|mut c| {
            if let Err(why) = &water {
                c.warnings.push(format!("THE WATER LEVEL IS NOT KNOWN ({why}): the route goes by the charted depths. Check the tide, and what the wind has done to the water"));
            } else if hours >= MOST_HOURS {
                c.warnings.push("the water level is forecast for the first week only. After that the route goes by the charted depths".into());
            }
            c
        });
    };
    match found {
        Ok(mut c) => {
            c.warnings.push(water_note(&met, hours >= MOST_HOURS));
            Ok(c)
        }
        Err(e) if isochrone::this_plan_cancelled() => Err(e),
        Err(e) => {
            progress("Not deep enough at the lowest water. Trying the charted depths…".into());
            let mut c = search_corridor(chart_dir, start, finish, safety, &|_| None, &mut None, progress, under_cables)
                .map_err(|_| e)?;
            c.warnings.insert(0, shallow_warning(&met));
            Ok(c)
        }
    }
}

/// Does the sea depart so much further from the chart here than there that
/// the way has to be looked for again?
fn is_worse(here: Option<Shift>, there: Option<Shift>) -> bool {
    let of = |s: Option<Shift>| s.map_or((0.0, 0.0), |s| (s.lower_m, s.higher_m));
    let (here, there) = (of(here), of(there));
    here.0 >= there.0 + 0.1 || here.1 >= there.1 + 0.1
}

/// What a route found for the forecast's own water allowed for.
fn water_note(s: &Shift, beyond: bool) -> String {
    let mut parts = Vec::new();
    if s.lower_m >= 0.1 {
        parts.push(format!("{:.1} m less water than charted ({})", up_to_dm(s.lower_m), local_time(s.lowest_at.1)));
    }
    if s.higher_m >= 0.1 {
        parts.push(format!("{:.1} m less height under bridges ({})", up_to_dm(s.higher_m), local_time(s.highest_at.1)));
    }
    let beyond = if beyond { " for the first week. After that it goes by the charted depths" } else { "" };
    format!("allows for {}, as forecast{beyond}", parts.join(" and "))
}

fn shallow_warning(s: &Shift) -> String {
    let mut parts = Vec::new();
    if s.lower_m >= 0.1 {
        parts.push(format!("the water may be {:.1} m lower than charted, lowest {}", up_to_dm(s.lower_m), local_time(s.lowest_at.1)));
    }
    if s.higher_m >= 0.1 {
        parts.push(format!("bridges {:.1} m lower over the water, lowest {}", up_to_dm(s.higher_m), local_time(s.highest_at.1)));
    }
    format!(
        "NOT ENOUGH WATER OR HEIGHT AT ALL HOURS: {}, and no way clears that. Check the \
         shallowest parts and the bridges for the hour you pass",
        parts.join("; ")
    )
}

/// Rounded up to the decimetre, so it is never said smaller than it is.
fn up_to_dm(m: f64) -> f64 {
    (m * 10.0 - 1e-6).ceil() / 10.0
}

/// As far as the sea level is forecast.
const MOST_HOURS: u32 = 168;

/// How long the forecast has to reach for a passage at `kt`, with half as
/// much again for the way round, and `wait` hours before leaving.
fn hours_for(start: LatLon, finish: LatLon, kt: f64, wait: u32) -> u32 {
    let nm = crate::geo::distance_m(start, finish) / crate::geo::METRES_PER_NM;
    ((nm * 1.5 / kt).ceil() as u32 + 3 + wait).min(MOST_HOURS)
}

/// The charts a passage is planned on are the United States' own (NOAA
/// names its cells US…), which count depths from another low water.
fn us_charts(sources: &[ChartSource<'_>]) -> bool {
    sources.iter().filter(|s| s.info.name.starts_with("US")).count() * 2 > sources.len()
}

#[allow(clippy::too_many_arguments)]
fn search_corridor(
    chart_dir: &std::path::Path,
    start: LatLon,
    finish: LatLon,
    safety: &SafetyConfig,
    shift: &dyn Fn(bool) -> Option<Shift>,
    met: &mut Option<Shift>,
    progress: &mut impl FnMut(String),
    under_cables: &mut Option<autoroute::CableWay>,
) -> Result<autoroute::Corridor, String> {
    // Before any chart is read: the box between the ends would be the world.
    if autoroute::crosses_date_line(start, finish) {
        return Err(autoroute::PlanError::DateLine.to_string());
    }
    let mut searched_nm = 0.0;
    let mut disconnected = false;
    for (attempt, &factor) in autoroute::MARGIN_FACTORS.iter().enumerate() {
        if isochrone::this_plan_cancelled() {
            return Err("cancelled".into());
        }
        if attempt > 0 {
            progress("No way through nearby. Searching further around…".into());
        }
        let (found, unread) = with_chart_sources(chart_dir, start, finish, factor, |sources| {
            progress("Finding safe water…".into());
            *met = shift(us_charts(sources));
            let safety = &met.map_or(*safety, |s| safety.allowing_for(&s));
            let found = autoroute::corridor(sources, start, finish, safety, factor);
            use autoroute::PlanError::{Disconnected, Unreachable};
            if under_cables.is_none() && matches!(found, Ok(_) | Err(Unreachable | Disconnected)) {
                let nm = found.as_ref().ok().map(|c| c.nm());
                *under_cables =
                    autoroute::way_under_cables(sources, start, finish, safety, factor, nm);
            }
            found
        })?;
        match found {
            Ok(mut c) => {
                // First, where it will be read.
                c.warnings.splice(0..0, unread);
                return Ok(c);
            }
            Err(e @ (autoroute::PlanError::Unreachable | autoroute::PlanError::Disconnected)) => {
                let span_nm = crate::geo::distance_m(start, finish) / crate::geo::METRES_PER_NM;
                searched_nm = (span_nm * factor).max(8.0);
                disconnected = matches!(e, autoroute::PlanError::Disconnected);
                continue;
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    let canals = if safety.use_canals { "" } else { ". Canals and locks are switched off under Where to?" };
    if disconnected {
        return Err(format!("{}{canals}", autoroute::PlanError::Disconnected));
    }
    Err(format!(
        "no safe water connects the two points at {:.1} m draft, searching {searched_nm:.0} NM \
         around them — check the draft in the Boat window, and that both points are in charted \
         water{canals}",
        safety.draft_m
    ))
}

/// The offer of a way under cables of unknown height, in words.
pub fn cable_way_text(way: &autoroute::CableWay) -> String {
    format!(
        "There is a {:.0} NM way under an overhead cable near {}. The chart does not give its \
         height, so it was not used.",
        way.nm,
        crate::nav::pointfx::place_label(way.at.lat, way.at.lon)
    )
}

/// The motor route from a chart directory: the corridor itself, as a route.
pub fn motor_plan_from_chart_dir(
    chart_dir: &std::path::Path,
    start: LatLon,
    finish: LatLon,
    leave: Option<DateTime<Utc>>,
    cache_dir: &std::path::Path,
    safety: &SafetyConfig,
    mut progress: impl FnMut(String),
    under_cables: &mut Option<autoroute::CableWay>,
) -> Result<autoroute::Planned, String> {
    let hours = hours_for(start, finish, 4.0, hours_until(leave, Utc::now()));
    let corridor =
        find_corridor(chart_dir, start, finish, hours, cache_dir, safety, &mut progress, under_cables)?;
    Ok(autoroute::route_from_corridor(&corridor, start, finish))
}

/// What a sailing passage is planned from.
pub struct PlanRequest<'a> {
    pub chart_dir: &'a std::path::Path,
    pub start: LatLon,
    pub finish: LatLon,
    /// When to leave; now, if that is not given or has gone by.
    pub leave: Option<DateTime<Utc>>,
    /// How far ahead of leaving to fetch the forecast.
    pub hours: u32,
    pub cache_dir: &'a std::path::Path,
    pub polar_text: &'a str,
    pub polar_name: &'a str,
    pub config: &'a RoutingConfig,
    pub safety: &'a SafetyConfig,
    pub use_waves: bool,
    pub use_currents: bool,
    pub name: &'a str,
}

/// Hours from now until `leave`, rounded up.
pub fn hours_until(leave: Option<DateTime<Utc>>, now: DateTime<Utc>) -> u32 {
    leave.map_or(0, |t| ((t - now).num_minutes().max(0) as u32).div_ceil(60))
}

/// Everything fetched and found for a passage, before it is sailed.
struct Passage {
    corridor: autoroute::Corridor,
    polar: Polar,
    forecast: GribForecast,
    members: Vec<(&'static str, GribForecast)>,
    waves: Option<WaveForecast>,
    currents: Option<super::currents::CurrentForecast>,
    /// What could not be had.
    warnings: Vec<String>,
}

impl Passage {
    fn job<'a>(&'a self, ask: &'a PlanRequest<'_>, depart: DateTime<Utc>) -> WxJob<'a> {
        WxJob {
            corridor: &self.corridor,
            depart,
            polar: &self.polar,
            polar_name: ask.polar_name,
            forecast: &self.forecast,
            waves: self.waves.as_ref(),
            currents: self.currents.as_ref(),
            config: ask.config,
            safety: ask.safety,
        }
    }

    fn plan(&self, ask: &PlanRequest<'_>, depart: DateTime<Utc>) -> Result<WxPlanned, WxError> {
        let job = self.job(ask, depart);
        let mut planned = plan(&job, ask.name)?;
        check_against_models(&job, &mut planned, &self.members);
        planned.warnings.extend(self.warnings.iter().cloned());
        Ok(planned)
    }
}

/// Charts first: finding the corridor needs no weather, and a passage with
/// no safe water should say so before downloading a forecast for it. The
/// forecast is then fetched for the corridor's own area, which may be far
/// wider than the straight line between the ends. `wait` is how many hours
/// the boat may stay beyond the hour she was to leave.
fn prepare(
    ask: &PlanRequest<'_>,
    wait: u32,
    progress: &mut impl FnMut(String),
    under_cables: &mut Option<autoroute::CableWay>,
) -> Result<Passage, String> {
    let corridor = way_on_the_charts(ask, wait, progress, under_cables)?;
    with_weather(ask, wait, corridor, progress)
}

fn way_on_the_charts(
    ask: &PlanRequest<'_>,
    wait: u32,
    progress: &mut impl FnMut(String),
    under_cables: &mut Option<autoroute::CableWay>,
) -> Result<autoroute::Corridor, String> {
    super::grib::sweep_cache(ask.cache_dir, std::time::SystemTime::now());
    progress("Reading the charts…".into());
    let wet = hours_for(ask.start, ask.finish, 4.0, wait + hours_until(ask.leave, Utc::now()));
    find_corridor(ask.chart_dir, ask.start, ask.finish, wet, ask.cache_dir, ask.safety, progress, under_cables)
}

fn with_weather(
    ask: &PlanRequest<'_>,
    wait: u32,
    corridor: autoroute::Corridor,
    progress: &mut impl FnMut(String),
) -> Result<Passage, String> {
    let polar = Polar::parse(ask.polar_text).map_err(|e| e.to_string())?;
    // Every departure offered has to be seen to its end.
    let hours = ask.hours + hours_until(ask.leave, Utc::now()) + wait;
    let corridor_ll: Vec<LatLon> = corridor.points.iter().map(|p| to_latlon(*p)).collect();
    let area = super::grib::GeoBox::around(&corridor_ll, 0.75);

    // Every model that covers the passage; NOAA's own files, one model but
    // from another service, when they cannot be had.
    progress("Getting the wind forecast…".into());
    let near = super::grib::GeoBox::around(&corridor_ll, 0.3);
    let mut wind_warning = None;
    let (forecast, members) = match super::ensemble::Ensemble::fetch(near, hours, ask.cache_dir) {
        Ok(e) => (e.plan, e.members),
        Err(why) => {
            log::warn!("wxroute: no ensemble: {why}");
            progress("Getting the wind forecast from NOAA…".into());
            let one = GribForecast::fetch(
                super::grib::GribSource::NoaaGfs025,
                area,
                hours,
                ask.cache_dir,
                &mut *progress,
            )
            .map_err(|e| e.to_string())?;
            wind_warning = Some(format!("planned on one weather model only (GFS): {why}"));
            (one, Vec::new())
        }
    };

    // Waves are a refinement, so their failure is a warning, not an error:
    // the wave file for a run sometimes lags the atmosphere by an hour.
    let mut wave_warning = None;
    let waves = if ask.use_waves {
        progress("Getting the wave forecast…".into());
        match WaveForecast::fetch(
            super::grib::GribSource::NoaaGfs025,
            area,
            hours,
            ask.cache_dir,
            &mut *progress,
        ) {
            Ok(w) => Some(w),
            Err(e) => {
                wave_warning = Some(format!("planned without the waves: {e}"));
                None
            }
        }
    } else {
        None
    };

    let mut current_warning = None;
    let currents = if ask.use_currents {
        progress("Getting the current forecast…".into());
        match super::currents::CurrentForecast::fetch(area, hours) {
            Ok(c) => Some(c),
            Err(e) => {
                current_warning = Some(format!("planned without the currents, and without wind against current: {e}"));
                None
            }
        }
    } else {
        None
    };

    progress(format!(
        "Finding the fastest way over {:.0} NM…",
        polyline_len(&corridor.points) / (crate::geo::METRES_PER_NM * corridor.k)
    ));
    // The wave model does not reach into the small seas, and an empty field
    // would read as a flat one.
    let waves = waves.filter(|w| {
        let any = w.any_near(&corridor.points);
        if !any {
            wave_warning = Some("planned without the waves: none are forecast for these waters".into());
        }
        any
    });
    let warnings = wind_warning.into_iter().chain(wave_warning).chain(current_warning).collect();
    Ok(Passage { corridor, polar, forecast, members, waves, currents, warnings })
}

/// Hours after the one asked for at which leaving is tried.
const LEAVE_IN_H: [i64; 9] = [0, 3, 6, 9, 12, 15, 18, 21, 24];

/// The passage begun at one hour, or why it cannot be.
pub struct Departure {
    pub at: DateTime<Utc>,
    pub plan: Result<WxPlanned, String>,
}

/// The whole job from a chart directory — what both the CLI and the UI
/// button run, on whatever thread they own: the passage if the boat leaves
/// at the hour asked for, and every three hours for a day after. The first
/// is always that hour; later ones the forecast does not see to their end are left out. An error
/// if none can be sailed.
pub fn plan_from_chart_dir(
    ask: &PlanRequest<'_>,
    mut progress: impl FnMut(String),
    under_cables: &mut Option<autoroute::CableWay>,
) -> Result<Vec<Departure>, String> {
    let passage = prepare(ask, LEAVE_IN_H[LEAVE_IN_H.len() - 1] as u32, &mut progress, under_cables)?;
    progress("Comparing departure times…".into());
    let out = departures(&passage, ask, Utc::now());
    if isochrone::this_plan_cancelled() {
        return Err("cancelled".into());
    }
    if out.iter().all(|d| d.plan.is_err()) {
        let mut first = out.first().and_then(|d| d.plan.as_ref().err().cloned()).unwrap_or_default();
        if let Some(t) = ask.leave.filter(|t| out.first().is_some_and(|d| d.at == *t)) {
            let why = first.trim_end_matches('.');
            first = format!("No route if you leave {}: {why}.", local_time(t.timestamp_millis()));
        }
        return Err(match out.last().filter(|_| out.len() > 1) {
            Some(last) => format!("{first} Leaving at any hour up to {} is no better.", local_time(last.at.timestamp_millis())),
            None => first,
        });
    }
    Ok(out)
}

fn departures(passage: &Passage, ask: &PlanRequest<'_>, now: DateTime<Utc>) -> Vec<Departure> {
    let chosen = ask.leave.filter(|t| *t > now);
    let now = chosen.unwrap_or(now);
    let times: Vec<DateTime<Utc>> = LEAVE_IN_H.iter().map(|h| now + chrono::Duration::hours(*h)).collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let under = isochrone::plan_of_this_thread();
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get()).min(times.len());
    let mut done: Vec<(usize, Result<WxPlanned, WxError>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    isochrone::join_plan(under);
                    let mut mine = Vec::new();
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(at) = times.get(i) else { return mine };
                        mine.push((i, passage.plan(ask, *at)));
                    }
                })
            })
            .collect();
        handles.into_iter().flat_map(|h| h.join().expect("a planning thread")).collect()
    });
    done.sort_by_key(|d| d.0);
    let seen_to = passage.forecast.valid_span().map_or(i64::MIN, |s| s.1);
    let waves_to = passage.waves.as_ref().and_then(|w| w.steps().last().copied());
    let seen_to = seen_to.min(waves_to.unwrap_or(i64::MAX));
    done.into_iter()
        .filter(|(i, plan)| match plan {
            Ok(p) => *i == 0 || p.arrival.timestamp_millis() <= seen_to,
            Err(_) => *i == 0 || times[*i].timestamp_millis() <= seen_to,
        })
        .map(|(i, plan)| Departure {
            at: times[i],
            plan: plan.map_err(|e| match over_limit(&e) {
                // Its own words are about leaving now.
                Some(why) if i > 0 || chosen.is_some() => why,
                _ => e.to_string(),
            }),
        })
        .collect()
}

/// The departure worth waiting for: the shortest passage, if it saves a
/// tenth and twenty minutes on the first that can be sailed at all.
pub fn best_to_leave(departures: &[Departure]) -> Option<usize> {
    let took = |d: &Departure| d.plan.as_ref().ok().map(|p| (p.arrival - d.at).num_minutes());
    let first = departures.iter().find_map(took)?;
    let (i, best) = departures
        .iter()
        .enumerate()
        .filter_map(|(i, d)| Some((i, took(d)?)))
        .min_by_key(|(i, minutes)| (*minutes, *i))?;
    (best * 10 <= first * 9 && best + 20 <= first).then_some(i)
}

impl Departure {
    /// The strongest wind on the way, knots, and the hours under engine.
    pub fn wind_and_engine(&self) -> (f64, f64) {
        let Ok(p) = &self.plan else { return (0.0, 0.0) };
        let mut t = self.at;
        let (mut wind, mut engine) = (0.0f64, 0.0);
        for leg in &p.route.legs {
            let Some(plan) = &leg.plan else { continue };
            wind = wind.max(plan.tws_kt);
            if motored(leg) {
                engine += (plan.eta - t).num_seconds() as f64 / 3600.0;
            }
            t = plan.eta;
        }
        (wind, engine)
    }
}

/// The rest of a route being followed: the marks ahead, and whether the leg
/// to each was planned under engine.
pub type Remaining = Vec<(LatLon, bool)>;

/// The rest of `route` from leg `leg` on; with none, from its first mark.
pub fn remaining(route: &Route, marks: &super::model::WaypointSet, leg: Option<usize>) -> Remaining {
    let first = route.waypoints.first().filter(|_| leg.is_none()).map(|m| (*m, false));
    let legs = route.legs.iter().skip(leg.unwrap_or(0)).map(|l| (l.to, motored(l)));
    first.into_iter().chain(legs).filter_map(|(mark, engine)| Some((marks.get(mark)?.position, engine))).collect()
}

/// The newest forecast's word on a route under way.
pub enum Replanned {
    /// The route still holds: when it now arrives, and what to know of it.
    Keep(DateTime<Utc>, Vec<String>),
    /// There is a better one, and why.
    Better(Box<WxPlanned>, String),
    /// It leads into more weather than the crew's limits, and so does every
    /// other way.
    NoWay(String),
}

/// Plan again from where the boat is, and hold it against the rest of the
/// route she is on, both sailed in the newest forecast. §8.4: only a gain
/// worth changing course for is offered — or a way round weather the old
/// route would now meet.
pub fn replan(
    ask: &PlanRequest<'_>,
    rest: &Remaining,
    mut progress: impl FnMut(String),
) -> Result<Replanned, String> {
    if autoroute::crosses_date_line(ask.start, ask.finish) {
        return Err(autoroute::PlanError::DateLine.to_string());
    }
    let corridor = match way_on_the_charts(ask, 0, &mut progress, &mut None) {
        Ok(c) => c,
        Err(why) => return no_way_left(why, isochrone::this_plan_cancelled()),
    };
    // Whether it is clear needs no forecast.
    let blocked = not_clear(&corridor, ask, rest);
    match with_weather(ask, 0, corridor, &mut progress) {
        Ok(passage) => compare(&passage, ask, rest, Utc::now()).map_err(|e| e.to_string()),
        Err(why) => blocked.map(|b| Replanned::NoWay(format!("{b}. No other way was looked for: {why}"))).ok_or(why),
    }
}

/// The charts have no way from here to the end of the route any more: the
/// crew must hear that, asked or not.
fn no_way_left(why: String, cancelled: bool) -> Result<Replanned, String> {
    if cancelled {
        return Err(why);
    }
    Ok(Replanned::NoWay(format!("NO SAFE WAY TO THE END OF THIS ROUTE IS FOUND NOW: {why}")))
}

/// Where the rest of the route is not clear now, in words. Less water than
/// when it was planned, a chart that was corrected, or another draft.
fn not_clear(corridor: &autoroute::Corridor, ask: &PlanRequest<'_>, rest: &Remaining) -> Option<String> {
    let pts: Vec<[f64; 2]> = std::iter::once(ask.start).chain(rest.iter().map(|r| r.0)).map(merc).collect();
    let at = corridor.not_clear_at(&pts)?;
    let at = crate::nav::pointfx::place_label(at.lat, at.lon);
    Some(format!("THIS ROUTE IS NOT CLEAR NOW, near {at}: too little water or height, or a danger"))
}

fn compare(passage: &Passage, ask: &PlanRequest<'_>, rest: &Remaining, now: DateTime<Utc>) -> Result<Replanned, WxError> {
    const WORTH_MIN: i64 = 10;
    let job = passage.job(ask, now);
    let pts: Vec<[f64; 2]> = std::iter::once(ask.start).chain(rest.iter().map(|r| r.0)).map(merc).collect();
    let water = water_of(&passage.corridor, &pts, rest.iter().map(|r| r.1));
    let mut warnings: Vec<String> =
        passage.corridor.warnings.iter().filter(|w| *w != autoroute::CAUTION_AREA_NOTE).cloned().collect();
    warnings.extend(passage.warnings.iter().cloned());
    let old = retime(&job, &passage.forecast, &pts, &water, true, &mut warnings);
    let new = passage.plan(ask, now);
    if let Some(why) = not_clear(&passage.corridor, ask, rest) {
        return Ok(match new {
            Ok(new) => Replanned::Better(Box::new(new), format!("{why}. This one keeps clear")),
            Err(other) => Replanned::NoWay(format!("{why}. No other way was found: {other}")),
        });
    }
    match (old, new) {
        (Err(e), Ok(new)) => {
            let why = over_limit(&e).ok_or(e)?;
            Ok(Replanned::Better(Box::new(new), format!("THE NEW FORECAST GOES OVER YOUR LIMITS ON THIS ROUTE — {why}. This one keeps within them")))
        }
        (Err(e), Err(other)) => match over_limit(&e) {
            Some(why) => Ok(Replanned::NoWay(format!(
                "THE NEW FORECAST GOES OVER YOUR LIMITS AHEAD — {why}. No other way there keeps within them: think of shelter"
            ))),
            None => Err(other),
        },
        (Ok(old), new) => {
            let old = Utc.timestamp_millis_opt(old).single().unwrap_or(now);
            warnings.extend(beyond_the_forecast(&job, old.timestamp_millis()));
            let Ok(new) = new else { return Ok(Replanned::Keep(old, warnings)) };
            let gain = (old - new.arrival).num_minutes();
            if gain >= WORTH_MIN && should_adopt(new.arrival, old, now, ask.config.reroute_margin, false) {
                let text = format!("The new forecast has a better way: {gain} min sooner");
                Ok(Replanned::Better(Box::new(new), text))
            } else {
                Ok(Replanned::Keep(old, warnings))
            }
        }
    }
}

/// How old a followed route's forecast grows before it is looked at again.
const REPLAN_AFTER_H: i64 = 3;

/// Is it time to hold a followed route against a newer forecast? `looked` is
/// the last time that was done.
pub fn replan_due(route: &Route, looked: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    let Some(made) = route.generated.as_ref().filter(|g| g.grib_source.is_some()) else { return false };
    let last = looked.map_or(made.generated_at, |l| l.max(made.generated_at));
    // A boat still waiting for the hour she was planned to leave at is not
    // under way.
    let leaves = route.legs.first().and_then(|l| {
        let p = l.plan.as_ref()?;
        Some(p.eta - chrono::Duration::seconds((l.distance_nm / p.expected_stw_kt.max(0.5) * 3600.0) as i64))
    });
    now - last >= chrono::Duration::hours(REPLAN_AFTER_H) && leaves.is_none_or(|t| now >= t)
}

/// Load every chart touching the passage box and hand the sources to `f`.
///
/// A callback rather than a return value because the sources borrow the
/// catalog, the keys and the decryptor: the whole chain has to outlive the
/// use, and the closure scope is the honest way to say so. With its answer
/// comes a warning naming any chart that could not be read. The box is the
/// same [`autoroute::passage_box`] the grid is built on, so no part of the
/// grid is left to coarser charts than it should be.
pub fn with_chart_sources<T>(
    chart_dir: &std::path::Path,
    start: LatLon,
    finish: LatLon,
    margin_factor: f64,
    f: impl FnOnce(&[ChartSource<'_>]) -> T,
) -> Result<(T, Option<String>), String> {
    use crate::cache::CachedDecryptor;
    use crate::decrypt::KeyStore;
    use crate::senc::ChartCatalog;
    use crate::tiles::builder::TileBuilder;
    use std::collections::HashMap;
    use std::sync::Mutex;

    let mut keys = KeyStore::new();
    let _ = keys.load_chart_folder(chart_dir);
    let mut decryptor = CachedDecryptor::open("license");
    let catalog =
        ChartCatalog::from_chart_folder(chart_dir, &keys, &mut decryptor).map_err(|e| e.to_string())?;

    let k = 1.0 / ((start.lat + finish.lat) / 2.0).to_radians().cos();
    let (min, max) = autoroute::passage_box(merc(start), merc(finish), k, margin_factor);

    let chart_cache: crate::tiles::builder::ChartCache = Mutex::new(HashMap::new());
    let coverage_cache: crate::tiles::builder::CoverageCache = Mutex::new(HashMap::new());
    let decryptor = Mutex::new(decryptor);
    let builder = TileBuilder::with_cache(&catalog, &keys, &decryptor, &chart_cache, &coverage_cache);
    let mut loaded = Vec::new();
    let mut unread = catalog.unreadable.clone();
    for info in catalog.charts.iter().filter(|c| {
        c.extent_mercator.min_x <= max[0]
            && c.extent_mercator.max_x >= min[0]
            && c.extent_mercator.min_y <= max[1]
            && c.extent_mercator.max_y >= min[1]
    }) {
        if isochrone::this_plan_cancelled() {
            return Err("cancelled".into());
        }
        match builder.load_chart(info) {
            Ok(chart) => loaded.push((chart, info)),
            Err(e) => {
                unread.push(info.name.clone());
                log::warn!("route: skipping {}: {e}", info.name);
            }
        }
    }
    let sources: Vec<ChartSource> = loaded
        .iter()
        .map(|(data, info)| ChartSource { data, info })
        .collect();
    Ok((f(&sources), unread_warning(&unread)))
}

/// What to say about charts that could not be read. Water only they cover
/// stays closed, but where a coarser chart lies beneath, the route goes by
/// that one — and knows nothing of the rocks only the missing chart shows.
fn unread_warning(names: &[String]) -> Option<String> {
    const NAMED: usize = 5;
    if names.is_empty() {
        return None;
    }
    let more = match names.len().saturating_sub(NAMED) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    Some(format!(
        "CHARTS NOT READ: {}{more}. Dangers only they show are not avoided — do not use the \
         route where they lie until they load",
        names[..names.len().min(NAMED)].join(", ")
    ))
}

fn merc(p: LatLon) -> [f64; 2] {
    let (x, y) = Projection::to_mercator(p.lat, p.lon);
    [x, y]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plans what `tools/route_opinion.py` asks for, for it to check against
    /// the charts with a reader and rules of its own.
    #[test]
    #[ignore = "a tool: see tools/route_opinion.py"]
    fn plans_asked_for() {
        use std::io::Write;
        let var = |name| std::env::var(name).unwrap_or_else(|_| panic!("{name}"));
        let charts = std::path::PathBuf::from(var("MANX_CHARTS"));
        let mut out = std::fs::File::create(var("MANX_PLANS_OUT")).unwrap();
        for ask in std::fs::read_to_string(var("MANX_PLANS")).unwrap().lines() {
            let v: Vec<f64> = ask.split_whitespace().map(|x| x.parse().unwrap()).collect();
            let safety = SafetyConfig { draft_m: v[4], air_draft_m: v[5], ..Default::default() };
            let (from, to) = (LatLon::new(v[0], v[1]), LatLon::new(v[2], v[3]));
            let found = search_corridor(&charts, from, to, &safety, &|_| None, &mut None, &mut |_| {}, &mut None);
            let (points, warnings) = match found {
                Ok(c) => {
                    let plan = autoroute::route_from_corridor(&c, from, to);
                    (plan.waypoints.iter().map(|w| [w.position.lat, w.position.lon]).collect(), plan.warnings)
                }
                Err(why) => (Vec::new(), vec![why]),
            };
            let line = serde_json::json!({ "draft": v[4], "mast": v[5], "points": points, "warnings": warnings });
            writeln!(out, "{line}").unwrap();
        }
    }

    /// The names, but not two hundred of them.
    #[test]
    fn charts_that_could_not_be_read_are_named() {
        assert_eq!(unread_warning(&[]), None);
        let names: Vec<String> = (1..=7).map(|i| format!("DK{i}")).collect();
        assert!(unread_warning(&names[..1]).unwrap().contains("DK1. "));
        assert!(unread_warning(&names).unwrap().contains("DK5 and 2 more"));
    }

    struct Stream(f64, f64);
    impl isochrone::CurrentField for Stream {
        fn current(&self, _: [f64; 2], _: i64) -> (f64, f64) {
            (self.0, self.1)
        }
        fn max_speed_ms(&self) -> f64 {
            self.0.hypot(self.1)
        }
    }

    /// Two miles east in a flat calm, 4 kn under engine, against 6 kn of
    /// stream: nobody arrives, and the route has to say so instead of giving
    /// half an hour. Against 2 kn it is 2 NM at 2 kn made good, an hour; with
    /// 2 kn behind her, 20 minutes.
    #[test]
    fn a_stream_she_cannot_stem_is_reported() {
        let polar = Polar::parse(DEFAULT_POLAR).unwrap();
        let config = RoutingConfig { motor_speed_kt: None, ..RoutingConfig::default() };
        let calm = ConstantWind { from_deg: 0.0, tws_kt: 0.0 };
        let pts = [here(), sail_from(here(), 90.0, 2.0)];
        let kn = crate::geo::METRES_PER_NM / 3600.0;
        let go = |set_kt: f64| {
            let stream = Stream(set_kt * kn, 0.0);
            let input = IsochroneInput { current: Some(&stream), ..timing_input(&polar, &calm, None, &config) };
            let (hours, notes, _) = hours_and_notes(&input, &pts);
            (hours, notes.iter().filter(|n| n.contains("runs against the boat")).count())
        };
        assert_eq!(go(-6.0).1, 1);
        let (against, with) = (go(-2.0), go(2.0));
        assert_eq!((against.1, with.1), (0, 0));
        assert!((against.0 - 1.0).abs() < 0.01, "{against:?}");
        assert!((with.0 - 1.0 / 3.0).abs() < 0.01, "{with:?}");
        // Two knots of wind does not sail her against two of stream either:
        // the engine takes that hour too, and the route says so.
        let light = ConstantWind { from_deg: 0.0, tws_kt: 2.0 };
        let stream = Stream(-2.0 * kn, 0.0);
        let input = IsochroneInput { current: Some(&stream), ..timing_input(&polar, &light, None, &config) };
        let (hours, notes, _) = hours_and_notes(&input, &pts);
        assert!((hours - 1.0).abs() < 0.01, "{hours} h");
        assert_eq!(notes.iter().filter(|n| n.contains("too light to sail against the stream")).count(), 1, "{notes:?}");
    }

    /// Two miles east under engine at 4 kn with 3 kn setting south: she holds
    /// the line by heading up, and √(4² − 3²) = 2.65 kn is left along it.
    /// Five knots across is more than she makes: no holding the line at all.
    #[test]
    fn a_stream_across_the_leg_slows_her() {
        let polar = Polar::parse(DEFAULT_POLAR).unwrap();
        let config = RoutingConfig { motor_speed_kt: None, ..RoutingConfig::default() };
        let calm = ConstantWind { from_deg: 0.0, tws_kt: 0.0 };
        let pts = [here(), sail_from(here(), 90.0, 2.0)];
        let go = |set_kt: f64| {
            let stream = Stream(0.0, set_kt * crate::geo::METRES_PER_NM / 3600.0);
            let input = IsochroneInput { current: Some(&stream), ..timing_input(&polar, &calm, None, &config) };
            let (hours, notes, _) = hours_and_notes(&input, &pts);
            (hours, notes.iter().filter(|n| n.contains("runs against the boat")).count())
        };
        for south_or_north in [-3.0, 3.0] {
            let (hours, said) = go(south_or_north);
            assert!((hours - 2.0 / 7f64.sqrt()).abs() < 0.01 && said == 0, "{hours}");
        }
        assert_eq!(go(-5.0).1, 1);
    }

    /// Four miles, the first two in 12 kn and the last two in a calm: the
    /// engine runs, and the wind was 12 kn, though no one chunk says both.
    #[test]
    fn a_leg_tells_of_its_engine_and_its_strongest_wind() {
        struct Dies(f64);
        impl isochrone::WindField for Dies {
            fn wind(&self, p: [f64; 2], _: i64) -> (crate::nav::angles::Bam, f64) {
                (0, if p[0] < self.0 { 12.0 } else { 0.0 })
            }
        }
        let polar = Polar::parse(DEFAULT_POLAR).unwrap();
        let config = RoutingConfig::default();
        let pts = [here(), sail_from(here(), 90.0, 3.9)];
        let wind = Dies((pts[0][0] + pts[1][0]) / 2.0 - 1.0);
        let (_, _, legs) = hours_and_notes(&timing_input(&polar, &wind, None, &config), &pts);
        assert!(legs[0].motoring);
        assert_eq!(legs[0].tws_kt, 12.0);
    }

    #[test]
    fn the_shipped_polar_parses_and_sails() {
        let p = Polar::parse(DEFAULT_POLAR).expect("the built-in polar is valid");
        assert!(p.speed_kt(90.0, 12.0).unwrap() > 6.0);
        assert!(p.speed_kt(30.0, 12.0).is_none(), "no-go below 45");
        let vmg = p.vmg_at(12.0);
        assert!(vmg.beat_vmg_kt > 3.0 && vmg.run_vmg_kt > 4.0);
    }

    /// A corridor 30 km east along 56°N: land close along its first 3 km
    /// (a harbour approach), open sea after.
    fn corridor() -> autoroute::Corridor {
        use crate::nav::autoroute::grid::{Grid, SearchParams};
        let (x0, y0) = Projection::to_mercator(56.0, 11.0);
        let k = 1.0 / 56f64.to_radians().cos();
        let mut grid = Grid::new([x0 - 5_000.0, y0 - 20_000.0], [x0 + 60_000.0, y0 + 20_000.0], 50.0);
        // Shores 300 m either side of the first 5 km of plane.
        let (a, b) = (x0 - 5_000.0, x0 + 5_000.0);
        grid.stamp_triangle([[a, y0 + 300.0], [b, y0 + 300.0], [b, y0 + 3_000.0]], true);
        grid.stamp_triangle([[a, y0 + 300.0], [b, y0 + 3_000.0], [a, y0 + 3_000.0]], true);
        grid.stamp_triangle([[a, y0 - 300.0], [b, y0 - 300.0], [b, y0 - 3_000.0]], true);
        grid.stamp_triangle([[a, y0 - 300.0], [b, y0 - 3_000.0], [a, y0 - 3_000.0]], true);
        grid.finalize();
        let pts = vec![[x0, y0], [x0 + 55_000.0, y0]];
        autoroute::Corridor {
            grid,
            k,
            params: SearchParams::fixed(0.0, 0.0),
            start: to_latlon(pts[0]),
            finish: to_latlon(pts[1]),
            points: pts,
            warnings: Vec::new(),
            cables: Vec::new(),
            canals: Vec::new(),
            lanes: Vec::new(),
        }
    }

    /// The corridor splits where the water opens, the pieces join, and only
    /// the open piece is offered to the isochrones.
    #[test]
    fn a_corridor_splits_into_confined_and_open_stretches() {
        let c = corridor();
        let nm = crate::geo::METRES_PER_NM * c.k;
        let parts = stretches(&c, 0.5 * nm, 5.0 * nm);
        assert!(parts.len() >= 2, "{} stretch(es)", parts.len());
        assert!(!parts[0].open, "a harbour approach is confined");
        assert!(parts.iter().any(|p| p.open), "the sea beyond is open");
        for w in parts.windows(2) {
            assert_eq!(*w[0].pts.last().unwrap(), w[1].pts[0], "stretches must join");
        }
        assert_eq!(parts[0].pts[0], c.points[0]);
        assert_eq!(*parts.last().unwrap().pts.last().unwrap(), c.points[1]);
    }

    /// Timing along a corridor: a beam reach at the polar's speed, a dead
    /// beat at the beat's VMG and a dead run at the run's — never refused.
    /// The beat and the run pin the wind's "from": swapped, each would be
    /// timed as the other.
    #[test]
    fn corridor_legs_are_timed_through_the_polar() {
        let c = corridor();
        let polar = Polar::parse(DEFAULT_POLAR).unwrap();
        // No manoeuvre penalties: the pure geometry of each point of sail.
        let config = RoutingConfig {
            tack_penalty_day_s: 0,
            gybe_penalty_day_s: 0,
            ..RoutingConfig::default()
        };
        let input = |wind: &'static dyn isochrone::WindField| IsochroneInput {
            polar: &polar,
            wind,
            grid: None,
            start: c.start,
            finish: c.finish,
            depart_ms: 0,
            config: &config,
            dt_s: 3600,
            offing_min_m: 0.0,
            current: None,
            waves: None,
            gates: &[],
        };
        static BEAM: isochrone::ConstantWind = isochrone::ConstantWind { from_deg: 0.0, tws_kt: 12.0 };
        static HEAD: isochrone::ConstantWind = isochrone::ConstantWind { from_deg: 90.0, tws_kt: 12.0 };
        static ASTERN: isochrone::ConstantWind = isochrone::ConstantWind { from_deg: 270.0, tws_kt: 12.0 };
        let mut notes = Vec::new();
        let ground_nm = crate::geo::distance_m(c.start, c.finish) / crate::geo::METRES_PER_NM;

        let reach = time_polyline(&input(&BEAM), &c.points, 0, Water::Open, &mut notes).unwrap();
        let hours = reach.last().unwrap().time_ms as f64 / 3.6e6;
        let speed = polar.speed_kt(90.0, 12.0).unwrap();
        assert!((hours - ground_nm / speed).abs() < 0.05 * hours, "{hours} h");

        let vmg = polar.vmg_at(12.0);
        let beat = time_polyline(&input(&HEAD), &c.points, 0, Water::Open, &mut notes).unwrap();
        let beat_h = beat.last().unwrap().time_ms as f64 / 3.6e6;
        let expected = ground_nm / vmg.beat_vmg_kt as f64;
        assert!((beat_h - expected).abs() < 0.03 * expected, "beat {beat_h} h, expected {expected} h");

        let run = time_polyline(&input(&ASTERN), &c.points, 0, Water::Open, &mut notes).unwrap();
        let run_h = run.last().unwrap().time_ms as f64 / 3.6e6;
        let expected = ground_nm / vmg.run_vmg_kt as f64;
        assert!((run_h - expected).abs() < 0.03 * expected, "run {run_h} h, expected {expected} h");
        assert!(
            (beat_h - run_h).abs() > 0.1 * run_h,
            "the fixture cannot tell a beat from a run"
        );
        assert!(notes.is_empty(), "wind enough to sail: {notes:?}");
    }

    /// The whole job on a synthetic forecast: the route runs from the
    /// corridor's start to its finish, never across the charted shore, and
    /// every leg carries a plan whose ETA advances to the arrival.
    #[test]
    fn a_plan_is_a_route_with_a_plan_on_every_leg() {
        let c = corridor();
        let polar = Polar::parse(DEFAULT_POLAR).unwrap();
        let config = RoutingConfig::default();
        let safety = SafetyConfig::default();
        // 12 kn from the north everywhere, for six hours: the air moves
        // south, so v is negative.
        let ms = 12.0 * 1852.0 / 3600.0;
        let forecast = GribForecast::synthetic(
            vec![0, 6 * 3_600_000],
            vec![57.0, 55.0],
            vec![10.0, 13.0],
            vec![vec![0.0; 4], vec![0.0; 4]],
            vec![vec![-ms as f32; 4], vec![-ms as f32; 4]],
        );
        let depart = Utc.timestamp_millis_opt(0).single().unwrap();
        let planned = plan(
            &WxJob {
                corridor: &c,
                depart,
                polar: &polar,
                polar_name: "default",
                forecast: &forecast,
                waves: None,
                currents: None,
                config: &config,
                safety: &safety,
            },
            "test",
        )
        .expect("a beam reach along open water");

        let route = &planned.route;
        let set = {
            let mut set = crate::nav::model::WaypointSet::default();
            for wp in &planned.waypoints {
                set.insert(wp.clone());
            }
            set
        };
        let pos = |id| set.get(id).unwrap().position;
        assert!(crate::geo::distance_m(pos(route.waypoints[0]), c.start) < 1.0);
        assert!(crate::geo::distance_m(pos(*route.waypoints.last().unwrap()), c.finish) < 1.0);
        assert_eq!(route.legs.len(), route.waypoints.len() - 1);
        for leg in &route.legs {
            let (a, b) = (merc(pos(leg.from)), merc(pos(leg.to)));
            assert!(c.grid.segment_clear(a, b, 0.0), "a leg crosses the shore");
        }
        let mut eta = depart;
        for leg in &route.legs {
            let p = leg.plan.as_ref().expect("every leg is planned");
            assert!(p.eta > eta, "ETAs must advance");
            eta = p.eta;
            // North wind, heading east: a beam reach on port.
            assert!((p.twa_deg - 90.0).abs() < 15.0, "twa {}", p.twa_deg);
            assert!((p.tws_kt - 12.0).abs() < 0.01);
        }
        assert_eq!(eta, planned.arrival);
        let hours = (planned.arrival - depart).num_milliseconds() as f64 / 3.6e6;
        let ground_nm = crate::geo::distance_m(c.start, c.finish) / crate::geo::METRES_PER_NM;
        let reach = ground_nm / polar.speed_kt(90.0, 12.0).unwrap();
        assert!(hours > 0.95 * reach && hours < 1.2 * reach, "{hours} h vs {reach} h on the beam");
        let provenance = route.generated.as_ref().expect("a generated route says so");
        assert_eq!(provenance.polar, "default");
        assert!(planned.warnings.is_empty(), "{:?}", planned.warnings);
    }

    #[test]
    fn hysteresis_holds_the_course_for_marginal_gains() {
        let depart = Utc.timestamp_millis_opt(0).single().unwrap();
        let t = |h: f64| Utc.timestamp_millis_opt((h * 3.6e6) as i64).single().unwrap();
        // 1 % faster: not adopted at a 2 % margin.
        assert!(!should_adopt(t(9.9), t(10.0), depart, 0.02, false));
        // 5 % faster: adopted.
        assert!(should_adopt(t(9.5), t(10.0), depart, 0.02, true) );
        assert!(should_adopt(t(9.5), t(10.0), depart, 0.02, false));
        // Slower: never adopted on merit…
        assert!(!should_adopt(t(10.5), t(10.0), depart, 0.02, false));
        // …but always when the current plan has become illegal.
        assert!(should_adopt(t(10.5), t(10.0), depart, 0.02, true));
    }

    // ---- fixtures for the tests below ----

    use crate::nav::autoroute::grid::{Grid, SearchParams};
    use crate::nav::isochrone::{ConstantWaves, ConstantWind};
    use proptest::prelude::*;

    const H: i64 = 3_600_000;

    fn corridor_on(grid: Grid, k: f64, pts: Vec<[f64; 2]>) -> autoroute::Corridor {
        autoroute::Corridor {
            grid,
            k,
            params: SearchParams::fixed(0.0, 0.0),
            start: to_latlon(pts[0]),
            finish: to_latlon(*pts.last().unwrap()),
            points: pts,
            warnings: Vec::new(),
            cables: Vec::new(),
            canals: Vec::new(),
            lanes: Vec::new(),
        }
    }

    /// A corridor `len` plane metres east along 56°N, with shores 300 m
    /// either side of it over each `(from, to)` span (plane metres from the
    /// start) — [`corridor`], with the harbours where a test wants them.
    fn shore_corridor(len: f64, shores: &[(f64, f64)]) -> autoroute::Corridor {
        let (x0, y0) = Projection::to_mercator(56.0, 11.0);
        let k = 1.0 / 56f64.to_radians().cos();
        let mut grid =
            Grid::new([x0 - 5_000.0, y0 - 20_000.0], [x0 + len + 5_000.0, y0 + 20_000.0], 50.0);
        for &(from, to) in shores {
            let (a, b) = (x0 + from, x0 + to);
            for s in [1.0, -1.0] {
                grid.stamp_triangle([[a, y0 + s * 300.0], [b, y0 + s * 300.0], [b, y0 + s * 3_000.0]], true);
                grid.stamp_triangle([[a, y0 + s * 300.0], [b, y0 + s * 3_000.0], [a, y0 + s * 3_000.0]], true);
            }
        }
        grid.finalize();
        corridor_on(grid, k, vec![[x0, y0], [x0 + len, y0]])
    }

    /// A straight corridor across open sea — nothing unsafe anywhere — from
    /// `lat`, `lon`, displaced `d` plane metres, on a grid of `res` metres.
    fn open_corridor(lat: f64, lon: f64, d: [f64; 2], res: f64) -> autoroute::Corridor {
        let (x0, y0) = Projection::to_mercator(lat, lon);
        let end = [x0 + d[0], y0 + d[1]];
        let min = [x0.min(end[0]) - 20_000.0, y0.min(end[1]) - 20_000.0];
        let max = [x0.max(end[0]) + 20_000.0, y0.max(end[1]) + 20_000.0];
        let mut grid = Grid::new(min, max, res);
        grid.finalize();
        let mid_lat = Projection::to_wgs84(x0 + d[0] / 2.0, y0 + d[1] / 2.0).0;
        corridor_on(grid, 1.0 / mid_lat.to_radians().cos(), vec![[x0, y0], end])
    }

    /// `kt` from `from_deg`, the same everywhere and from 0 to `last_ms`.
    fn steady_forecast(from_deg: f64, kt: f64, last_ms: i64) -> GribForecast {
        let ms = kt * 1852.0 / 3600.0;
        // U/V point where the air goes: away from where it comes from.
        let toward = (from_deg + 180.0).to_radians();
        let (u, v) = ((ms * toward.sin()) as f32, (ms * toward.cos()) as f32);
        GribForecast::synthetic(
            vec![0, last_ms],
            vec![70.0, 40.0],
            vec![-10.0, 30.0],
            vec![vec![u; 4], vec![u; 4]],
            vec![vec![v; 4], vec![v; 4]],
        )
    }

    fn plan_with(
        c: &autoroute::Corridor,
        config: &RoutingConfig,
        safety: &SafetyConfig,
        forecast: &GribForecast,
    ) -> WxPlanned {
        let polar = Polar::parse(DEFAULT_POLAR).unwrap();
        plan(
            &WxJob {
                corridor: c,
                depart: Utc.timestamp_millis_opt(0).single().unwrap(),
                polar: &polar,
                polar_name: "default",
                forecast,
                waves: None,
                currents: None,
                config,
                safety,
            },
            "test",
        )
        .expect("a sailable passage")
    }

    fn positions(planned: &WxPlanned) -> Vec<[f64; 2]> {
        planned.waypoints.iter().map(|w| merc(w.position)).collect()
    }

    fn etas_ms(planned: &WxPlanned) -> Vec<i64> {
        planned
            .route
            .legs
            .iter()
            .map(|l| l.plan.as_ref().expect("every leg is planned").eta.timestamp_millis())
            .collect()
    }

    fn count(warnings: &[String], prefix: &str) -> usize {
        warnings.iter().filter(|w| w.starts_with(prefix)).count()
    }

    const NO_BETTER_WAY: &str = "no better way was found across";
    const NO_WIND: &str = "too little wind to sail part of the route";
    const OUTRUNS: &str = "the passage outruns the forecast";

    // ---- errors ----

    /// A routing error reads as the error underneath it: the user sees why
    /// the engine stopped, not that an engine exists.
    #[test]
    fn a_routing_error_says_what_went_wrong() {
        for e in [isochrone::IsoError::Unreachable, isochrone::IsoError::Cancelled] {
            let said = e.to_string();
            assert!(!said.is_empty());
            assert_eq!(WxError::Engine(e).to_string(), said);
        }
        let Err(polar) = Polar::parse("not a polar") else { panic!("garbage is not a polar") };
        let said = polar.to_string();
        assert_eq!(WxError::Polar(polar).to_string(), said);
    }

    // ---- plan(): where the isochrones sail and where the corridor does ----

    /// Open water begins half a mile from anything unsafe. A shore 300 m off
    /// the track that ends 5 km along it keeps the track confined until
    /// √((0.5 NM)² − (300 m)²) past its end: about 1630 plane metres at 56°N
    /// (half a mile is 0.5 × 1852 × sec 56° = 1656 plane m), give or take the
    /// few per cent of the distance field's chamfer metric. That boundary is
    /// the route's first turn point, and the points are named Start, WX-01…
    /// and Finish.
    #[test]
    fn the_harbour_approach_ends_half_a_mile_from_the_shore() {
        let c = shore_corridor(30_000.0, &[(-5_000.0, 5_000.0)]);
        let planned = plan_with(
            &c,
            &RoutingConfig::default(),
            &SafetyConfig::default(),
            &steady_forecast(0.0, 12.0, 48 * H),
        );
        let [x0, y0] = c.points[0];
        let boundary = positions(&planned)[1];
        let beyond = boundary[0] - (x0 + 5_000.0);
        assert!((1_400.0..1_800.0).contains(&beyond), "open water begins {beyond} m past the shore");
        assert!((boundary[1] - y0).abs() < 1.0, "the boundary lies on the corridor");

        let names: Vec<&str> = planned.waypoints.iter().map(|w| w.name.as_str()).collect();
        assert!(names.len() >= 3, "{names:?}");
        assert_eq!(names[0], "Start");
        assert_eq!(*names.last().unwrap(), "Finish");
        for (i, n) in names.iter().enumerate().take(names.len() - 1).skip(1) {
            assert_eq!(*n, format!("WX-{i:02}"));
        }
    }

    /// An isochrone told to keep 0.6 NM from the shore cannot leave an open
    /// stretch that begins 0.5 NM from it, so that stretch follows the
    /// corridor and the route says so — naming the open water's length:
    /// 30 000 m less the ~6 600 m approach is ~23 400 plane m, 7.1 NM at
    /// 3311 plane m to the mile.
    #[test]
    fn open_water_inside_the_isochrones_offing_follows_the_corridor_and_says_so() {
        let c = shore_corridor(30_000.0, &[(-5_000.0, 5_000.0)]);
        let safety = SafetyConfig { offing_min_nm: 0.6, ..SafetyConfig::default() };
        let planned =
            plan_with(&c, &RoutingConfig::default(), &safety, &steady_forecast(0.0, 12.0, 48 * H));
        let notes: Vec<&String> =
            planned.warnings.iter().filter(|w| w.starts_with(NO_BETTER_WAY)).collect();
        assert_eq!(notes.len(), 1, "{:?}", planned.warnings);
        assert!(notes[0].contains("across 7 NM of open water"), "{}", notes[0]);
        let y0 = c.points[0][1];
        for p in positions(&planned) {
            assert!((p[1] - y0).abs() < 1.0, "off the corridor at {p:?}");
        }
    }

    /// Two miles of open water between two harbour stretches is under the
    /// five-mile minimum: it is timed along the corridor, never offered to
    /// an isochrone — which here, kept 0.6 NM off, could not have sailed it
    /// and would have said so.
    #[test]
    fn a_short_run_of_open_water_is_not_worth_an_isochrone() {
        // Shores everywhere but a 9.9 km gap; half a mile from both its
        // ends leaves ~6.7 km, about 2 NM, of open water.
        let c = shore_corridor(20_000.0, &[(-5_000.0, 4_000.0), (13_900.0, 25_000.0)]);
        let safety = SafetyConfig { offing_min_nm: 0.6, ..SafetyConfig::default() };
        let planned =
            plan_with(&c, &RoutingConfig::default(), &safety, &steady_forecast(0.0, 12.0, 48 * H));
        assert_eq!(count(&planned.warnings, NO_BETTER_WAY), 0, "{:?}", planned.warnings);
        assert_eq!(planned.waypoints.len(), 2, "one confined stretch, one leg");
    }

    /// With harbours at both ends, the isochrones sail only the open water
    /// between them: they stop where the far approach begins, half a mile
    /// short of its shore, and the corridor takes the route in from there.
    /// No leg is sailed twice, so none has no length.
    #[test]
    fn an_open_stretch_ends_where_the_far_approach_begins() {
        let len = 35_000.0;
        let c = shore_corridor(len, &[(-5_000.0, 5_000.0), (len - 5_000.0, len + 5_000.0)]);
        // No offing: the isochrones could go anywhere the corridor goes.
        let safety = SafetyConfig { offing_min_nm: 0.0, ..SafetyConfig::default() };
        let planned =
            plan_with(&c, &RoutingConfig::default(), &safety, &steady_forecast(0.0, 12.0, 48 * H));
        assert!(planned.warnings.is_empty(), "{:?}", planned.warnings);
        let [x0, y0] = c.points[0];
        let far_shore = x0 + len - 5_000.0;
        let pts = positions(&planned);
        assert!(
            pts.iter().any(|p| (1_400.0..1_800.0).contains(&(far_shore - p[0])) && (p[1] - y0).abs() < 1.0),
            "no turn point where the far approach begins: {pts:?}"
        );
        for w in pts.windows(2) {
            assert!((w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]) > 1.0, "a leg of no length");
        }
    }

    /// Times of the isochrones' turn points after the confined first step:
    /// each is a node of a ring, so a whole number of steps after the open
    /// stretch began — which is when the first leg arrived.
    fn ring_offsets_ms(planned: &WxPlanned) -> Vec<i64> {
        let etas = etas_ms(planned);
        let t0 = etas[0];
        etas[1..etas.len() - 1].iter().map(|t| t - t0).collect()
    }

    /// Twenty miles NE in open sea, sampled every ~400 plane metres. The
    /// first sample ends the confined start (the ends are confined by
    /// definition), and at ~399 m — over a cable, 332 plane m here — it stays
    /// a turn point. Under 60 NM the step is the coastal one, 840 s, being
    /// shorter than eight rings at six knots (~1490 s) would be.
    #[test]
    fn an_open_stretch_under_sixty_miles_is_stepped_at_the_coastal_step() {
        let k = 1.0 / 56f64.to_radians().cos();
        let side = 20.0 * 1852.0 * k / 2f64.sqrt();
        let c = open_corridor(56.0, 11.0, [side, side], 400.0);
        let config = RoutingConfig { dt_coastal_s: 840, dt_offshore_s: 10_800, ..RoutingConfig::default() };
        let planned =
            plan_with(&c, &config, &SafetyConfig::default(), &steady_forecast(315.0, 12.0, 48 * H));
        assert!(planned.warnings.is_empty(), "{:?}", planned.warnings);

        let [w0, w1] = [c.points[0], c.points[1]];
        let len = (w1[0] - w0[0]).hypot(w1[1] - w0[1]);
        let step = len / (len / 400.0).ceil();
        let first = positions(&planned)[1];
        let out = (first[0] - w0[0]).hypot(first[1] - w0[1]);
        assert!((out - step).abs() < 0.01, "first turn point {out} m out, the first step is {step} m");

        let offsets = ring_offsets_ms(&planned);
        assert!(!offsets.is_empty(), "the isochrones left no ring node");
        for o in offsets {
            assert_eq!(o % 840_000, 0, "a ring node {o} ms in: not a whole number of 840 s steps");
        }
    }

    /// Π₃, bounded: the configured step, but no longer than eight rings at
    /// six knots across the stretch. About 54 NM of open water would take
    /// 54 / 6 / 8 h ≈ 4050 s rings, under the 7200 s coastal step.
    #[test]
    fn an_open_stretch_is_crossed_in_eight_rings_at_six_knots_when_the_step_allows() {
        let k = 1.0 / 56f64.to_radians().cos();
        let side = 54.5 * 1852.0 * k / 2f64.sqrt();
        let c = open_corridor(56.0, 11.0, [side, side], 400.0);
        let config = RoutingConfig { dt_coastal_s: 7_200, dt_offshore_s: 10_800, ..RoutingConfig::default() };
        let planned =
            plan_with(&c, &config, &SafetyConfig::default(), &steady_forecast(315.0, 12.0, 48 * H));
        assert!(planned.warnings.is_empty(), "{:?}", planned.warnings);

        // The open stretch runs from the first sample, one grid step out,
        // to the end.
        let [w0, w1] = [c.points[0], c.points[1]];
        let n = ((w1[0] - w0[0]).hypot(w1[1] - w0[1]) / 400.0).ceil();
        let f = 1.0 / n;
        let s1 = [w0[0] + (w1[0] - w0[0]) * f, w0[1] + (w1[1] - w0[1]) * f];
        let open_nm = (w1[0] - s1[0]).hypot(w1[1] - s1[1]) / (crate::geo::METRES_PER_NM * c.k);
        assert!(open_nm > 53.0 && open_nm < 55.0, "{open_nm}");
        let dt = (open_nm / 6.0 / 8.0 * 3600.0) as u32;
        assert!(dt > 3_600 && dt < 7_200, "{dt}");

        let offsets = ring_offsets_ms(&planned);
        assert!(!offsets.is_empty(), "the isochrones left no ring node");
        for o in offsets {
            assert_eq!(o % (dt as i64 * 1000), 0, "a ring node {o} ms in: not a whole number of {dt} s steps");
        }
    }

    /// The confined first step of a corridor sampled every 200 plane metres
    /// ends inside a cable (332 plane m at 56°N) of the start: the point
    /// goes, and the open water is sailed from the start.
    #[test]
    fn a_turn_point_closer_than_a_cable_to_the_last_goes() {
        let k = 1.0 / 56f64.to_radians().cos();
        let c = open_corridor(56.0, 11.0, [6.0 * 1852.0 * k, 0.0], 200.0);
        let planned = plan_with(
            &c,
            &RoutingConfig::default(),
            &SafetyConfig::default(),
            &steady_forecast(0.0, 12.0, 48 * H),
        );
        let pts = positions(&planned);
        let cable = 0.1 * crate::geo::METRES_PER_NM * c.k;
        for w in pts.windows(2) {
            let d = (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
            assert!(d >= cable, "a leg of {d} m, under a cable ({cable} m), survived");
        }
    }

    /// "Closer than a cable" goes; a point exactly a cable from the last is
    /// not closer, and stays. The corridor's scale is chosen so that a cable
    /// (0.1 NM of ground, in plane metres) is exactly its first leg.
    #[test]
    fn a_turn_point_exactly_a_cable_from_the_last_stays() {
        let y0 = Projection::to_mercator(62.4, 0.0).1;
        let (a, v, b) = ([0.0, y0], [400.0, y0], [4_000.0, y0]);
        let (pa, pv) = (merc(to_latlon(a)), merc(to_latlon(v)));
        let d = (pv[0] - pa[0]).hypot(pv[1] - pa[1]);
        let near = (d / (0.1 * crate::geo::METRES_PER_NM)).to_bits();
        let k = (0..2_000u64)
            .flat_map(|i| [near + i, near - i])
            .map(f64::from_bits)
            .find(|&k| 0.1 * (crate::geo::METRES_PER_NM * k) == d)
            .expect("a scale whose cable is exactly the first leg");
        assert!((k - 1.0 / 62.4f64.to_radians().cos()).abs() < 1e-2, "{k} is not about sec 62.4°");
        let mut grid = Grid::new([-5_000.0, y0 - 5_000.0], [10_000.0, y0 + 5_000.0], 50.0);
        grid.finalize();
        let c = corridor_on(grid, k, vec![a, v, b]);
        let planned = plan_with(
            &c,
            &RoutingConfig::default(),
            &SafetyConfig::default(),
            &steady_forecast(0.0, 12.0, 48 * H),
        );
        assert_eq!(planned.waypoints.len(), 3, "the turn point a cable out was dropped");
    }

    /// A jog of 225 m round a hazard: its corner is within a cable of the
    /// turn before it, but cutting it would cross the hazard, so it stays —
    /// "where the leg that replaces it is itself clear" is not met.
    #[test]
    fn a_short_jog_round_a_hazard_is_kept() {
        let (x0, y0) = Projection::to_mercator(56.0, 11.0);
        let mut grid = Grid::new([x0 - 5_000.0, y0 - 5_000.0], [x0 + 10_000.0, y0 + 5_000.0], 50.0);
        let x1 = x0 + 2_000.0;
        grid.stamp_triangle([[x1 + 900.0, y0 + 60.0], [x1 + 1_100.0, y0 + 60.0], [x1 + 1_000.0, y0 + 140.0]], true);
        grid.finalize();
        let pts = vec![[x0, y0], [x1, y0], [x1, y0 + 225.0], [x1 + 2_000.0, y0 + 225.0]];
        assert!(!grid.segment_clear(pts[1], pts[3], 0.0), "the fixture's short cut must be blocked");
        for (i, w) in pts.windows(2).enumerate() {
            assert!(grid.segment_clear(w[0], w[1], 0.0), "the fixture's leg {i} must be clear");
        }
        let c = corridor_on(grid, 1.0 / 56f64.to_radians().cos(), pts.clone());
        let planned = plan_with(
            &c,
            &RoutingConfig::default(),
            &SafetyConfig::default(),
            &steady_forecast(0.0, 12.0, 48 * H),
        );
        let names: Vec<&str> = planned.waypoints.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["Start", "WX-01", "WX-02", "Finish"]);
        for (p, q) in positions(&planned).iter().zip(&pts) {
            assert!((p[0] - q[0]).hypot(p[1] - q[1]) < 0.01, "{p:?} is not the corridor's {q:?}");
        }
    }

    /// A corridor 4 km east through a caution area, carrying `warnings`.
    fn caution_corridor(warnings: Vec<String>) -> autoroute::Corridor {
        let (x0, y0) = Projection::to_mercator(56.0, 11.0);
        let mut grid = Grid::new([x0 - 5_000.0, y0 - 5_000.0], [x0 + 10_000.0, y0 + 5_000.0], 50.0);
        grid.stamp_care([[x0 + 1_900.0, y0 - 500.0], [x0 + 2_100.0, y0 - 500.0], [x0 + 2_000.0, y0 + 500.0]]);
        grid.finalize();
        let mut c = corridor_on(grid, 1.0 / 56f64.to_radians().cos(), vec![[x0, y0], [x0 + 4_000.0, y0]]);
        c.warnings = warnings;
        c
    }

    /// A route through a caution area says so — once, whether or not the
    /// corridor search already did, and beside whatever else it said.
    #[test]
    fn a_route_through_a_caution_area_says_so_once() {
        let note = autoroute::CAUTION_AREA_NOTE.to_string();
        let other = "an unrelated corridor note".to_string();
        for given in [vec![], vec![note.clone()], vec![other.clone()]] {
            let c = caution_corridor(given.clone());
            let planned = plan_with(
                &c,
                &RoutingConfig::default(),
                &SafetyConfig::default(),
                &steady_forecast(0.0, 12.0, 48 * H),
            );
            let notes = planned.warnings.iter().filter(|w| **w == note).count();
            assert_eq!(notes, 1, "given {given:?}: {:?}", planned.warnings);
            for g in &given {
                assert!(planned.warnings.contains(g), "lost {g:?}");
            }
        }
    }

    /// Twenty miles east, 5 kn under engine where there is no wind. Models
    /// that give the same northerly agree; one that gives a calm arrives
    /// hours later, and is named; one with gusts over the limit is named
    /// first, with the limit; one that ends before the passage has no say in
    /// the arrival, but is heard on the weather until then.
    #[test]
    fn a_plan_says_where_the_weather_models_differ() {
        use crate::nav::ensemble::{answer, Ensemble};
        let nm = 1852.0 / 56f64.to_radians().cos();
        let c = open_corridor(56.0, 11.0, [20.0 * nm, 0.0], 200.0);
        let polar = Polar::parse(DEFAULT_POLAR).unwrap();
        let config = RoutingConfig { motor_speed_kt: Some(4.0), max_gust_kt: 30.0, ..Default::default() };
        let safety = SafetyConfig::default();
        let steady = |kt: f32, gust: f32, hours: usize| vec![(kt, 0.0, Some(gust)); hours];
        let checked = |models: &[(&str, Vec<(f32, f32, Option<f32>)>)]| {
            let e = Ensemble::for_test(&answer(4, 24, models), &[55.0, 57.0], &[10.0, 13.0]).unwrap();
            let job = WxJob {
                corridor: &c,
                depart: Utc.timestamp_millis_opt(0).single().unwrap(),
                polar: &polar,
                polar_name: "default",
                forecast: &e.plan,
                waves: None,
                currents: None,
                config: &config,
                safety: &safety,
            };
            let mut p = plan(&job, "test").unwrap();
            check_against_models(&job, &mut p, &e.members);
            p
        };
        let (ec, icon, gfs) = ("ecmwf_ifs025", "icon_seamless", "gfs_seamless");
        let same = checked(&[(ec, steady(12.0, 15.0, 24)), (icon, steady(12.0, 15.0, 24)), (gfs, steady(12.0, 15.0, 1))]);
        assert_eq!(same.agreement.as_deref(), Some("2 weather models agree within 1 min"), "{:?}", same.warnings);
        assert_eq!(count(&same.warnings, "model"), 0);

        // 20 NM at 4 kn is 5 h; a beam reach in 12 kn takes about 3.
        let calm = checked(&[(ec, steady(12.0, 15.0, 24)), (icon, steady(12.0, 15.0, 24)), (gfs, steady(0.0, 0.0, 24))]);
        assert_eq!(calm.agreement, None);
        let said = calm.warnings.iter().find(|w| w.starts_with("the weather models disagree")).expect("said");
        assert!(said.contains("(ECMWF) and") && said.ends_with(&format!("{} (GFS)", local_time(5 * H))), "{said}");

        let gusty = checked(&[(ec, steady(12.0, 15.0, 24)), (icon, steady(12.0, 15.0, 24)), (gfs, steady(12.0, 33.5, 24))]);
        assert!(gusty.warnings[0].starts_with("1 OF 3 WEATHER MODELS GO OVER YOUR LIMITS — GFS: gusts 34 kn"), "{:?}", gusty.warnings);
        assert_eq!(gusty.agreement, None);

        let short = checked(&[(ec, steady(12.0, 15.0, 24)), (icon, steady(12.0, 15.0, 24)), (gfs, steady(12.0, 33.5, 2))]);
        let rest = checked(&[(ec, steady(12.0, 15.0, 24)), (icon, steady(12.0, 15.0, 2)), (gfs, steady(12.0, 33.5, 24))]);
        assert!(rest.warnings[0].starts_with("1 OF 3 WEATHER MODELS"), "{:?}", rest.warnings);
        assert!(short.warnings[0].starts_with("1 OF 3 WEATHER MODELS GO OVER YOUR LIMITS — GFS: gusts 34 kn"), "{:?}", short.warnings);
    }

    #[test]
    fn the_water_notes_never_understate() {
        // Rounded up: 0.41 m short is half a metre, 0.4 is 0.4.
        assert_eq!(up_to_dm(0.41), 0.5);
        assert_eq!(up_to_dm(0.4), 0.4);
        // Each names what it is about, and only that.
        let at = (LatLon::new(55.0, 11.0), 0);
        let shift = |lower_m, higher_m| Shift { lower_m, lowest_at: at, higher_m, highest_at: at };
        let low = shallow_warning(&shift(0.41, 0.0));
        assert!(low.contains("may be 0.5 m lower than charted") && !low.contains("bridges 0"), "{low}");
        let high = shallow_warning(&shift(0.0, 0.72));
        assert!(high.contains("bridges 0.8 m lower") && !high.contains("than charted"), "{high}");
        let note = water_note(&shift(0.41, 0.72), true);
        assert!(note.contains("0.5 m less water") && note.contains("0.8 m less height") && note.contains("first week"), "{note}");
        assert!(!water_note(&shift(0.41, 0.0), false).contains("height"));
        // Round the headland it falls 40 cm lower: look again. Not for five.
        assert!(is_worse(Some(shift(0.8, 0.0)), Some(shift(0.4, 0.0))));
        assert!(is_worse(Some(shift(0.0, 0.3)), None));
        assert!(!is_worse(Some(shift(0.45, 0.0)), Some(shift(0.4, 0.2))) && !is_worse(None, Some(shift(0.4, 0.0))));
        // Half a day of sailing at 4 kn for 48 NM, and a day's wait more.
        let (a, b) = (LatLon::new(55.0, 11.0), LatLon::new(55.8, 11.0));
        let sailing = hours_for(a, b, 4.0, 0);
        assert!(sailing >= 12, "{sailing}");
        assert_eq!(hours_for(a, b, 4.0, 24), sailing + 24);
    }

    /// A passage over open water in the given hourly winds, `(kn, gust)`
    /// from north, no two models of which differ.
    fn passage(nm_east: f64, winds: Vec<(f32, f32)>) -> Passage {
        use crate::nav::ensemble::{answer, Ensemble};
        let nm = 1852.0 / 56f64.to_radians().cos();
        let winds: Vec<_> = winds.into_iter().map(|(kt, gust)| (kt, 0.0, Some(gust))).collect();
        let text = answer(4, winds.len(), &[("ecmwf_ifs025", winds)]);
        Passage {
            corridor: open_corridor(56.0, 11.0, [nm_east * nm, 0.0], 200.0),
            polar: Polar::parse(DEFAULT_POLAR).unwrap(),
            forecast: Ensemble::for_test(&text, &[55.0, 57.0], &[10.0, 13.0]).unwrap().plan,
            members: Vec::new(),
            waves: None,
            currents: None,
            warnings: vec!["said for every departure".into()],
        }
    }

    fn asking<'a>(p: &Passage, config: &'a RoutingConfig, safety: &'a SafetyConfig) -> PlanRequest<'a> {
        PlanRequest {
            chart_dir: std::path::Path::new(""),
            start: p.corridor.start,
            finish: p.corridor.finish,
            leave: None,
            hours: 48,
            cache_dir: std::path::Path::new(""),
            polar_text: "",
            polar_name: "default",
            config,
            safety,
            use_waves: false,
            use_currents: false,
            name: "test",
        }
    }

    fn epoch(h: i64) -> DateTime<Utc> {
        Utc.timestamp_millis_opt(h * H).single().unwrap()
    }

    /// Calm for six hours, then a fair 12 kn: 20 NM at 4 kn under engine is
    /// 5 h, on a beam reach about 3. So leaving at 06:00 is the one to wait
    /// for, the first of those equally quick. The forecast ends at 24:00,
    /// and a departure that would arrive after it is not offered.
    #[test]
    fn departures_are_compared_and_the_quickest_is_named() {
        let p = passage(20.0, (0..25).map(|h| if h < 6 { (0.0, 0.0) } else { (12.0, 15.0) }).collect());
        let config = RoutingConfig { motor_speed_kt: Some(4.0), ..Default::default() };
        let safety = SafetyConfig::default();
        let d = departures(&p, &asking(&p, &config, &safety), epoch(0));
        assert_eq!(d.iter().map(|d| d.at).collect::<Vec<_>>(), [0, 3, 6, 9, 12, 15, 18, 21].map(epoch));
        let hours = |i: usize| (d[i].plan.as_ref().unwrap().arrival - d[i].at).num_minutes() as f64 / 60.0;
        assert!((hours(0) - 5.0).abs() < 0.1, "{}", hours(0));
        assert!(hours(2) < 3.6, "{}", hours(2));
        let best = best_to_leave(&d).expect("worth waiting for");
        assert!(best == 2 || (hours(best) < hours(2) && best > 2), "{best}");
        let (wind, engine) = d[0].wind_and_engine();
        assert!(engine > 4.5 && wind < 1.0, "{wind} {engine}");
        assert_eq!(d[2].wind_and_engine().1, 0.0);
        assert!(d.iter().all(|d| count(&d.plan.as_ref().unwrap().warnings, "said for every departure") == 1));
        // Asked to leave at 09:00, she is offered that hour first and later
        // ones after it, none before; an hour gone by means now.
        let first = |leave: i64, now: i64| {
            departures(&p, &PlanRequest { leave: Some(epoch(leave)), ..asking(&p, &config, &safety) }, epoch(now))[0].at
        };
        assert_eq!(first(9, 0), epoch(9));
        assert_eq!(first(9, 12), epoch(12));
        // The same wind all day: nothing to wait for.
        let p = passage(20.0, vec![(12.0, 15.0); 25]);
        assert_eq!(best_to_leave(&departures(&p, &asking(&p, &config, &safety), epoch(0))), None);
    }

    /// Gusts over the limit until 08:00: now, 03:00 and 06:00 are refused,
    /// each with its reason, and 09:00 is not.
    #[test]
    fn a_departure_over_the_limits_says_so_and_a_later_one_is_offered() {
        let p = passage(20.0, (0..40).map(|h| (12.0, if h <= 8 { 33.5 } else { 15.0 })).collect());
        let config = RoutingConfig { max_gust_kt: 30.0, ..Default::default() };
        let safety = SafetyConfig::default();
        let d = departures(&p, &asking(&p, &config, &safety), epoch(0));
        assert_eq!(d.iter().map(|d| d.plan.is_ok()).collect::<Vec<_>>()[..4], [false, false, false, true]);
        for d in &d[..3] {
            assert!(d.plan.as_ref().err().unwrap().contains("gusts 34 kn"));
        }
        let at_three = PlanRequest { leave: Some(epoch(3)), ..asking(&p, &config, &safety) };
        let refused = departures(&p, &at_three, epoch(0)).remove(0).plan.err().unwrap();
        assert!(refused.starts_with("gusts 34 kn"), "{refused}");
        assert_eq!(best_to_leave(&d), None, "the first that can be sailed is not worth waiting past");
    }

    /// Under way, 20 NM to go. The straight way there is as good as any:
    /// kept. A dog-leg ten miles south costs hours: the straight one is
    /// offered. Gusts over the limit on every way there: no way.
    #[test]
    fn a_followed_route_is_kept_unless_there_is_much_to_gain() {
        let config = RoutingConfig { max_gust_kt: 30.0, ..Default::default() };
        let safety = SafetyConfig::default();
        let p = passage(20.0, vec![(12.0, 15.0); 25]);
        let ask = asking(&p, &config, &safety);
        let straight = vec![(ask.finish, false)];
        let Replanned::Keep(at, said) = compare(&p, &ask, &straight, epoch(0)).unwrap() else { panic!("not kept") };
        assert_eq!(said, ["said for every departure"]);
        assert!((2.0..4.0).contains(&((at - epoch(0)).num_minutes() as f64 / 60.0)));
        let round = vec![(LatLon::new(56.0 - 10.0 / 60.0, 11.3), false), (ask.finish, false)];
        let Replanned::Better(new, why) = compare(&p, &ask, &round, epoch(0)).unwrap() else { panic!("no better way") };
        assert!(why.contains("min sooner") && new.arrival <= at + chrono::Duration::minutes(2), "{why}");
        let p = passage(20.0, vec![(12.0, 33.5); 25]);
        let Replanned::NoWay(why) = compare(&p, &ask, &straight, epoch(0)).unwrap() else { panic!("a way through") };
        assert!(why.contains("gusts 34 kn"), "{why}");
    }

    /// The water has fallen since she left, and a bank now lies across the
    /// way: the route is not kept for being the quickest. One round the bank
    /// is offered; with none, she is told.
    #[test]
    fn a_followed_route_that_lost_its_water_is_not_kept() {
        let (config, safety) = (RoutingConfig::default(), SafetyConfig::default());
        let mut p = passage(20.0, vec![(12.0, 15.0); 25]);
        let (a, b) = (p.corridor.points[0], *p.corridor.points.last().unwrap());
        let mid = lerp(a, b, 0.5);
        p.corridor.grid.stamp_triangle(
            [[mid[0] - 900.0, mid[1] - 1200.0], [mid[0] + 900.0, mid[1] - 1200.0], [mid[0], mid[1] + 1200.0]],
            true,
        );
        p.corridor.grid.finalize();
        p.corridor.points = vec![a, [mid[0], mid[1] + 4000.0], b];
        let ask = asking(&p, &config, &safety);
        let straight = vec![(ask.finish, false)];
        let (new, why) = match compare(&p, &ask, &straight, epoch(0)).unwrap() {
            Replanned::Better(new, why) => (new, why),
            Replanned::NoWay(why) => panic!("no way: {why}"),
            Replanned::Keep(..) => panic!("kept"),
        };
        assert!(why.starts_with("THIS ROUTE IS NOT CLEAR NOW, near 56°"), "{why}");
        let sailed: Vec<_> = new.waypoints.iter().map(|w| merc(w.position)).collect();
        assert!(p.corridor.not_clear_at(&sailed).is_none());
        // And no wind but a gale: no way at all, and both are said.
        let mut gale = passage(20.0, vec![(12.0, 60.0); 25]);
        std::mem::swap(&mut gale.corridor, &mut p.corridor);
        let config = RoutingConfig { max_gust_kt: 30.0, ..Default::default() };
        let ask = asking(&gale, &config, &safety);
        let Replanned::NoWay(why) = compare(&gale, &ask, &straight, epoch(0)).unwrap() else { panic!("a way") };
        assert!(why.contains("NOT CLEAR") && why.contains("gusts 6"), "{why}");
    }

    /// The first mark leads round a bank, or a bank lies before the first
    /// mark: what counts is the way she is steered.
    #[test]
    fn a_route_is_checked_from_its_first_mark_when_she_is_not_there_yet() {
        use crate::nav::model::{Waypoint, WaypointSet};
        for before_the_first in [false, true] {
            let (config, safety) = (RoutingConfig::default(), SafetyConfig::default());
            let mut p = passage(20.0, vec![(12.0, 15.0); 25]);
            let (a, b) = (p.corridor.points[0], *p.corridor.points.last().unwrap());
            let mid = lerp(a, b, 0.5);
            let first = [mid[0], mid[1] + 6000.0];
            let c = if before_the_first { lerp(a, first, 0.6) } else { mid };
            p.corridor.grid.stamp_triangle([[c[0] - 900.0, c[1] - 1200.0], [c[0] + 900.0, c[1] - 1200.0], [c[0], c[1] + 1200.0]], true);
            p.corridor.grid.finalize();
            let ask = asking(&p, &config, &safety);
            let mut set = WaypointSet::default();
            let mut route = Route::new("r");
            for q in [to_latlon(first), ask.finish] {
                route.waypoints.push(set.insert(Waypoint::new("m", q.lat, q.lon)));
            }
            route.recompute_legs(&set);
            let said = not_clear(&p.corridor, &ask, &remaining(&route, &set, None));
            assert_eq!(said.is_some(), before_the_first, "{said:?}");
        }
        assert!(matches!(no_way_left("no safe water".into(), false), Ok(Replanned::NoWay(s)) if s.contains("no safe water")));
        assert!(no_way_left("cancelled".into(), true).is_err());
    }

    /// Three hours after it was made or last looked at, and only a route
    /// that came from a forecast.
    #[test]
    fn a_followed_route_is_looked_at_every_three_hours() {
        let p = passage(20.0, vec![(12.0, 15.0); 25]);
        let (config, safety) = (RoutingConfig::default(), SafetyConfig::default());
        let mut route = p.plan(&asking(&p, &config, &safety), epoch(0)).unwrap().route;
        route.generated.as_mut().unwrap().generated_at = epoch(0);
        assert!(!replan_due(&route, None, epoch(2)));
        assert!(replan_due(&route, None, epoch(3)));
        assert!(!replan_due(&route, Some(epoch(2)), epoch(4)));
        assert!(replan_due(&route, Some(epoch(2)), epoch(5)));
        // Planned at midnight to leave at 08:00: not before that.
        let mut later = p.plan(&asking(&p, &config, &safety), epoch(8)).unwrap().route;
        later.generated.as_mut().unwrap().generated_at = epoch(0);
        assert!(!replan_due(&later, None, epoch(7)));
        assert!(replan_due(&later, None, epoch(9)));
        route.generated = None;
        assert!(!replan_due(&route, None, epoch(99)));
    }

    /// Twenty miles east on a beam reach, with a canal from mile 8 to mile
    /// 14: six miles at 5 kn, so 1 h 12 min, under engine; sails before it
    /// and after it.
    #[test]
    fn a_canal_is_motored_and_the_water_either_side_sailed() {
        let nm = 1852.0 / 56f64.to_radians().cos();
        let mut c = open_corridor(56.0, 11.0, [20.0 * nm, 0.0], 200.0);
        let config = RoutingConfig { motor_speed_kt: Some(5.0), ..Default::default() };
        let safety = SafetyConfig::default();
        let wind = steady_forecast(0.0, 12.0, 48 * H);
        let motored = |p: &WxPlanned| {
            let mut t = p.route.legs[0].plan.as_ref().unwrap().eta;
            let mut runs: Vec<(bool, f64)> = Vec::new();
            for (i, l) in p.route.legs.iter().enumerate() {
                let plan = l.plan.as_ref().unwrap();
                let on = plan.point_of_sail == PointOfSail::Motor;
                let h = if i == 0 { 0.0 } else { (plan.eta - t).num_seconds() as f64 / 3600.0 };
                t = plan.eta;
                match runs.last_mut() {
                    Some(r) if r.0 == on => r.1 += h,
                    _ => runs.push((on, h)),
                }
            }
            runs
        };
        let open = plan_with(&c, &config, &safety, &wind);
        assert!(motored(&open).iter().all(|r| !r.0));

        let [x, y] = c.points[0];
        let q = [[8.0, -1.0], [14.0, -1.0], [14.0, 1.0], [8.0, 1.0]].map(|p: [f64; 2]| [x + p[0] * nm, y + p[1] * nm]);
        c.canals = vec![[q[0], q[1], q[2]], [q[0], q[2], q[3]]];
        let through = plan_with(&c, &config, &safety, &wind);
        let runs = motored(&through);
        assert_eq!(runs.iter().map(|r| r.0).collect::<Vec<_>>(), [false, true, false], "{runs:?}");
        assert!((runs[1].1 - 1.2).abs() < 0.03, "{runs:?}");
        assert_eq!(count(&through.warnings, CANAL_NOTE), 1, "{:?}", through.warnings);
    }

    /// The forecast warning is for a passage that sails past the last
    /// field. Arriving at the moment of the last field sails nothing on a
    /// frozen forecast; arriving after it does.
    #[test]
    fn a_passage_outruns_the_forecast_only_when_it_arrives_after_the_last_field() {
        let k = 1.0 / 56f64.to_radians().cos();
        // 3 NM: confined end to end, so timed along the corridor.
        let c = open_corridor(56.0, 11.0, [3.0 * 1852.0 * k, 0.0], 200.0);
        let config = RoutingConfig::default();
        let safety = SafetyConfig::default();
        let long = plan_with(&c, &config, &safety, &steady_forecast(0.0, 12.0, 48 * H));
        assert_eq!(count(&long.warnings, OUTRUNS), 0);
        let arrival = long.arrival.timestamp_millis();
        assert!(arrival > 10 * 60_000, "{arrival}");

        let exact = plan_with(&c, &config, &safety, &steady_forecast(0.0, 12.0, arrival));
        assert_eq!(exact.arrival.timestamp_millis(), arrival, "the same wind, the same passage");
        assert_eq!(count(&exact.warnings, OUTRUNS), 0, "{:?}", exact.warnings);

        let short = plan_with(&c, &config, &safety, &steady_forecast(0.0, 12.0, 10 * 60_000));
        assert_eq!(count(&short.warnings, OUTRUNS), 1, "{:?}", short.warnings);
    }

    // ---- stretches(): the corridor cut where the water changes ----

    /// An L-shaped corridor on whole-metre plane coordinates: 12 010 m north,
    /// then 12 010 m east, a small hazard 300–500 m off each end.
    fn l_corridor() -> autoroute::Corridor {
        let (x, y) = (1_200_000.0, 7_500_000.0);
        let leg = 12_010.0;
        let mut grid = Grid::new([x - 5_000.0, y - 5_000.0], [x + 20_000.0, y + 20_000.0], 50.0);
        grid.stamp_triangle([[x - 500.0, y - 200.0], [x - 300.0, y - 200.0], [x - 400.0, y + 200.0]], true);
        let b = [x + leg, y + leg];
        grid.stamp_triangle([[b[0] + 300.0, b[1] - 200.0], [b[0] + 500.0, b[1] - 200.0], [b[0] + 400.0, b[1] + 200.0]], true);
        grid.finalize();
        corridor_on(grid, 1.8, vec![[x, y], [x, y + leg], b])
    }

    /// Is `p` one of the walk's samples along `a`→`b` — a whole number of
    /// steps of length/⌈length/res⌉ from `a`, short of `b`?
    fn on_walk(p: [f64; 2], a: [f64; 2], b: [f64; 2], res: f64) -> bool {
        let len = (b[0] - a[0]).hypot(b[1] - a[1]);
        let step = len / (len / res).ceil();
        let along = (p[0] - a[0]).hypot(p[1] - a[1]);
        let off_line = ((b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])).abs() / len;
        let i = along / step;
        off_line < 1e-6 && along > 0.0 && along < len && (i - i.round()).abs() < 1e-6
    }

    /// The open water begins on the north leg and ends on the east leg; the
    /// open stretch between carries the corridor's own corner, each
    /// boundary is a sample of the cell-by-cell walk, and the pieces join.
    /// The open run is ~22 km of corridor — over the 15 km minimum only when
    /// both legs count toward it.
    #[test]
    fn an_open_stretch_round_a_corner_keeps_the_corner() {
        let c = l_corridor();
        let [a, v, b] = [c.points[0], c.points[1], c.points[2]];
        let parts = stretches(&c, 1_000.0, 15_000.0);
        let open: Vec<bool> = parts.iter().map(|p| p.open).collect();
        assert_eq!(open, [false, true, false]);
        let (b1, b2) = (parts[1].pts[0], *parts[1].pts.last().unwrap());
        assert_eq!(parts[0].pts, vec![a, b1]);
        assert_eq!(parts[1].pts, vec![b1, v, b2], "the corner belongs to the open stretch");
        assert_eq!(parts[2].pts, vec![b2, b]);
        assert!(on_walk(b1, a, v, 50.0), "{b1:?} is not a sample of the north leg");
        assert!(on_walk(b2, v, b, 50.0), "{b2:?} is not a sample of the east leg");
        // Half a mile — here 1000 m — from the hazards, give or take a cell.
        assert!((b1[1] - a[1] - 1_120.0).abs() < 150.0, "{}", b1[1] - a[1]);
        assert!((b[0] - b2[0] - 700.0).abs() < 150.0, "{}", b[0] - b2[0]);
    }

    /// An open run shorter than the minimum is confined, and confined runs
    /// either side of it merge with it: one stretch, end to end. The run is
    /// ~18 km of a 20 km corridor whose open water begins ~1 km in; the
    /// minimum is 19 km.
    #[test]
    fn a_short_open_run_merges_into_the_confined_water_around_it() {
        let (x, y) = (1_200_000.0, 7_500_000.0);
        let len = 20_000.0;
        let mut grid = Grid::new([x - 5_000.0, y - 5_000.0], [x + len + 5_000.0, y + 5_000.0], 50.0);
        grid.stamp_triangle([[x - 500.0, y - 200.0], [x - 300.0, y - 200.0], [x - 400.0, y + 200.0]], true);
        grid.stamp_triangle([[x + len + 300.0, y - 200.0], [x + len + 500.0, y - 200.0], [x + len + 400.0, y + 200.0]], true);
        grid.finalize();
        let c = corridor_on(grid, 1.8, vec![[x, y], [x + len, y]]);
        // Long enough, it is open water.
        let open: Vec<bool> = stretches(&c, 1_000.0, 17_000.0).iter().map(|p| p.open).collect();
        assert_eq!(open, [false, true, false]);
        let parts = stretches(&c, 1_000.0, 19_000.0);
        assert_eq!(parts.len(), 1);
        assert!(!parts[0].open);
        assert_eq!(parts[0].pts, c.points);
    }

    /// "Shorter than the minimum" is confined; an open run exactly as long
    /// as the minimum is not shorter, and stays open. 6400 m sampled every
    /// 50 m: every arc length is a whole multiple of 50, exactly.
    #[test]
    fn an_open_run_exactly_the_minimum_long_stays_open() {
        let (x, y) = (1_200_000.0, 7_500_000.0);
        let len = 6_400.0;
        let mut grid = Grid::new([x - 5_000.0, y - 5_000.0], [x + len + 5_000.0, y + 5_000.0], 50.0);
        grid.stamp_triangle([[x - 500.0, y - 200.0], [x - 300.0, y - 200.0], [x - 400.0, y + 200.0]], true);
        grid.stamp_triangle([[x + len + 300.0, y - 200.0], [x + len + 500.0, y - 200.0], [x + len + 400.0, y + 200.0]], true);
        grid.finalize();
        let c = corridor_on(grid, 1.8, vec![[x, y], [x + len, y]]);
        let parts = stretches(&c, 1_000.0, 0.0);
        assert_eq!(parts.iter().map(|p| p.open).collect::<Vec<_>>(), [false, true, false]);
        // The open stretch reaches one sample past its run, to the first
        // sample of the confined water after it.
        let run = parts[1].pts[1][0] - parts[1].pts[0][0] - 50.0;
        assert!(run > 3_000.0 && run.fract() == 0.0, "{run}");
        let kept = stretches(&c, 1_000.0, run);
        assert_eq!(kept.iter().map(|p| p.open).collect::<Vec<_>>(), [false, true, false]);
        assert_eq!(stretches(&c, 1_000.0, run + 0.5).len(), 1);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(24))]

        /// Whatever the chart, the stretches tile the corridor: they start
        /// where it starts and end where it ends, each begins where the last
        /// ended, open and confined alternate from a confined start, every
        /// point lies on the corridor, and no open stretch is under the
        /// minimum.
        #[test]
        fn stretches_tile_the_corridor(
            leg1 in 3_000.0..9_000.0f64,
            leg2 in 3_000.0..9_000.0f64,
            turn in -1.2..1.2f64,
            hazards in proptest::collection::vec((0.05..0.95f64, 150.0..2_500.0f64, any::<bool>()), 0..4),
            open_m in 200.0..1_500.0f64,
            min_open_m in 0.0..6_000.0f64,
        ) {
            let (x, y) = (1_200_000.0, 7_500_000.0);
            let v = [x + leg1, y];
            let b = [v[0] + leg2 * turn.cos(), v[1] + leg2 * turn.sin()];
            let pts = vec![[x, y], v, b];
            let mut grid = Grid::new([x - 4_000.0, y - 13_000.0], [x + 22_000.0, y + 13_000.0], 50.0);
            // Small hazards beside the track, a fraction of the way along it.
            for &(t, off, left) in &hazards {
                let (p, dir) = if t * (leg1 + leg2) < leg1 {
                    ([x + t * (leg1 + leg2), y], [1.0, 0.0])
                } else {
                    let s = t * (leg1 + leg2) - leg1;
                    ([v[0] + s * turn.cos(), v[1] + s * turn.sin()], [turn.cos(), turn.sin()])
                };
                let side = if left { 1.0 } else { -1.0 };
                let n = [-dir[1] * side, dir[0] * side];
                let c0 = [p[0] + n[0] * off, p[1] + n[1] * off];
                grid.stamp_triangle([c0, [c0[0] + n[0] * 100.0 + dir[0] * 60.0, c0[1] + n[1] * 100.0 + dir[1] * 60.0], [c0[0] + n[0] * 100.0 - dir[0] * 60.0, c0[1] + n[1] * 100.0 - dir[1] * 60.0]], true);
            }
            grid.finalize();
            let c = corridor_on(grid, 1.8, pts.clone());
            let parts = stretches(&c, open_m, min_open_m);
            prop_assert!(!parts.is_empty());
            prop_assert_eq!(parts[0].pts[0], pts[0]);
            prop_assert_eq!(*parts.last().unwrap().pts.last().unwrap(), b);
            prop_assert!(!parts[0].open, "the ends are confined");
            for w in parts.windows(2) {
                prop_assert_eq!(*w[0].pts.last().unwrap(), w[1].pts[0]);
                prop_assert!(w[0].open != w[1].open, "two {} stretches side by side", w[0].open);
            }
            let on_corridor = |p: [f64; 2]| {
                pts.windows(2).any(|s| {
                    let (a, b) = (s[0], s[1]);
                    let len = (b[0] - a[0]).hypot(b[1] - a[1]);
                    let t = ((p[0] - a[0]) * (b[0] - a[0]) + (p[1] - a[1]) * (b[1] - a[1])) / (len * len);
                    let q = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
                    (-1e-9..=1.0 + 1e-9).contains(&t) && (p[0] - q[0]).hypot(p[1] - q[1]) < 1e-6
                })
            };
            for s in &parts {
                prop_assert!(s.pts.len() >= 2);
                for &p in &s.pts {
                    prop_assert!(on_corridor(p), "{:?} is off the corridor", p);
                }
                if s.open {
                    prop_assert!(polyline_len(&s.pts) >= min_open_m - 1e-6);
                }
            }
        }
    }

    // ---- time_polyline(): confined water, timed through the polar ----

    /// A point `nm` miles of ground from 56°N 11°E along `bearing_deg`, in
    /// the plane, by the scale half way.
    fn sail_from(a: [f64; 2], bearing_deg: f64, nm: f64) -> [f64; 2] {
        let r = bearing_deg.to_radians();
        let lat = Projection::to_wgs84(a[0], a[1]).0 + nm * r.cos() / 120.0;
        let d = nm * crate::geo::METRES_PER_NM / lat.to_radians().cos();
        [a[0] + d * r.sin(), a[1] + d * r.cos()]
    }

    fn here() -> [f64; 2] {
        let (x, y) = Projection::to_mercator(56.0, 11.0);
        [x, y]
    }

    fn timing_input<'a>(
        polar: &'a Polar,
        wind: &'a dyn isochrone::WindField,
        waves: Option<&'a dyn isochrone::WaveField>,
        config: &'a RoutingConfig,
    ) -> IsochroneInput<'a> {
        let at = LatLon::new(56.0, 11.0);
        IsochroneInput {
            polar,
            wind,
            grid: None,
            start: at,
            finish: at,
            depart_ms: 0,
            config,
            dt_s: 3600,
            offing_min_m: 0.0,
            current: None,
            waves,
            gates: &[],
        }
    }

    /// Hours to sail `pts` from time 0, and what the timing said.
    fn hours_and_notes(input: &IsochroneInput<'_>, pts: &[[f64; 2]]) -> (f64, Vec<String>, Vec<isochrone::PlannedPoint>) {
        let mut notes = Vec::new();
        let out = time_polyline(input, pts, 0, Water::Open, &mut notes).unwrap();
        assert_eq!(out.len(), pts.len() - 1, "one point per vertex after the first");
        (out.last().unwrap().time_ms as f64 / 3.6e6, notes, out)
    }

    /// What breaks a limit on the way along `pts`, if anything does.
    fn broken_on(input: &IsochroneInput<'_>, pts: &[[f64; 2]], narrow: bool) -> Option<isochrone::LimitBroken> {
        match time_polyline(input, pts, 0, if narrow { Water::Narrow } else { Water::Open }, &mut Vec::new()) {
            Ok(_) => None,
            Err(WxError::OverLimit { broken, .. }) => Some(broken),
            Err(e) => panic!("{e}"),
        }
    }

    /// Weather over a limit is refused in narrow and in open water alike, and
    /// "over" means over: wind, gust or sea at exactly the limit passes.
    #[test]
    fn weather_over_a_limit_is_refused_and_named() {
        use isochrone::LimitBroken::{Gust, Waves, Wind};
        struct Gusty(f64, f64);
        impl isochrone::WindField for Gusty {
            fn wind(&self, _: [f64; 2], _: i64) -> (crate::nav::angles::Bam, f64) {
                (0, self.0)
            }
            fn gust(&self, _: [f64; 2], _: i64) -> Option<f64> {
                Some(self.1)
            }
        }
        let polar = Polar::parse(DEFAULT_POLAR).unwrap();
        let config = RoutingConfig { max_tws_kt: 25.0, max_gust_kt: 35.0, max_wave_m: 2.5, ..Default::default() };
        let pts = [here(), sail_from(here(), 90.0, 3.0)];
        for narrow in [true, false] {
            let go = |kt: f64, gust: f64, hs: f64| {
                let (wind, sea) = (Gusty(kt, gust), ConstantWaves { hs_m: hs });
                broken_on(&timing_input(&polar, &wind, Some(&sea), &config), &pts, narrow)
            };
            assert_eq!(go(25.0, 35.0, 2.5), None);
            assert_eq!(go(26.0, 26.0, 1.0), Some(Wind { kt: 26.0, max: 25.0 }));
            assert_eq!(go(20.0, 36.0, 1.0), Some(Gust { kt: 36.0, max: 35.0 }));
            assert_eq!(go(12.0, 15.0, 2.6), Some(Waves { m: 2.6, max: 2.5 }));
        }
    }

    /// 25 kn of wind over 2 kn of current running up into it is 50, and the
    /// normal limit 40: refused under engine and under sail alike, with the
    /// current named. The same wind with the current is sailed.
    #[test]
    fn wind_against_current_is_refused_in_every_water() {
        let polar = Polar::parse(DEFAULT_POLAR).unwrap();
        let config = RoutingConfig::default();
        let wind = ConstantWind { from_deg: 0.0, tws_kt: 25.0 };
        let pts = [here(), sail_from(here(), 90.0, 3.0)];
        for narrow in [true, false] {
            let go = |set_deg| {
                let current = isochrone::ConstantCurrent { set_deg, drift_kt: 2.0 };
                let input = IsochroneInput { current: Some(&current), ..timing_input(&polar, &wind, None, &config) };
                broken_on(&input, &pts, narrow)
            };
            assert!(matches!(go(0.0), Some(isochrone::LimitBroken::Opposed { .. })), "{:?}", go(0.0));
            assert_eq!(go(180.0), None);
        }
    }

    /// A gale waiting only at the far end is met there, not on the way.
    #[test]
    fn a_gale_at_the_destination_is_refused() {
        struct East(f64);
        impl isochrone::WindField for East {
            fn wind(&self, p: [f64; 2], _: i64) -> (crate::nav::angles::Bam, f64) {
                (0, if p[0] > self.0 { 45.0 } else { 12.0 })
            }
        }
        let polar = Polar::parse(DEFAULT_POLAR).unwrap();
        let config = RoutingConfig::default();
        let b = sail_from(here(), 90.0, 3.0);
        let wind = East(b[0] - 10.0);
        assert!(broken_on(&timing_input(&polar, &wind, None, &config), &[here(), b], true).is_some());
    }

    /// South of the line and west of Greenwich is the same sea: a passage
    /// mirrored in the equator, with the wind mirrored too, takes as long.
    #[test]
    fn a_passage_is_the_same_length_in_either_hemisphere() {
        let hours = |lat: f64, lon: f64, north: f64, wind_from: f64| {
            let c = open_corridor(lat, lon, [40_000.0, north], 100.0);
            let ms = 12.0 * 1852.0 / 3600.0;
            let to = (wind_from + 180.0).to_radians();
            let (u, v) = ((ms * to.sin()) as f32, (ms * to.cos()) as f32);
            let forecast = GribForecast::synthetic(
                vec![0, 48 * H],
                vec![lat + 5.0, lat - 5.0],
                vec![lon - 5.0, lon + 5.0],
                vec![vec![u; 4], vec![u; 4]],
                vec![vec![v; 4], vec![v; 4]],
            );
            let p = plan_with(&c, &RoutingConfig::default(), &SafetyConfig::default(), &forecast);
            *etas_ms(&p).last().unwrap() as f64 / H as f64
        };
        for from in [60.0, 150.0] {
            let north = hours(33.0, 11.0, 30_000.0, from);
            let south = hours(-33.0, -71.0, -30_000.0, 180.0 - from);
            assert!((north - south).abs() < 0.02 * north, "{north} h north, {south} h south");
        }
    }

    /// The bug this guards against: open water closed to the isochrones by a
    /// gale fell back to the charted route, straight through it. The whole
    /// plan is refused, and says why, where and what to do.
    #[test]
    fn no_plan_goes_through_a_gale() {
        let c = open_corridor(56.0, 11.0, [100_000.0, 0.0], 100.0);
        let polar = Polar::parse(DEFAULT_POLAR).unwrap();
        let (config, safety) = (RoutingConfig::default(), SafetyConfig::default());
        let go = |kt: f64| {
            let forecast = steady_forecast(0.0, kt, 48 * H);
            plan(
                &WxJob {
                    corridor: &c,
                    depart: Utc.timestamp_millis_opt(0).single().unwrap(),
                    polar: &polar,
                    polar_name: "default",
                    forecast: &forecast,
                    waves: None,
                    currents: None,
                    config: &config,
                    safety: &safety,
                },
                "test",
            )
            .map(|p| p.route.legs.len())
            .map_err(|e| e.to_string())
        };
        assert!(go(20.0).is_ok());
        let said = go(45.0).unwrap_err();
        assert!(said.contains("your limit is 25") && said.contains("Leave later"), "{said}");
    }

    /// Dead to windward for 3 NM. In open water that is a beat; in narrow
    /// water it is motored at the boat's own speed, or 4 kn if none is given,
    /// and said once. A beam reach through the same water is still sailed.
    #[test]
    fn narrow_water_is_motored_where_she_would_have_to_tack() {
        let polar = Polar::parse(DEFAULT_POLAR).unwrap();
        let (a, wind) = (here(), ConstantWind { from_deg: 90.0, tws_kt: 12.0 });
        let time = |bearing: f64, motor: Option<f64>, narrow: bool| {
            let config = RoutingConfig { motor_speed_kt: motor, ..Default::default() };
            let mid = sail_from(a, bearing, 3.0);
            let pts = [a, mid, sail_from(mid, bearing, 3.0)];
            let mut notes = Vec::new();
            let out = time_polyline(&timing_input(&polar, &wind, None, &config), &pts, 0, if narrow { Water::Narrow } else { Water::Open }, &mut notes).unwrap();
            let all = out.iter().all(|p| p.motoring);
            (out[1].time_ms as f64 / 3.6e6, all, count(&notes, NARROW_NOTE))
        };
        for (motor, kt) in [(None, 4.0), (Some(6.0), 6.0)] {
            let (h, motored, notes) = time(90.0, motor, true);
            assert!((h - 6.0 / kt).abs() < 0.01 * h, "{h} h at {kt} kn");
            assert_eq!((motored, notes), (true, 1));
        }
        let (h, motored, notes) = time(90.0, None, false);
        assert!(h > 1.5 && !motored && notes == 0, "a beat: {h} h");
        let (_, motored, notes) = time(0.0, None, true);
        assert_eq!((motored, notes), (false, 0), "a reach is sailed");
    }

    /// §5's heuristic: a sea of Hs costs speed by 1/(1 + c·Hs²) — at the
    /// default c = 0.03 a 2 m sea makes the same leg take 1.12 times as long.
    #[test]
    fn a_two_metre_sea_slows_the_boat_by_the_configured_penalty() {
        let polar = Polar::parse(DEFAULT_POLAR).unwrap();
        let config = RoutingConfig::default();
        assert_eq!(config.wave_penalty_coef, 0.03);
        let wind = ConstantWind { from_deg: 0.0, tws_kt: 12.0 };
        let a = here();
        let pts = [a, sail_from(a, 90.0, 1.5)];
        let (flat, _, _) = hours_and_notes(&timing_input(&polar, &wind, None, &config), &pts);
        let sea = ConstantWaves { hs_m: 2.0 };
        let (rough, notes, _) = hours_and_notes(&timing_input(&polar, &wind, Some(&sea), &config), &pts);
        assert!(notes.is_empty(), "{notes:?}");
        assert!((rough / flat - 1.12).abs() < 1e-5, "{}", rough / flat);
        assert!((flat - 1.5 / polar.speed_kt(90.0, 12.0).unwrap()).abs() < 1e-5);
    }

    /// A flat sea costs nothing however heavy the coefficient, and a zero
    /// coefficient turns the penalty off however big the sea — even at the
    /// extremes, where the formula itself would be 0·∞.
    #[test]
    fn a_flat_sea_or_a_zero_coefficient_costs_nothing() {
        let polar = Polar::parse(DEFAULT_POLAR).unwrap();
        let wind = ConstantWind { from_deg: 0.0, tws_kt: 12.0 };
        let a = here();
        let pts = [a, sail_from(a, 90.0, 1.5)];
        let plain = RoutingConfig::default();
        let (flat, _, _) = hours_and_notes(&timing_input(&polar, &wind, None, &plain), &pts);
        for (hs, coef) in [(0.0, f64::INFINITY), (f64::INFINITY, 0.0), (3.0, 0.0), (0.0, 0.03)] {
            let config = RoutingConfig { wave_penalty_coef: coef, max_wave_m: f64::INFINITY, ..RoutingConfig::default() };
            let sea = ConstantWaves { hs_m: hs };
            let (h, notes, _) = hours_and_notes(&timing_input(&polar, &wind, Some(&sea), &config), &pts);
            assert_eq!(count(&notes, NO_WIND), 0, "Hs {hs}, c {coef}: {notes:?}");
            assert!((h - flat).abs() < 1e-6, "Hs {hs}, c {coef}: {h} h, flat {flat} h");
        }
    }

    /// Hours for the open-water engine to sail `a`→`b` alone, and for the
    /// corridor timing to: both routers model the same boat in the same sea,
    /// so on a leg short enough for the engine to close on from its start
    /// they must agree.
    fn engine_and_corridor_hours(hs: f64, coef: f64) -> (f64, f64) {
        let polar = Polar::parse(DEFAULT_POLAR).unwrap();
        let wind = ConstantWind { from_deg: 0.0, tws_kt: 12.0 };
        let sea = ConstantWaves { hs_m: hs };
        // No walls, so the engine sails whatever the sea.
        let config = RoutingConfig { wave_penalty_coef: coef, max_wave_m: 100.0, ..RoutingConfig::default() };
        let a = here();
        let b = sail_from(a, 90.0, 1.5);
        let input = IsochroneInput {
            start: to_latlon(a),
            finish: to_latlon(b),
            ..timing_input(&polar, &wind, Some(&sea), &config)
        };
        let engine = isochrone::solve(&input).expect("a beam reach").arrival_ms as f64 / 3.6e6;
        let (corridor, _, _) = hours_and_notes(&input, &[a, b]);
        (engine, corridor)
    }

    /// The penalty's edge cases, as the engine has them: no penalty unless
    /// both the sea and the coefficient are positive.
    #[test]
    fn the_corridor_and_the_engine_agree_on_odd_seas() {
        for (hs, coef) in [(-2.0, 0.03), (2.0, -0.02), (2.0, 0.03), (-1.0, -0.01)] {
            let (engine, corridor) = engine_and_corridor_hours(hs, coef);
            assert!((engine - corridor).abs() < 2e-6, "Hs {hs}, c {coef}: engine {engine} h, corridor {corridor} h");
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(12))]

        /// Whatever the sea and coefficient, a leg the engine closes on from
        /// its start takes the corridor timing just as long.
        #[test]
        fn the_corridor_and_the_engine_agree_on_any_sea(hs in -3.0..5.0f64, coef in -0.02..0.1f64) {
            let (engine, corridor) = engine_and_corridor_hours(hs, coef);
            prop_assert!((engine - corridor).abs() < 2e-6, "engine {} h, corridor {} h", engine, corridor);
        }
    }

    /// A tack costs its penalty, exactly, on top of the sailing: a reach on
    /// one side of the wind then the other (060° then 300° in a northerly).
    /// Leaving on either tack is free.
    #[test]
    fn a_tack_between_corridor_legs_costs_the_tack_penalty() {
        let polar = Polar::parse(DEFAULT_POLAR).unwrap();
        let wind = ConstantWind { from_deg: 0.0, tws_kt: 12.0 };
        let a = here();
        let v = sail_from(a, 60.0, 3.0);
        let pts = [a, v, sail_from(v, 300.0, 3.0)];
        let free = RoutingConfig { tack_penalty_day_s: 0, gybe_penalty_day_s: 0, ..RoutingConfig::default() };
        let tack = RoutingConfig { tack_penalty_day_s: 300, ..free.clone() };
        let gybe = RoutingConfig { gybe_penalty_day_s: 300, ..free.clone() };
        let end = |config: &RoutingConfig| {
            let mut notes = Vec::new();
            time_polyline(&timing_input(&polar, &wind, None, config), &pts, 0, Water::Open, &mut notes).unwrap()
                .last()
                .unwrap()
                .time_ms
        };
        assert_eq!(end(&tack) - end(&free), 300_000);
        assert_eq!(end(&gybe), end(&free), "a tack is not a gybe");
    }

    /// And a gybe its own: a broad reach either side of a northerly (120°
    /// then 240°).
    #[test]
    fn a_gybe_between_corridor_legs_costs_the_gybe_penalty() {
        let polar = Polar::parse(DEFAULT_POLAR).unwrap();
        let wind = ConstantWind { from_deg: 0.0, tws_kt: 12.0 };
        let a = here();
        let v = sail_from(a, 120.0, 3.0);
        let pts = [a, v, sail_from(v, 240.0, 3.0)];
        let free = RoutingConfig { tack_penalty_day_s: 0, gybe_penalty_day_s: 0, ..RoutingConfig::default() };
        let gybe = RoutingConfig { gybe_penalty_day_s: 200, ..free.clone() };
        let tack = RoutingConfig { tack_penalty_day_s: 200, ..free.clone() };
        let end = |config: &RoutingConfig| {
            let mut notes = Vec::new();
            time_polyline(&timing_input(&polar, &wind, None, config), &pts, 0, Water::Open, &mut notes).unwrap()
                .last()
                .unwrap()
                .time_ms
        };
        assert_eq!(end(&gybe) - end(&free), 200_000);
        assert_eq!(end(&tack), end(&free), "a gybe is not a tack");
    }

    /// Wind from a fixed direction, freshening linearly along a line: `tws.0`
    /// at `origin`, `tws.1` at `length` plane metres along `along`.
    struct RampWind {
        from_deg: f64,
        origin: [f64; 2],
        along: [f64; 2],
        length: f64,
        tws: (f64, f64),
    }

    impl isochrone::WindField for RampWind {
        fn wind(&self, p: [f64; 2], _time_ms: i64) -> (crate::nav::angles::Bam, f64) {
            let s = ((p[0] - self.origin[0]) * self.along[0] + (p[1] - self.origin[1]) * self.along[1])
                / self.length;
            let tws = self.tws.0 + (self.tws.1 - self.tws.0) * s.clamp(0.0, 1.0);
            (crate::nav::angles::deg_to_bam(self.from_deg), tws)
        }
    }

    /// Legs are taken two miles at a time, each piece in the wind where it
    /// begins: a 3.9 NM leg is two pieces of 1.95 NM, sailed in the wind at
    /// its start (6 kn) and at its middle (8 kn) of a breeze freshening
    /// from 6 to 10 kn along it — on the beam, so at the polar's 5.3 and
    /// 6.2 kn. Eastward and northward, so both of the leg's components count.
    #[test]
    fn a_leg_is_sailed_two_miles_at_a_time_in_the_wind_met_on_each() {
        let polar = Polar::parse(DEFAULT_POLAR).unwrap();
        let config = RoutingConfig::default();
        let (v6, v8) = (polar.speed_kt(90.0, 6.0).unwrap(), polar.speed_kt(90.0, 8.0).unwrap());
        assert!((v6 - 5.3).abs() < 1e-5 && (v8 - 6.2).abs() < 1e-5, "{v6} {v8}");
        let expected = 1.95 / v6 + 1.95 / v8;
        for (bearing, from_deg) in [(90.0, 0.0), (0.0, 90.0)] {
            let a = here();
            let b = sail_from(a, bearing, 3.9);
            let length = (b[0] - a[0]).hypot(b[1] - a[1]);
            let along = [(b[0] - a[0]) / length, (b[1] - a[1]) / length];
            let wind = RampWind { from_deg, origin: a, along, length, tws: (6.0, 10.0) };
            let (h, notes, _) = hours_and_notes(&timing_input(&polar, &wind, None, &config), &[a, b]);
            assert!(notes.is_empty(), "{notes:?}");
            assert!(
                (h - expected).abs() < 0.5 / 3600.0,
                "bearing {bearing}: {h} h, expected {expected} h"
            );
        }
    }

    /// Where the polar has nothing — a flat calm — the leg is timed under
    /// engine at 4 kn when none is configured, its point says so, and the
    /// route says so once.
    #[test]
    fn a_calm_is_motored_at_four_knots_and_said_once() {
        let polar = Polar::parse(DEFAULT_POLAR).unwrap();
        let config = RoutingConfig::default();
        assert_eq!(config.motor_speed_kt, None);
        let calm = ConstantWind { from_deg: 0.0, tws_kt: 0.0 };
        let a = here();
        // Two legs that are neither east nor north: 3000 × 4000 and back.
        let v = [a[0] + 3_000.0, a[1] + 4_000.0];
        let b = [v[0] + 4_000.0, v[1] - 3_000.0];
        let (h, notes, out) = hours_and_notes(&timing_input(&polar, &calm, None, &config), &[a, v, b]);
        assert_eq!(count(&notes, NO_WIND), 1, "{notes:?}");
        assert!(notes[0].contains("at 4 kn under engine"), "{}", notes[0]);
        let ground_nm = (crate::geo::distance_m(to_latlon(a), to_latlon(v))
            + crate::geo::distance_m(to_latlon(v), to_latlon(b)))
            / crate::geo::METRES_PER_NM;
        assert!((h - ground_nm / 4.0).abs() < 0.002 * h, "{h} h, expected {} h", ground_nm / 4.0);
        for p in &out {
            assert!(p.motoring);
            assert_eq!(p.stw_kt, 4.0);
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]

        /// Any leg in a calm takes its ground length at 4 kn, from whenever
        /// it leaves.
        #[test]
        fn any_calm_leg_is_motored_at_four_knots(
            dx in -9_000.0..9_000.0f64,
            dy in -9_000.0..9_000.0f64,
            depart_ms in 0i64..10 * H,
        ) {
            prop_assume!(dx.hypot(dy) > 100.0);
            let polar = Polar::parse(DEFAULT_POLAR).unwrap();
            let config = RoutingConfig::default();
            let calm = ConstantWind { from_deg: 0.0, tws_kt: 0.0 };
            let a = here();
            let b = [a[0] + dx, a[1] + dy];
            let mut notes = Vec::new();
            let out = time_polyline(&timing_input(&polar, &calm, None, &config), &[a, b], depart_ms, Water::Open, &mut notes).unwrap();
            let s = (out[0].time_ms - depart_ms) as f64 / 1000.0;
            let ground = crate::geo::distance_m(to_latlon(a), to_latlon(b));
            let expected = ground / (4.0 * crate::geo::METRES_PER_NM / 3600.0);
            prop_assert!((s - expected).abs() < 0.003 * expected + 0.01, "{} s, expected {} s", s, expected);
        }
    }

    /// Each point carries the heading of the leg it ends, as drawn: true
    /// bearings, since the plane is conformal.
    #[test]
    fn each_timed_point_carries_its_legs_heading() {
        let polar = Polar::parse(DEFAULT_POLAR).unwrap();
        let config = RoutingConfig::default();
        let wind = ConstantWind { from_deg: 0.0, tws_kt: 12.0 };
        let a = here();
        let v = [a[0] + 3_000.0, a[1] + 3_000.0];
        let b = [v[0] + 3_000.0, v[1] - 3_000.0];
        let c = [b[0] - 3_000.0, b[1] - 3_000.0];
        let (_, _, out) = hours_and_notes(&timing_input(&polar, &wind, None, &config), &[a, v, b, c]);
        for (p, expected) in out.iter().zip([45.0, 135.0, 225.0]) {
            assert!((p.heading_deg - expected).abs() < 1e-6, "{} vs {expected}", p.heading_deg);
        }
    }

    /// A leg under a metre long is no reason to fail: the timing still
    /// returns a point per vertex, and the sub-metre leg takes no time to
    /// speak of.
    #[test]
    fn a_sub_metre_leg_is_timed_without_failing() {
        let polar = Polar::parse(DEFAULT_POLAR).unwrap();
        let config = RoutingConfig::default();
        let wind = ConstantWind { from_deg: 0.0, tws_kt: 12.0 };
        let a = here();
        let v = [a[0] + 0.5, a[1]];
        let b = sail_from(v, 90.0, 1.0);
        let (h, _, out) = hours_and_notes(&timing_input(&polar, &wind, None, &config), &[a, v, b]);
        assert!(out[0].time_ms < 1_000, "{} ms for half a metre", out[0].time_ms);
        let reach = 1.0 / polar.speed_kt(90.0, 12.0).unwrap();
        assert!((h - reach).abs() < 2.0 / 3600.0, "{h} h, expected {reach} h");
    }
}
