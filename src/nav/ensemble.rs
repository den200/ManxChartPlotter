//! Wind for a passage from every free model that covers it.
//!
//! The router plans on the wind the point forecast ([`super::pointfx`])
//! shows: the best local model for the first two days, and past its reach the
//! median of all of them, each hour, at each point. The finished route is
//! then timed on every model by itself, so the skipper hears when they
//! disagree. A model that does not cover the whole passage is left out.

use super::grib::{GeoBox, GribForecast};
use super::pointfx::{leader_name, local_leads, mean_bearing, median, series, time_series, BEST_LOCAL, MODELS};

/// Spacing asked for, degrees, and the points per axis at least and at most.
/// 64 places keep a plan a small part of the free service's daily allowance.
const STEP_DEG: f64 = 0.15;
const AXIS: (usize, usize) = (3, 8);
/// An answer is used again this long: the models themselves are renewed
/// every few hours, and a plan is often made over with another choice.
const KEEP_S: u64 = 3600;

pub struct Ensemble {
    /// What to plan on: the best local model, then the median.
    pub plan: GribForecast,
    /// Each model by itself, as far ahead as it reaches.
    pub members: Vec<(&'static str, GribForecast)>,
}

fn url(lats: &[f64], lons: &[f64], hours_ahead: u32) -> String {
    let places: Vec<(f64, f64)> = lats.iter().flat_map(|la| lons.iter().map(move |lo| (*la, *lo))).collect();
    let list = |pick: fn(&(f64, f64)) -> f64| {
        places.iter().map(|p| format!("{:.3}", pick(p))).collect::<Vec<_>>().join(",")
    };
    // Days count from today's midnight, so the horizon needs one more.
    let days = (hours_ahead.div_ceil(24) + 1).clamp(1, 8);
    format!(
        "https://api.open-meteo.com/v1/forecast?latitude={}&longitude={}\
         &hourly=wind_speed_10m,wind_direction_10m,wind_gusts_10m&wind_speed_unit=kn\
         &timeformat=unixtime&timezone=UTC&cell_selection=sea&forecast_days={days}&models={},{BEST_LOCAL}",
        list(|p| p.0),
        list(|p| super::grib::normalize_lon(p.1)),
        MODELS.map(|(id, _)| id).join(",")
    )
}

/// The answer to a request, from the cache if it was asked within `keep_s`.
/// Only an answer that reads well is kept.
pub(super) fn fetch_kept<T>(
    url: &str,
    kind: &str,
    keep_s: u64,
    cache_dir: &std::path::Path,
    read: impl Fn(&str) -> Result<T, String>,
) -> Result<T, String> {
    use std::hash::{Hash, Hasher};
    let mut hash = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut hash);
    let kept = cache_dir.join(format!("{kind}-{:016x}.json", hash.finish()));
    let fresh = std::fs::metadata(&kept)
        .and_then(|m| m.modified())
        .is_ok_and(|t| t.elapsed().is_ok_and(|age| age.as_secs() < keep_s));
    if fresh {
        if let Some(answer) = std::fs::read_to_string(&kept).ok().and_then(|t| read(&t).ok()) {
            return Ok(answer);
        }
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(60)))
        // Out of reach of a network, a plan should not wait a minute to
        // find out.
        .timeout_connect(Some(std::time::Duration::from_secs(8)))
        // A refusal comes with its reason in the body.
        .http_status_as_error(false)
        .build()
        .into();
    let text = agent
        .get(url)
        .call()
        .map_err(|e| super::net_error(&e))?
        .body_mut()
        .read_to_string()
        .map_err(|e| super::net_error(&e))?;
    let answer = read(&text)?;
    let _ = std::fs::create_dir_all(cache_dir).and_then(|_| crate::paths::write_whole(&kept, text.as_bytes()));
    Ok(answer)
}

impl Ensemble {
    /// Fetch the wind over `area` out to `hours_ahead`. Blocking.
    pub fn fetch(area: GeoBox, hours_ahead: u32, cache_dir: &std::path::Path) -> Result<Self, String> {
        let axis = |lo: f64, hi: f64| -> Vec<f64> {
            let n = (((hi - lo) / STEP_DEG).ceil() as usize + 1).clamp(AXIS.0, AXIS.1);
            (0..n).map(|i| lo + (hi - lo) * i as f64 / (n - 1) as f64).collect()
        };
        let (lats, lons) = (axis(area.south, area.north), axis(area.west, area.east));
        let url = url(&lats, &lons, hours_ahead);
        let now = chrono::Utc::now().timestamp_millis();

        let e = fetch_kept(&url, "models", KEEP_S, cache_dir, |text| Self::from_json(text, &lats, &lons, now))?;
        log::info!("ensemble: {}, {}×{} places", e.plan.label, lats.len(), lons.len());
        Ok(e)
    }

    pub(crate) fn from_json(text: &str, lats: &[f64], lons: &[f64], now_ms: i64) -> Result<Self, String> {
        let root: serde_json::Value =
            serde_json::from_str(text).map_err(|e| format!("forecast answer unreadable: {e}"))?;
        if let Some(reason) = root.get("reason").and_then(|r| r.as_str()) {
            return Err(reason.trim_end_matches('.').to_string());
        }
        let places = root.as_array().ok_or("forecast answer is not a list of places")?;
        let cells = lats.len() * lons.len();
        if places.len() != cells {
            return Err(format!("forecast answer has {} places of {cells}", places.len()));
        }
        let hourly: Vec<&serde_json::Value> = places.iter().filter_map(|p| p.get("hourly")).collect();
        let times = hourly.first().and_then(|h| time_series(h)).unwrap_or_default();
        if hourly.len() != cells || times.is_empty() {
            return Err("forecast answer covers no hours".into());
        }
        let n = times.len();

        // Per model and hour: speed, direction and gust at every place.
        type Hour = Vec<[f32; 3]>;
        // As far as a model answers everywhere on the passage.
        let answers = |id: &str| -> Vec<Hour> {
            let get = |what: &str| -> Vec<Vec<Option<f32>>> {
                hourly.iter().map(|h| series(h, &format!("{what}_{id}"), n)).collect()
            };
            let (speed, dir, gust) = (get("wind_speed_10m"), get("wind_direction_10m"), get("wind_gusts_10m"));
            (0..n)
                .map_while(|t| {
                    (0..cells)
                        .map(|c| Some([speed[c][t]?, dir[c][t]?, gust[c][t].unwrap_or(f32::NAN)]))
                        .collect()
                })
                .collect()
        };
        let models: Vec<(&'static str, Vec<Hour>)> =
            MODELS.iter().map(|(id, name)| (*name, answers(id))).filter(|m| !m.1.is_empty()).collect();
        let best: Vec<Hour> =
            answers(BEST_LOCAL).into_iter().zip(&times).take_while(|(_, t)| local_leads(**t, now_ms)).map(|b| b.0).collect();
        let reach = models.iter().map(|m| m.1.len()).max().ok_or("no weather model covers the passage")?;

        let mut wind: Vec<Hour> = (0..reach)
            .map(|t| {
                (0..cells)
                    .map(|c| {
                        let all: Vec<[f32; 3]> = models.iter().filter_map(|m| m.1.get(t)).map(|h| h[c]).collect();
                        let mut speed: Vec<f32> = all.iter().map(|w| w[0]).collect();
                        let dir: Vec<f32> = all.iter().map(|w| w[1]).collect();
                        let mut gust: Vec<f32> = all.iter().map(|w| w[2]).filter(|g| !g.is_nan()).collect();
                        [
                            median(&mut speed).unwrap_or(0.0),
                            mean_bearing(&dir).unwrap_or(0.0),
                            median(&mut gust).unwrap_or(f32::NAN),
                        ]
                    })
                    .collect()
            })
            .collect();
        for (hour, best) in wind.iter_mut().zip(&best) {
            for (w, b) in hour.iter_mut().zip(best) {
                *w = [b[0], b[1], if b[2].is_nan() { w[2] } else { b[2] }];
            }
        }
        let field = |label: String, hours: &[Hour]| {
            GribForecast::from_winds(label, times[..hours.len()].to_vec(), lats.to_vec(), lons.to_vec(), hours)
        };
        let names: Vec<&str> = models.iter().map(|m| m.0).collect();
        let label = if best.is_empty() {
            format!("Open-Meteo, median of {}", names.join(", "))
        } else {
            // The same model all over the passage, or it goes by no name.
            let speeds = |hours: &[Hour]| -> Vec<Option<f32>> { hours.iter().flatten().map(|w| Some(w[0])).collect() };
            let of: Vec<_> = models.iter().map(|m| (m.0, speeds(&m.1))).collect();
            let leader = leader_name(&speeds(&best), of.iter().map(|m| (m.0, m.1.as_slice())));
            format!("Open-Meteo, {leader} for two days, then the median of {}", names.join(", "))
        };
        Ok(Self {
            plan: field(label, &wind),
            members: models.iter().map(|(name, hours)| (*name, field(name.to_string(), hours))).collect(),
        })
    }

    #[cfg(test)]
    pub fn for_test(text: &str, lats: &[f64], lons: &[f64]) -> Result<Self, String> {
        Self::from_json(text, lats, lons, 0)
    }
}

/// An answer in Open-Meteo's shape: the same wind at every place, one
/// `(model id, [(speed, from, gust)])` per model; a model says nothing for
/// the hours it lacks.
#[cfg(test)]
pub(crate) fn answer(places: usize, hours: usize, models: &[(&str, Vec<(f32, f32, Option<f32>)>)]) -> String {
    let mut h = serde_json::Map::new();
    h.insert("time".into(), (0..hours).map(|t| t as i64 * 3600).collect::<Vec<_>>().into());
    for (id, winds) in models {
        let column = |pick: &dyn Fn(&(f32, f32, Option<f32>)) -> Option<f32>| -> serde_json::Value {
            (0..hours).map(|t| winds.get(t).and_then(pick)).collect::<Vec<_>>().into()
        };
        h.insert(format!("wind_speed_10m_{id}"), column(&|w| Some(w.0)));
        h.insert(format!("wind_direction_10m_{id}"), column(&|w| Some(w.1)));
        h.insert(format!("wind_gusts_10m_{id}"), column(&|w| w.2));
    }
    serde_json::Value::from(vec![serde_json::json!({ "hourly": h }); places]).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: ([f64; 2], [f64; 2]) = ([56.0, 57.0], [11.0, 12.0]);

    #[test]
    fn the_request_names_every_place_every_model_and_the_sea() {
        let u = url(&[55.0, 56.0], &[10.0, 11.0], 25);
        assert!(u.contains("latitude=55.000,55.000,56.000,56.000&longitude=10.000,11.000,10.000,11.000"), "{u}");
        assert!(u.contains("cell_selection=sea") && u.contains("wind_speed_unit=kn"), "{u}");
        // 25 hours from late tonight end the day after tomorrow.
        assert!(u.contains("forecast_days=3"), "{u}");
        assert!(MODELS.iter().all(|(id, _)| u.contains(id)), "{u}");
    }

    /// Three models, 10, 12 and 30 kn: the plan is made on 12, not on the
    /// 17 they average. From 350°, 0° and 10° the wind is from north. The
    /// one that gives no gusts has no say in them: the median of 15 and 35.
    #[test]
    fn the_plan_is_made_on_the_middle_model() {
        let text = answer(4, 2, &[
            ("ecmwf_ifs025", vec![(10.0, 350.0, Some(15.0)); 2]),
            ("icon_seamless", vec![(12.0, 0.0, None); 2]),
            ("gfs_seamless", vec![(30.0, 10.0, Some(35.0)); 2]),
        ]);
        let e = Ensemble::for_test(&text, &AT.0, &AT.1).unwrap();
        let (from, kt) = e.plan.sample(56.5, 11.5, 0).unwrap();
        assert!((kt - 12.0).abs() < 0.01, "{kt}");
        assert!(from.min(360.0 - from) < 0.1, "{from}");
        assert!((e.plan.gust_kt(56.5, 11.5, 0).unwrap() - 25.0).abs() < 0.01);
        assert_eq!(e.members.iter().map(|m| m.0).collect::<Vec<_>>(), ["ECMWF", "ICON", "GFS"]);
        let (from, kt) = e.members[2].1.sample(56.5, 11.5, 0).unwrap();
        assert!((kt - 30.0).abs() < 0.01 && (from - 10.0).abs() < 0.01, "{from} {kt}");
        assert_eq!(e.members[1].1.gust_kt(56.5, 11.5, 0), None);
        assert_eq!(e.plan.label, "Open-Meteo, median of ECMWF, ICON, GFS");
    }

    /// The best local model leads for two days, all of the passage at once;
    /// where it gives no gust the others' stands.
    #[test]
    fn the_plan_follows_the_best_local_model_for_two_days() {
        let text = answer(4, 60, &[
            ("ecmwf_ifs025", vec![(10.0, 0.0, Some(15.0)); 60]),
            ("metno_nordic", vec![(20.0, 90.0, None); 60]),
            ("best_match", vec![(20.0, 90.0, None); 60]),
        ]);
        let e = Ensemble::for_test(&text, &AT.0, &AT.1).unwrap();
        let at = |h: i64| e.plan.sample(56.5, 11.5, h * 3_600_000).unwrap();
        for h in [0, 48] {
            assert!((at(h).0 - 90.0).abs() < 0.01 && (at(h).1 - 20.0).abs() < 0.01, "{:?}", at(h));
        }
        assert!((at(49).0 - 45.0).abs() < 0.01 && (at(49).1 - 15.0).abs() < 0.01, "{:?}", at(49));
        assert!((e.plan.gust_kt(56.5, 11.5, 0).unwrap() - 15.0).abs() < 0.01);
        assert_eq!(e.plan.label, "Open-Meteo, MET Norway for two days, then the median of ECMWF, MET Norway");
        assert_eq!(e.members.len(), 2);
    }

    /// A model that stops early counts as far as it goes, and one that
    /// misses a corner of the passage not at all.
    #[test]
    fn a_model_counts_only_where_and_while_it_answers() {
        let text = answer(4, 3, &[
            ("ecmwf_ifs025", vec![(10.0, 0.0, None); 3]),
            ("meteofrance_seamless", vec![(20.0, 0.0, None)]),
            ("dmi_harmonie_arome_europe", vec![(40.0, 0.0, None); 3]),
        ]);
        let mut v: serde_json::Value = serde_json::from_str(&text).unwrap();
        v[3]["hourly"]["wind_speed_10m_dmi_harmonie_arome_europe"] = serde_json::json!([null, null, null]);
        let e = Ensemble::for_test(&v.to_string(), &AT.0, &AT.1).unwrap();
        let kt = |t: i64| e.plan.sample(56.5, 11.5, t * 3_600_000).unwrap().1;
        assert!((kt(0) - 15.0).abs() < 0.01 && (kt(1) - 10.0).abs() < 0.01, "{} {}", kt(0), kt(1));
        assert_eq!(e.members.iter().map(|m| m.0).collect::<Vec<_>>(), ["ECMWF", "Météo-France"]);
        assert_eq!(e.members[1].1.valid_span(), Some((0, 0)));
    }

    #[test]
    fn a_refusal_or_an_empty_answer_is_an_error_not_a_calm() {
        // The service's own words, 22 December 2026.
        let refused = r#"{"error":true,"reason":"Daily API request limit exceeded. Please try again tomorrow."}"#;
        let why = Ensemble::for_test(refused, &AT.0, &AT.1).err().unwrap();
        assert!(why.starts_with("Daily API request limit exceeded"), "{why}");
        for text in ["", "[]", &answer(3, 2, &[("ecmwf_ifs025", vec![(9.0, 0.0, None); 2])]), &answer(4, 2, &[])] {
            assert!(Ensemble::for_test(text, &AT.0, &AT.1).is_err(), "{text}");
        }
    }
}
