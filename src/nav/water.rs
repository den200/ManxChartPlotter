//! How much water there really is: the sea level forecast, against the
//! levels the chart measures its depths and bridges from.
//!
//! A charted depth is the depth at the chart's own low water. Where there is
//! a tide that is about the lowest it reaches, and the sea is nearly always
//! higher. Where there is none — the Baltic, the inner Danish waters — it is
//! the mean level, and a few days of wind take a metre off it. A bridge's
//! height is measured from the usual high water the same way, and a surge
//! takes from that.
//!
//! Open-Meteo's marine service gives the sea level hour by hour, tide and
//! weather together, but above a reference of its own. So three months of it
//! are asked for: their mean is the mean level, and the five largest tides
//! fitted to them say where low and high water lie at each place.
//!
//! Only ever the cautious way: less water than charted closes shallows, and
//! higher water lowers bridges. Water the tide adds is never counted on.

use super::grib::GeoBox;
use crate::geo::LatLon;

/// The sea is smooth on this scale, and the request stays small.
const STEP_DEG: f64 = 0.25;
const AXIS: (usize, usize) = (2, 5);
/// Days of the past asked for: enough to tell the tides apart (S2 from M2
/// takes 15, N2 from M2 28) and for the mean not to follow the weather.
const PAST_DAYS: u32 = 92;
const KEEP_S: u64 = 3600;

/// Degrees per hour of M2, S2, N2, K1 and O1, the largest tides nearly
/// everywhere.
const TIDES: [f64; 5] = [28.984_104_2, 30.0, 28.439_729_5, 15.041_068_6, 13.943_035_6];
const TERMS: usize = 1 + 2 * TIDES.len();

/// The levels at one place, metres above its mean level.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Levels {
    /// The lowest the tide alone takes it in a year: chart datum nearly
    /// everywhere (lowest astronomical tide).
    lat: f64,
    /// The mean of the day's lowest: chart datum in the United States.
    mllw: f64,
    /// Mean high water springs, where bridges are measured from at the
    /// lowest of the levels in use …
    mhws: f64,
    /// … and mean high water, in the United States.
    mhw: f64,
}

struct Place {
    at: LatLon,
    levels: Levels,
    /// Hourly, above the mean level.
    height: Vec<Option<f32>>,
}

pub struct WaterLevel {
    /// ms UTC, hourly.
    times: Vec<i64>,
    places: Vec<Place>,
}

/// The least and the most water to plan for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shift {
    /// How far the sea falls below chart datum, metres; 0 if it does not.
    pub lower_m: f64,
    pub lowest_at: (LatLon, i64),
    /// How far it rises above the level bridges are measured from.
    pub higher_m: f64,
    pub highest_at: (LatLon, i64),
}

impl WaterLevel {
    /// The sea level round a way from now to `hours_ahead`. Blocking.
    pub fn fetch(way: &[LatLon], hours_ahead: u32, cache_dir: &std::path::Path) -> Result<Self, String> {
        let area = GeoBox::around(way, 0.25);
        let (lats, lons) = (axis(area.south, area.north), axis(area.west, area.east));
        let url = url(&lats, &lons, hours_ahead);
        super::ensemble::fetch_kept(&url, "level", KEEP_S, cache_dir, Self::from_json)
    }

    /// Is this point among the places it knows, or within half a degree of
    /// the nearest?
    pub fn reaches(&self, p: LatLon) -> bool {
        let half = 30.0 * crate::geo::METRES_PER_NM;
        self.places.iter().any(|q| crate::geo::distance_m(p, q.at) <= half)
    }

    fn from_json(text: &str) -> Result<Self, String> {
        let root: serde_json::Value =
            serde_json::from_str(text).map_err(|e| format!("sea level answer unreadable: {e}"))?;
        if let Some(reason) = root.get("reason").and_then(|r| r.as_str()) {
            return Err(reason.trim_end_matches('.').to_string());
        }
        let answers = root.as_array().ok_or("sea level answer is not a list of places")?;
        let times = answers
            .first()
            .and_then(|p| super::pointfx::time_series(p.get("hourly")?))
            .filter(|t| !t.is_empty())
            .ok_or("sea level answer covers no hours")?;
        let places: Vec<Place> = answers
            .iter()
            .filter_map(|p| {
                let level = super::pointfx::series(p.get("hourly")?, "sea_level_height_msl", times.len());
                let fit = fit(&times, &level)?;
                Some(Place {
                    at: LatLon::new(p.get("latitude")?.as_f64()?, p.get("longitude")?.as_f64()?),
                    levels: levels(&fit),
                    height: level.iter().map(|v| v.map(|v| v - fit[0] as f32)).collect(),
                })
            })
            .collect();
        if places.is_empty() {
            return Err("no sea level is forecast for these waters".into());
        }
        Ok(Self { times, places })
    }

    /// The most the sea departs from the chart's levels between two times,
    /// anywhere round the passage.
    pub fn shift(&self, us_charts: bool, from_ms: i64, to_ms: i64) -> Option<Shift> {
        let mut s: Option<Shift> = None;
        for p in &self.places {
            let l = p.levels;
            let (low, high) = if us_charts { (l.mllw, l.mhw) } else { (l.lat, l.mhws) };
            for (t, h) in self.times.iter().zip(&p.height) {
                let (Some(h), true) = (h, (from_ms..=to_ms).contains(t)) else { continue };
                let (lower, higher) = ((low - *h as f64).max(0.0), (*h as f64 - high).max(0.0));
                let here = (p.at, *t);
                let s = s.get_or_insert(Shift { lower_m: lower, lowest_at: here, higher_m: higher, highest_at: here });
                if lower > s.lower_m {
                    (s.lower_m, s.lowest_at) = (lower, here);
                }
                if higher > s.higher_m {
                    (s.higher_m, s.highest_at) = (higher, here);
                }
            }
        }
        s
    }

    /// The same answer from numbers, for tests elsewhere.
    #[cfg(test)]
    pub fn for_test(text: &str) -> Result<Self, String> {
        Self::from_json(text)
    }
}

fn axis(lo: f64, hi: f64) -> Vec<f64> {
    let n = (((hi - lo) / STEP_DEG).ceil() as usize + 1).clamp(AXIS.0, AXIS.1);
    (0..n).map(|i| lo + (hi - lo) * i as f64 / (n - 1) as f64).collect()
}

fn url(lats: &[f64], lons: &[f64], hours_ahead: u32) -> String {
    let places: Vec<(f64, f64)> = lats.iter().flat_map(|la| lons.iter().map(move |lo| (*la, *lo))).collect();
    // To the tenth of a degree, so that a plan made again a mile on asks the
    // same question and has its answer at hand.
    let list = |pick: fn(&(f64, f64)) -> f64| {
        places.iter().map(|p| format!("{:.1}", pick(p))).collect::<Vec<_>>().join(",")
    };
    let days = (hours_ahead.div_ceil(24) + 1).clamp(1, 8);
    format!(
        "https://marine-api.open-meteo.com/v1/marine?latitude={}&longitude={}\
         &hourly=sea_level_height_msl&past_days={PAST_DAYS}&forecast_days={days}\
         &timeformat=unixtime&timezone=UTC",
        list(|p| p.0),
        list(|p| super::grib::normalize_lon(p.1))
    )
}

fn terms(hour: f64) -> [f64; TERMS] {
    let mut row = [1.0; TERMS];
    for (i, speed) in TIDES.iter().enumerate() {
        let (sin, cos) = (speed * hour).to_radians().sin_cos();
        (row[1 + 2 * i], row[2 + 2 * i]) = (cos, sin);
    }
    row
}

/// Least squares: the mean level, then a cosine and a sine for each tide.
/// `None` without a month of levels to fit.
fn fit(times: &[i64], level: &[Option<f32>]) -> Option<[f64; TERMS]> {
    let mut a = [[0.0; TERMS + 1]; TERMS];
    let mut n = 0;
    for (t, v) in times.iter().zip(level) {
        let Some(v) = v else { continue };
        let row = terms((t - times[0]) as f64 / 3_600_000.0);
        for i in 0..TERMS {
            for j in 0..TERMS {
                a[i][j] += row[i] * row[j];
            }
            a[i][TERMS] += row[i] * *v as f64;
        }
        n += 1;
    }
    if n < 30 * 24 {
        return None;
    }
    // Gauss, largest pivot first.
    for i in 0..TERMS {
        let p = (i..TERMS).max_by(|x, y| a[*x][i].abs().total_cmp(&a[*y][i].abs()))?;
        a.swap(i, p);
        if a[i][i].abs() < 1e-9 {
            return None;
        }
        for r in 0..TERMS {
            if r != i {
                let f = a[r][i] / a[i][i];
                let pivot = a[i];
                a[r].iter_mut().zip(pivot).for_each(|(v, p)| *v -= f * p);
            }
        }
    }
    let mut x = [0.0; TERMS];
    for i in 0..TERMS {
        x[i] = a[i][TERMS] / a[i][i];
    }
    Some(x)
}

/// The levels a year of these tides reaches.
fn levels(fit: &[f64; TERMS]) -> Levels {
    let tide: Vec<f64> = (0..365 * 24)
        .map(|h| terms(h as f64).iter().zip(fit).skip(1).map(|(a, b)| a * b).sum())
        .collect();
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len().max(1) as f64;
    // A tidal day is 24 h 50 min.
    let day_low: Vec<f64> = tide.chunks_exact(25).map(|d| d.iter().copied().fold(f64::MAX, f64::min)).collect();
    let highs: Vec<f64> = tide.windows(3).filter(|w| w[1] >= w[0] && w[1] > w[2]).map(|w| w[1]).collect();
    let size = |i: usize| fit[1 + 2 * i].hypot(fit[2 + 2 * i]);
    Levels {
        lat: tide.iter().copied().fold(0.0, f64::min),
        mllw: mean(&day_low),
        mhws: size(0) + size(1),
        mhw: mean(&highs),
    }
}

/// An answer in the service's shape, one place: a year's tide of the given
/// `(amplitude, phase)` per [`TIDES`] about `mean`, plus `weather(hour)`.
/// Time 0 is `PAST_DAYS` in.
#[cfg(test)]
pub(crate) fn answer(mean: f64, tides: [(f64, f64); 5], days: i64, weather: impl Fn(i64) -> f64) -> String {
    let past = PAST_DAYS as i64 * 24;
    let hours: Vec<i64> = (-past..days * 24).collect();
    let level: Vec<f64> = hours
        .iter()
        .map(|h| {
            let tide: f64 =
                TIDES.iter().zip(tides).map(|(speed, (a, g))| a * (speed * *h as f64 - g).to_radians().cos()).sum();
            mean + tide + weather(*h)
        })
        .collect();
    serde_json::json!([{ "latitude": 56.0, "longitude": 11.0, "hourly": {
        "time": hours.iter().map(|h| h * 3600).collect::<Vec<_>>(), "sea_level_height_msl": level } }])
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const H: i64 = 3_600_000;
    const NONE: [(f64, f64); 5] = [(0.0, 0.0); 5];

    /// No tide, and a storm that empties the water by 0.8 m for six hours:
    /// that much less than charted, and at that hour. The service's own
    /// reference, 17 cm off here, does not come into it.
    #[test]
    fn wind_takes_water_off_a_sea_without_tide() {
        let w = WaterLevel::for_test(&answer(-0.17, NONE, 3, |h| if (20..26).contains(&h) { -0.8 } else { 0.0 })).unwrap();
        let s = w.shift(false, 0, 48 * H).unwrap();
        assert!((s.lower_m - 0.8).abs() < 0.03, "{s:?}");
        assert!((20 * H..26 * H).contains(&s.lowest_at.1));
        assert!(s.higher_m < 0.03, "{s:?}");
        // Over before the storm, there is nothing to allow for.
        assert!(w.shift(false, 0, 12 * H).unwrap().lower_m < 0.03);
        assert_eq!(w.shift(false, 900 * H, 901 * H), None);
        // Known at 56°N 11°E: 24 miles north is near enough, a degree is not.
        assert!(w.reaches(LatLon::new(56.4, 11.0)) && !w.reaches(LatLon::new(57.0, 11.0)));
    }

    /// Two metres of M2 and 0.7 m of S2: springs reach 2.7 m either side of
    /// the mean, which is the chart's zero and the bridges' level. The tide
    /// alone never goes past them; half a metre of surge does, by as much,
    /// if it meets the top of springs.
    #[test]
    fn a_tide_stays_within_the_charts_levels_and_a_surge_does_not() {
        let tides = [(2.0, 0.0), (0.7, 0.0), (0.0, 0.0), (0.0, 0.0), (0.0, 0.0)];
        let w = WaterLevel::for_test(&answer(0.3, tides, 8, |_| 0.0)).unwrap();
        let l = w.places[0].levels;
        assert!((l.lat + 2.7).abs() < 0.03 && (l.mhws - 2.7).abs() < 0.01, "{l:?}");
        let s = w.shift(false, 0, 190 * H).unwrap();
        assert!(s.lower_m < 0.03 && s.higher_m < 0.03, "{s:?}");
        let w = WaterLevel::for_test(&answer(0.3, tides, 8, |h| if h.abs() < 3 { 0.5 } else { 0.0 })).unwrap();
        let s = w.shift(false, -H, H).unwrap();
        assert!((s.higher_m - 0.5).abs() < 0.03 && s.highest_at.1 == 0, "{s:?}");
    }

    /// United States charts count from the *mean* of the lowest waters, so a
    /// spring low is below their zero where the rest of the world's is not.
    /// M2 and S2 alone: half the days' lows lie above 2.0 m below the mean
    /// and none more than 2.7, and the mean of high waters is the mean
    /// height of the envelope, about M2 itself.
    #[test]
    fn spring_low_water_is_below_an_american_charts_zero() {
        let tides = [(2.0, 0.0), (0.7, 0.0), (0.0, 0.0), (0.0, 0.0), (0.0, 0.0)];
        let w = WaterLevel::for_test(&answer(0.0, tides, 8, |_| 0.0)).unwrap();
        let l = w.places[0].levels;
        assert!((l.mhw - 2.03).abs() < 0.08, "{l:?}");
        assert!((l.mllw + 2.05).abs() < 0.1, "{l:?}");
        let s = w.shift(true, 0, 190 * H).unwrap();
        assert!((s.lower_m - 0.65).abs() < 0.12, "{s:?}");
    }

    /// Places without sea are left out, and a refusal or an answer without
    /// any sea is an error, not a level sea.
    #[test]
    fn no_answer_is_not_a_level_sea() {
        let good: serde_json::Value = serde_json::from_str(&answer(0.0, NONE, 1, |_| 0.0)).unwrap();
        let mut two = good.as_array().unwrap().clone();
        let n = two[0]["hourly"]["time"].as_array().unwrap().len();
        let mut dry = two[0].clone();
        dry["hourly"]["sea_level_height_msl"] = vec![serde_json::Value::Null; n].into();
        two.push(dry.clone());
        assert_eq!(WaterLevel::for_test(&serde_json::json!(two).to_string()).unwrap().places.len(), 1);
        for text in ["", "[]", r#"{"error":true,"reason":"Too many requests."}"#, &serde_json::json!([dry]).to_string()] {
            assert!(WaterLevel::for_test(text).is_err(), "{}", &text[..text.len().min(80)]);
        }
    }

    #[test]
    fn the_request_covers_both_ends_and_three_months() {
        let u = url(&axis(55.0, 55.4), &axis(10.0, 10.2), 30);
        assert!(u.contains("latitude=55.0,55.0,55.2,55.2,55.4,55.4&longitude=10.0,10.2,"), "{u}");
        assert!(u.contains("past_days=92&forecast_days=3"), "{u}");
    }
}
