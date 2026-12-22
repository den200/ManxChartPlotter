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

    #[test]
    fn the_far_north_has_midnight_sun_and_dark_noons() {
        let tromso = LatLon::new(69.65, 18.96);
        let at = |mo, d, h| Utc.with_ymd_and_hms(2024, mo, d, h, 0, 0).unwrap().timestamp_millis();
        assert!(is_up(tromso, at(6, 21, 23)));
        assert!(!is_up(tromso, at(12, 21, 11)));
    }
}
