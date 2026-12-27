//! The numbers that can hurt a boat, worked out a second time.
//!
//! Each test does the sum in the plainest way there is — moving both ships a
//! second at a time, sailing the route again through the wind — and holds
//! Manx's answer against it. Nothing of Manx's own arithmetic is used: the
//! Earth here is a ball and the polar a formula.

use crate::geo::LatLon;
use proptest::prelude::*;

/// Metres to a nautical mile, and the Earth's mean radius.
const NM: f64 = 1852.0;
const R: f64 = 6_371_008.8;
/// A ball is not the Earth: up to 0.56 % at the pole and the equator.
const BALL: f64 = 0.006;

type V = [f64; 3];

fn up(p: LatLon) -> V {
    let (la, lo) = (p.lat.to_radians(), p.lon.to_radians());
    [la.cos() * lo.cos(), la.cos() * lo.sin(), la.sin()]
}
fn dot(a: V, b: V) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: V, b: V) -> V {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn len(a: V) -> f64 {
    dot(a, a).sqrt()
}
/// Metres between two places on the ball.
fn metres(a: LatLon, b: LatLon) -> f64 {
    let (a, b) = (up(a), up(b));
    len(cross(a, b)).atan2(dot(a, b)) * R
}
/// The course from one place to another, degrees.
fn course(a: LatLon, b: LatLon) -> f64 {
    let q = up(b);
    let lo = a.lon.to_radians();
    let la = a.lat.to_radians();
    let east = [-lo.sin(), lo.cos(), 0.0];
    let north = [-la.sin() * lo.cos(), -la.sin() * lo.sin(), la.cos()];
    dot(q, east).atan2(dot(q, north)).to_degrees().rem_euclid(360.0)
}
/// A short step: metres east and north.
fn step(p: LatLon, east: f64, north: f64) -> LatLon {
    let lat = p.lat + (north / R).to_degrees();
    let lon = p.lon + (east / R).to_degrees() / ((p.lat + lat) / 2.0).to_radians().cos();
    LatLon::new(lat, (lon + 540.0).rem_euclid(360.0) - 180.0)
}
fn turn(a: f64, b: f64) -> f64 {
    (a - b + 180.0).rem_euclid(360.0) - 180.0
}

fn anywhere() -> impl Strategy<Value = LatLon> {
    (-75.0..75.0f64, -180.0..180.0f64).prop_map(|(a, b)| LatLon::new(a, b))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(3000))]

    #[test]
    fn range_and_bearing(a in anywhere(), e in -300.0..300.0f64, n in -300.0..300.0f64) {
        let b = step(a, e * NM, n * NM);
        prop_assume!(e.hypot(n) > 0.1 && b.lat.abs() < 80.0);
        let (m, rad) = crate::geo::range_bearing(a, b);
        let d = metres(a, b);
        prop_assert!((m - d).abs() < BALL * d + 0.01, "{m} for {d}");
        prop_assert!(turn(rad.to_degrees(), course(a, b)).abs() < 0.4, "{} for {}", rad.to_degrees(), course(a, b));
    }

    /// Both ships moved on a second at a time until they are nearest.
    #[test]
    fn closest_approach(
        a in anywhere(), east in -12.0..12.0f64, north in -12.0..12.0f64,
        c1 in 0.0..360.0f64, v1 in 0.0..25.0f64, c2 in 0.0..360.0f64, v2 in 0.0..25.0f64,
    ) {
        use crate::geo::{cpa, Motion};
        let b = step(a, east * NM, north * NM);
        let ms = NM / 3600.0;
        let ship = |at, c: f64, v: f64| Motion { at, course: c.to_radians(), speed: v * ms };
        let (mut p, mut q) = (a, b);
        let go = |p: LatLon, c: f64, v: f64, s: f64| {
            let c = c.to_radians();
            step(p, c.sin() * v * ms * s, c.cos() * v * ms * s)
        };
        let (mut least, mut when) = (metres(p, q), 0.0);
        const DT: f64 = 5.0;
        for i in 1..=2160 {
            (p, q) = (go(p, c1, v1, DT), go(q, c2, v2, DT));
            let d = metres(p, q);
            if d < least {
                (least, when) = (d, i as f64 * DT);
            }
        }
        let Some(said) = cpa(ship(a, c1, v1), ship(b, c2, v2)) else {
            prop_assert!((least - metres(a, b)).abs() < 20.0);
            return Ok(());
        };
        // Within the three hours sailed here.
        prop_assume!(said.seconds < 10_000.0);
        // Manx sums on a flat sea, as a radar does. On the ball "north" is not
        // the same way for both ships, so steady courses bend together by the
        // angle between their meridians.
        let sailed = when.max(said.seconds);
        let drawn_apart = (c1.to_radians().sin() * v1 - c2.to_radians().sin() * v2).abs() * ms * sailed;
        let bend = (east.abs() * NM + drawn_apart) / R * (a.lat.abs().max(b.lat.abs()) + 1.0).to_radians().tan();
        let run = v1.max(v2) * ms * sailed;
        let slack = 30.0 + 0.012 * metres(a, b) + bend * run;
        prop_assert!((said.distance_m - least).abs() < slack, "{said:?}, sailed: {least} m in {when} s");
        prop_assert_eq!(said.past, said.seconds == 0.0 && said.past);
        // When two ships stay almost level the moment means little.
        let closing = (metres(a, b) - least) / when.max(1.0);
        if closing > 1.0 {
            prop_assert!((said.seconds - when).abs() < 60.0 + 0.03 * when + bend * run / closing, "{said:?}, sailed: {when} s");
        }
    }

    /// How far off the track, and to which side: the nearest of a thousand
    /// points along it.
    #[test]
    fn off_the_track(
        a in anywhere(), c in 0.0..360.0f64, nm in 1.0..60.0f64, along in 0.05..0.95f64, off in -3.0..3.0f64, rhumb: bool,
    ) {
        use crate::nav::{follow::{Following, FollowConfig}, model::{Route, Waypoint, WaypointSet}};
        prop_assume!(off.abs() > 0.02);
        let rad = c.to_radians();
        let b = step(a, rad.sin() * nm * NM, rad.cos() * nm * NM);
        prop_assume!(b.lat.abs() < 78.0);
        // Along the great circle on the ball, or straight on Mercator's chart.
        let y = |lat: f64| (std::f64::consts::FRAC_PI_4 + lat.to_radians() / 2.0).tan().ln();
        let dlon = turn(b.lon, a.lon);
        let on = |f: f64| {
            if rhumb {
                let m = y(a.lat) + f * (y(b.lat) - y(a.lat));
                let lat = (2.0 * m.exp().atan()).to_degrees() - 90.0;
                LatLon::new(lat, a.lon + f * dlon)
            } else {
                let (p, q) = (up(a), up(b));
                let w = len(cross(p, q)).atan2(dot(p, q));
                let (i, j) = (((1.0 - f) * w).sin() / w.sin(), (f * w).sin() / w.sin());
                let v = [0, 1, 2].map(|k| i * p[k] + j * q[k]);
                LatLon::new((v[2] / len(v)).asin().to_degrees(), v[1].atan2(v[0]).to_degrees())
            }
        };
        let ahead = course(on(along), on(along + 0.001)).to_radians();
        // To starboard is a right angle clockwise from the way ahead.
        let boat = step(on(along), ahead.cos() * off * NM, -ahead.sin() * off * NM);
        let near = (0..=2000).map(|i| metres(boat, on(i as f64 / 2000.0))).fold(f64::MAX, f64::min) / NM;

        let mut set = WaypointSet::default();
        let mut route = Route::new("leg");
        for p in [a, b] {
            route.waypoints.push(set.insert(Waypoint::new("wp", p.lat, p.lon)));
        }
        route.recompute_legs(&set);
        if !rhumb {
            route.legs[0].kind = crate::nav::LegKind::GreatCircle;
            route.recompute_legs(&set);
        }
        let g = Following::start(&route, FollowConfig::default()).unwrap()
            .update(&route, &set, boat, Some(6.0), Some(c)).unwrap();
        prop_assume!(!g.finished);
        // The Earth's bulge moves a great circle a little; the line is as
        // long as the leg.
        let slack = 0.03 + 0.012 * near + 0.0004 * nm;
        prop_assert!((g.xte_nm.abs() - near).abs() < slack, "{} for {near} on {nm} NM", g.xte_nm);
        if near > 2.0 * slack {
            prop_assert_eq!(g.xte_nm > 0.0, off > 0.0, "{} for {}", g.xte_nm, off);
        }
        let left = metres(boat, b) / NM;
        prop_assert!((g.dtg_nm - left).abs() < BALL * left + 0.01);
    }
}

mod sailed_again {
    use super::*;
    use crate::nav::angles::{deg_to_bam, Bam};
    use crate::nav::isochrone::{solve, CurrentField, IsochroneInput, WindField};
    use crate::nav::model::{RoutingConfig, TackState};
    use crate::nav::polar::Polar;

    fn place(pos: [f64; 2]) -> LatLon {
        let (lat, lon) = crate::render::projection::Projection::to_wgs84(pos[0], pos[1]);
        LatLon::new(lat, lon)
    }

    /// A boat's speed: none within 40° of the wind, best on a broad reach.
    fn polar_kt(twa: f64, tws: f64) -> f64 {
        if twa < 40.0 {
            return 0.0;
        }
        let shape = 0.6 + 0.4 * ((twa - 40.0) / 140.0 * std::f64::consts::PI).sin();
        8.0 * (1.0 - (-tws / 8.0).exp()) * shape
    }

    /// Wind and stream that change smoothly over the sea and through the day.
    #[derive(Clone, Copy)]
    struct Weather {
        from: f64,
        veer_per_h: f64,
        veer_per_deg: f64,
        kt: f64,
        gain_per_h: f64,
        stream: f64,
        turns_h: f64,
        set: f64,
    }

    impl Weather {
        fn wind_at(&self, p: LatLon, h: f64) -> (f64, f64) {
            let from = self.from + self.veer_per_h * h + self.veer_per_deg * (p.lat - 56.0);
            (from.rem_euclid(360.0), (self.kt + self.gain_per_h * h).clamp(5.0, 22.0))
        }
        /// Knots to the east and north.
        fn stream_at(&self, h: f64) -> (f64, f64) {
            let kt = self.stream * (std::f64::consts::TAU * h / self.turns_h).cos();
            (kt * self.set.to_radians().sin(), kt * self.set.to_radians().cos())
        }
    }

    impl WindField for Weather {
        fn wind(&self, pos: [f64; 2], t: i64) -> (Bam, f64) {
            let (from, kt) = self.wind_at(place(pos), t as f64 / 3.6e6);
            (deg_to_bam(from), kt)
        }
    }
    impl CurrentField for Weather {
        fn current(&self, _: [f64; 2], t: i64) -> (f64, f64) {
            let (e, n) = self.stream_at(t as f64 / 3.6e6);
            (e * NM / 3600.0, n * NM / 3600.0)
        }
        fn max_speed_ms(&self) -> f64 {
            self.stream.abs() * NM / 3600.0
        }
    }

    /// Knots towards `to` over the ground, steering so that the stream does
    /// not put her off the line; nothing if no heading does.
    fn made_good(w: &Weather, at: LatLon, to: LatLon, h: f64) -> Option<f64> {
        let (from, kt) = w.wind_at(at, h);
        let (se, sn) = w.stream_at(h);
        // The wind a boat feels that the water carries.
        let (we, wn) = (kt * from.to_radians().sin() + se, kt * from.to_radians().cos() + sn);
        let (from, kt) = (we.atan2(wn).to_degrees(), we.hypot(wn));
        let track = course(at, to);
        (-1200..=1200)
            .filter_map(|i| {
                let heading = track + i as f64 * 0.1;
                let v = polar_kt(turn(heading, from).abs(), kt);
                let (e, n) = (v * heading.to_radians().sin() + se, v * heading.to_radians().cos() + sn);
                let (s, c) = track.to_radians().sin_cos();
                let (along, across) = (e * s + n * c, e * c - n * s);
                (across.abs() < 0.03 && v > 0.0).then_some(along)
            })
            .max_by(f64::total_cmp)
            .filter(|v| *v > 0.1)
    }

    /// Sail the plan from mark to mark by the clock, and be there when it says.
    #[test]
    fn a_planned_passage_takes_as_long_as_it_says() {
        let twas: Vec<f64> = (0..=36).map(|i| i as f64 * 5.0).collect();
        let tws = [2.0, 4.0, 6.0, 8.0, 10.0, 12.0, 14.0, 16.0, 20.0, 25.0, 30.0];
        let mut text = String::from("twa/tws");
        tws.iter().for_each(|w| text += &format!(";{w}"));
        for a in &twas {
            text += &format!("\n{a}");
            tws.iter().for_each(|w| text += &format!(";{:.3}", polar_kt(*a, *w)));
        }
        let polar = Polar::parse(&text).unwrap();
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut rnd = |a: f64, b: f64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            a + (b - a) * (seed % 1_000_003) as f64 / 1_000_003.0
        };
        let mut off = Vec::new();
        for case in 0..16 {
            let start = LatLon::new(56.0, 3.0);
            let (nm, way) = (rnd(15.0, 90.0), rnd(0.0, 360.0).to_radians());
            let finish = step(start, way.sin() * nm * NM, way.cos() * nm * NM);
            let w = Weather {
                from: rnd(0.0, 360.0),
                veer_per_h: rnd(-6.0, 6.0),
                veer_per_deg: rnd(-20.0, 20.0),
                kt: rnd(8.0, 16.0),
                gain_per_h: rnd(-0.6, 0.6),
                stream: if case % 2 == 0 { 0.0 } else { rnd(0.2, 1.5) },
                turns_h: 12.4,
                set: rnd(0.0, 360.0),
            };
            let config = RoutingConfig { max_opposed: 1e9, tack_penalty_day_s: 120, gybe_penalty_day_s: 120, ..Default::default() };
            let plan = solve(&IsochroneInput {
                polar: &polar, wind: &w, grid: None, start, finish, depart_ms: 0, config: &config, dt_s: 900,
                offing_min_m: 0.0, waves: None, current: Some(&w), gates: &[],
            })
            .unwrap_or_else(|e| panic!("case {case}: {e}"));

            let (mut at, mut h, mut tack) = (start, 0.0, None::<TackState>);
            let mut stuck = 0.0;
            for p in &plan.points[1..] {
                if tack.is_some_and(|t| t != p.tack) {
                    h += 120.0 / 3600.0;
                }
                tack = Some(p.tack);
                // Up to where the mark is a boat's length off.
                while metres(at, p.pos) > 30.0 {
                    const DT_H: f64 = 1.0 / 60.0;
                    // A leg laid close-hauled can be a hair too high for the
                    // wind of a minute: she pinches or waits it out.
                    let v = made_good(&w, at, p.pos, h).unwrap_or_else(|| {
                        stuck += DT_H;
                        let (_, kt) = w.wind_at(at, h);
                        polar_kt(40.0, kt)
                    });
                    let left = metres(at, p.pos) / NM;
                    let dt = DT_H.min(left / v);
                    let c = course(at, p.pos).to_radians();
                    at = step(at, c.sin() * v * dt * NM, c.cos() * v * dt * NM);
                    h += dt;
                    assert!(h < 200.0, "case {case} never arrives");
                }
            }
            let said = plan.arrival_ms as f64 / 3.6e6;
            println!("{case}: {nm:.0} NM, {} points, says {said:.2} h, sailed {h:.2} h, {stuck:.2} h pinching", plan.points.len());
            assert!((metres(plan.points.last().unwrap().pos, finish)) < 0.15 * NM);
            off.push(h / said - 1.0);
        }
        let worst = off.iter().fold(0.0f64, |a, b| a.max(b.abs()));
        let mean = off.iter().sum::<f64>() / off.len() as f64;
        assert!(worst < 0.06 && mean.abs() < 0.015, "worst {worst:.3}, on average {mean:.3}");
    }
}
