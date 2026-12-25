//! Is it day or night, somewhere and sometime.
//!
//! The Astronomical Almanac's low-precision sun: good to a hundredth of a
//! degree, which is a few seconds of sunset.

use crate::geo::LatLon;

/// The sun's centre at sunrise and sunset, degrees: half its width and the
/// bending of the air at the horizon.
const HORIZON_DEG: f64 = -0.833;

/// The sun is above the horizon at `pos` at `time_ms` (UTC, Unix epoch).
pub fn is_up(pos: LatLon, time_ms: i64) -> bool {
    altitude_deg(pos, time_ms) > HORIZON_DEG
}

/// Every stretch of darkness at `pos` within a time span, to the second.
pub fn nights(pos: LatLon, from_ms: i64, to_ms: i64) -> Vec<(i64, i64)> {
    const STEP_MS: i64 = 15 * 60_000;
    let mut out = Vec::new();
    let mut up = is_up(pos, from_ms);
    let mut dark_from = from_ms;
    let mut t = from_ms;
    while t < to_ms {
        let next = (t + STEP_MS).min(to_ms);
        if is_up(pos, next) != up {
            let (mut before, mut after) = (t, next);
            while after - before > 1000 {
                let mid = (before + after) / 2;
                if is_up(pos, mid) == up { before = mid } else { after = mid }
            }
            if up { dark_from = after } else { out.push((dark_from, after)) }
            up = !up;
        }
        t = next;
    }
    if !up && dark_from < to_ms {
        out.push((dark_from, to_ms));
    }
    out
}

fn altitude_deg(pos: LatLon, time_ms: i64) -> f64 {
    // Days since noon on 1 January 2000.
    let n = time_ms as f64 / 86_400_000.0 - 10_957.5;
    let anomaly = (357.528 + 0.985_600_3 * n).to_radians();
    let longitude =
        (280.460 + 0.985_647_4 * n + 1.915 * anomaly.sin() + 0.020 * (2.0 * anomaly).sin()).to_radians();
    let tilt = (23.439 - 0.000_000_4 * n).to_radians();
    let declination = (tilt.sin() * longitude.sin()).asin();
    let right_ascension = (tilt.cos() * longitude.sin()).atan2(longitude.cos());
    let sidereal = (280.460_62 + 360.985_647_37 * n + pos.lon).to_radians();
    let lat = pos.lat.to_radians();
    (lat.sin() * declination.sin() + lat.cos() * declination.cos() * (sidereal - right_ascension).cos())
        .asin()
        .to_degrees()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    /// Published sunrises and sunsets, to the minute, UTC: dark two minutes
    /// before the one and after the other, light two minutes inside them.
    #[test]
    fn the_sun_rises_and_sets_when_the_almanac_says() {
        let day = |lat, lon, (y, mo, d), rise: (u32, u32), set: (u32, u32)| {
            let p = LatLon::new(lat, lon);
            let at = |(h, m): (u32, u32), off: i64| {
                let t = Utc.with_ymd_and_hms(y, mo, d, h, m, 0).unwrap().timestamp_millis();
                is_up(p, t + off * 60_000)
            };
            assert_eq!((at(rise, -2), at(rise, 2)), (false, true), "sunrise at {lat}, {lon}");
            assert_eq!((at(set, -2), at(set, 2)), (true, false), "sunset at {lat}, {lon}");
        };
        // London, the shortest day of 2024: 08:04 to 15:53.
        day(51.507, -0.128, (2024, 12, 21), (8, 4), (15, 53));
        // New York the same day: 07:17 to 16:32, five hours behind.
        day(40.713, -74.006, (2024, 12, 21), (12, 17), (21, 32));
    }

    /// Auckland, where the UTC day begins at one in the afternoon: from noon
    /// UTC on the 20th to noon on the 21st of December 2024 it is dark until
    /// 05:58 local (16:58 UTC) and again from 20:39 (07:39 UTC).
    #[test]
    fn the_nights_are_found_far_from_greenwich() {
        let at = |d, h, m| Utc.with_ymd_and_hms(2024, 12, d, h, m, 0).unwrap().timestamp_millis();
        let (from, to) = (at(20, 12, 0), at(21, 12, 0));
        let n = nights(LatLon::new(-36.85, 174.76), from, to);
        assert_eq!(n.len(), 2);
        assert_eq!((n[0].0, n[1].1), (from, to));
        assert!((n[0].1 - at(20, 16, 58)).abs() < 120_000, "{n:?}");
        assert!((n[1].0 - at(21, 7, 39)).abs() < 120_000, "{n:?}");
        // The polar night is one night, and the midnight sun none.
        assert_eq!(nights(LatLon::new(78.0, 15.0), from, to), vec![(from, to)]);
        assert_eq!(nights(LatLon::new(-78.0, 15.0), from, to), vec![]);
    }

    #[test]
    fn the_far_north_has_midnight_sun_and_dark_noons() {
        let tromso = LatLon::new(69.65, 18.96);
        let at = |mo, d, h| Utc.with_ymd_and_hms(2024, mo, d, h, 0, 0).unwrap().timestamp_millis();
        assert!(is_up(tromso, at(6, 21, 23)));
        assert!(!is_up(tromso, at(12, 21, 11)));
    }
}
