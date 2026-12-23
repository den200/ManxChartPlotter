//! Finding a place by name, offline: the names are the charts' own.
//!
//! Every named object of every chart in the folder is searchable — marinas,
//! harbours, towns, islands, bays, lights, buoys. The charts are read once,
//! when the search is first opened, and only the names are kept, in memory:
//! nothing out of an o-charts cell may be written to disk.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use crate::geo::{self, LatLon, METRES_PER_NM};
use crate::senc::{s57_code_to_acronym, AttributeValue, ChartCatalog, ChartData, ChartInfo, Feature};
use crate::senc::s57_names::{attribute_value_name, object_class_name};

/// The most places a search answers with.
const SHOWN: usize = 30;

#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    pub name: String,
    /// What it is: "Built-up area", "yacht harbour/marina".
    pub kind: String,
    pub at: LatLon,
    /// Its names as they are searched: folded, the local and the
    /// international one, a line each.
    key: String,
    rank: u8,
}

/// Every place named on the charts read so far.
#[derive(Default)]
pub struct PlaceNames {
    places: Vec<Place>,
    by_name: HashMap<String, Vec<usize>>,
}

impl PlaceNames {
    /// Take in the names of one more chart. The same place is on several
    /// charts, and a light and its buoy have one name between them: the
    /// first of a name in the neighbourhood stands for all.
    pub fn add(&mut self, places: Vec<Place>) {
        for place in places {
            let same = self.by_name.entry(place.key.clone()).or_default();
            let reach_nm = |other: &Place| match (other.rank, place.rank) {
                (2, 2) => 2.0,
                // Capes, bays and islands are drawn in pieces, chart by chart.
                (1, 1) => 50.0,
                _ => 10.0,
            };
            let known = same.iter().copied().find(|&i| {
                let other = &self.places[i];
                geo::distance_m(other.at, place.at) <= reach_nm(other) * METRES_PER_NM
            });
            match known {
                Some(i) if self.places[i].rank <= place.rank => {}
                Some(i) => self.places[i] = place,
                None => {
                    same.push(self.places.len());
                    self.places.push(place);
                }
            }
        }
    }

    /// The places whose name holds every word of `query`: the name itself
    /// first, then names beginning with it, then its words beginning words,
    /// then the rest; harbours and towns before other things, and the
    /// nearest to `near` before those further off.
    pub fn find(&self, query: &str, near: LatLon) -> Vec<Place> {
        let query = fold(query);
        let words: Vec<&str> = query.split_whitespace().collect();
        if words.is_empty() {
            return Vec::new();
        }
        let whole = words.join(" ");
        let score = |name: &str| -> Option<u8> {
            if !words.iter().all(|w| name.contains(w)) {
                None
            } else if name == whole {
                Some(0)
            } else if name.starts_with(&whole) {
                Some(1)
            } else if words.iter().all(|w| name.split(' ').any(|n| n.starts_with(w))) {
                Some(2)
            } else {
                Some(3)
            }
        };
        let mut hits: Vec<(u8, u8, f64, &Place)> = self
            .places
            .iter()
            .filter_map(|p| {
                let best = p.key.lines().filter_map(score).min()?;
                Some((best, p.rank, geo::distance_m(near, p.at), p))
            })
            .collect();
        hits.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)).then(a.2.total_cmp(&b.2)));
        hits.into_iter().take(SHOWN).map(|h| h.3.clone()).collect()
    }
}

/// Read the names off every chart in the folder, the most detailed first,
/// handing over each chart's with how many are done of how many. Blocking;
/// run it on a worker. `stop` ends it early.
pub fn read_charts(
    chart_dir: &Path,
    stop: &AtomicBool,
    mut each: impl FnMut(Vec<Place>, usize, usize),
) -> Result<(), String> {
    use crate::tiles::builder::{ChartCache, CoverageCache, TileBuilder};

    let mut keys = crate::decrypt::KeyStore::new();
    let _ = keys.load_keylists_in_dir(chart_dir);
    let mut decryptor = crate::cache::CachedDecryptor::open("license");
    let catalog =
        ChartCatalog::from_chart_folder(chart_dir, &keys, &mut decryptor).map_err(|e| e.to_string())?;
    let mut charts: Vec<&ChartInfo> = catalog.charts.iter().collect();
    charts.sort_by_key(|c| c.native_scale);

    let chart_cache: ChartCache = Mutex::new(HashMap::new());
    let coverage_cache: CoverageCache = Mutex::new(HashMap::new());
    let decryptor = Mutex::new(decryptor);
    let builder = TileBuilder::with_cache(&catalog, &keys, &decryptor, &chart_cache, &coverage_cache);
    for (i, info) in charts.iter().enumerate() {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        let places = match builder.load_chart(info) {
            Ok(chart) => names_on(&chart, info),
            Err(e) => {
                log::warn!("place names: skipping {}: {e}", info.name);
                Vec::new()
            }
        };
        // One chart in memory at a time: a folder holds hundreds.
        chart_cache.lock().expect("no other thread has it").clear();
        each(places, i + 1, charts.len());
    }
    Ok(())
}

pub(crate) fn names_on(chart: &ChartData, info: &ChartInfo) -> Vec<Place> {
    chart.features.iter().filter_map(|f| place(f, chart, info)).collect()
}

fn place(feature: &Feature, chart: &ChartData, info: &ChartInfo) -> Option<Place> {
    let text = |attribute: &str| match feature.attributes.get(attribute) {
        Some(AttributeValue::String(s)) => Some(s.trim()).filter(|s| !s.is_empty()),
        _ => None,
    };
    let (local, international) = (text("NOBJNM"), text("OBJNAM"));
    // The local name, as the chart prints it, unless the interface's font
    // has no letters for it.
    let name = local
        .filter(|n| international.is_none() || n.chars().all(|c| c < '\u{250}'))
        .or(international)?;
    let class = s57_code_to_acronym(feature.type_code);
    let rank = rank(class)?;
    let mut key = fold(name);
    for other in [local, international].into_iter().flatten().map(fold).filter(|o| *o != fold(name)) {
        key = format!("{key}\n{other}");
    }
    let harbour = (class == "HRBFAC").then(|| category(feature, "CATHAF")).flatten();
    Some(Place {
        name: name.to_string(),
        kind: harbour.or(object_class_name(class)).unwrap_or(class).to_string(),
        at: position(feature, chart, info)?,
        key,
        rank,
    })
}

/// The first category a list attribute gives, in words.
fn category(feature: &Feature, attribute: &str) -> Option<&'static str> {
    let first = match feature.attributes.get(attribute)? {
        AttributeValue::Integer(v) => u32::try_from(*v).ok()?,
        AttributeValue::String(s) => s.split(',').next()?.trim().parse().ok()?,
        AttributeValue::Float(_) => return None,
    };
    attribute_value_name(attribute, first)
}

/// Harbours and towns, then waters, land and berths, then everything else
/// with a name; not the cell's description of itself.
fn rank(class: &str) -> Option<u8> {
    match class {
        c if c.starts_with("M_") || c.starts_with("C_") || c.starts_with('$') => None,
        "SMCFAC" | "HRBFAC" | "HRBARE" | "BUAARE" => Some(0),
        "ACHARE" | "ACHBRT" | "BERTHS" | "MORFAC" | "LNDARE" | "LNDRGN" | "SEAARE" | "RIVERS" | "LAKARE"
        | "CANALS" | "LOKBSN" | "BRIDGE" => Some(1),
        _ => Some(2),
    }
}

/// Where a place is: the point, the middle of the line, or inside the area,
/// in the middle of its largest triangle.
fn position(feature: &Feature, chart: &ChartData, info: &ChartInfo) -> Option<LatLon> {
    if let Some(p) = &feature.point_geometry {
        return Some(LatLon::new(p.x, p.y));
    }
    let latlon = |x: f64, y: f64| {
        let (lat, lon) = crate::tiles::mercator_to_latlon(x, y);
        LatLon::new(lat, lon)
    };
    if let Some(line) = &feature.line_geometry {
        let ring = line.resolve(&chart.edge_table).into_iter().max_by_key(|r| r.len())?;
        let v = ring.get(ring.len() / 2)?;
        let (x, y) = crate::tiles::sm_to_global(v[0], v[1], info.ref_lat, info.ref_lon);
        return Some(latlon(x, y));
    }
    let mut largest = (0.0, None);
    feature.area_geometry.as_ref()?.for_each_triangle_global(info.ref_lat, info.ref_lon, |[a, b, c]| {
        let size = ((b[0] - a[0]) * (c[1] - a[1]) - (c[0] - a[0]) * (b[1] - a[1])).abs();
        if size > largest.0 {
            largest = (size, Some([(a[0] + b[0] + c[0]) / 3.0, (a[1] + b[1] + c[1]) / 3.0]));
        }
    });
    largest.1.map(|[x, y]| latlon(x, y))
}

/// A name as it is compared: small letters without accents, and the ways
/// Nordic and German letters are written without them made one, so that
/// "Århus", "Aarhus" and "arhus" all find the same town.
fn fold(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.to_lowercase().chars() {
        match c {
            'à'..='æ' | 'ā' | 'ă' | 'ą' => out.push('a'),
            'ç' | 'ć' | 'č' => out.push('c'),
            'ď' | 'đ' | 'ð' => out.push('d'),
            'è'..='ë' | 'ē' | 'ė' | 'ę' | 'ě' => out.push('e'),
            'ğ' | 'ģ' => out.push('g'),
            'ì'..='ï' | 'ī' | 'į' | 'ı' => out.push('i'),
            'ķ' => out.push('k'),
            'ł' | 'ļ' | 'ľ' => out.push('l'),
            'ñ' | 'ń' | 'ņ' | 'ň' => out.push('n'),
            'ò'..='ö' | 'ø' | 'ō' | 'ő' | 'œ' => out.push('o'),
            'ř' | 'ŕ' => out.push('r'),
            'ś' | 'ş' | 'š' | 'ș' => out.push('s'),
            'ß' => out.push_str("ss"),
            'ť' | 'ţ' | 'ț' => out.push('t'),
            'ù'..='ü' | 'ū' | 'ů' | 'ű' | 'ų' => out.push('u'),
            'ý' | 'ÿ' => out.push('y'),
            'ź' | 'ż' | 'ž' => out.push('z'),
            // "St. Peter's" is typed "st peters".
            '\'' | '’' | '.' => {}
            c if c.is_alphanumeric() => out.push(c),
            _ => out.push(' '),
        }
    }
    let out = out.replace("aa", "a").replace("ae", "a").replace("oe", "o").replace("ue", "u");
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(name: &str, class: &str, lat: f64, lon: f64) -> Place {
        Place {
            name: name.into(),
            kind: class.into(),
            at: LatLon::new(lat, lon),
            key: fold(name),
            rank: rank(class).unwrap(),
        }
    }

    fn found(names: &PlaceNames, query: &str) -> Vec<String> {
        names.find(query, LatLon::new(56.0, 11.0)).into_iter().map(|p| p.name).collect()
    }

    #[test]
    fn a_name_is_found_however_its_letters_are_typed() {
        let mut names = PlaceNames::default();
        names.add(vec![
            named("Århus", "BUAARE", 56.15, 10.2),
            named("Nivå Havn", "SMCFAC", 55.94, 12.53),
            named("Rødvig", "BUAARE", 55.25, 12.38),
            named("St. Peter's Port", "HRBFAC", 49.45, -2.53),
        ]);
        for q in ["Århus", "aarhus", "ARHUS", "århu"] {
            assert_eq!(found(&names, q), ["Århus"], "{q}");
        }
        assert_eq!(found(&names, "niva havn"), ["Nivå Havn"]);
        assert_eq!(found(&names, "havn niv"), ["Nivå Havn"], "in any order");
        assert_eq!(found(&names, "roedvig"), ["Rødvig"]);
        assert_eq!(found(&names, "st peters"), ["St. Peter's Port"]);
        assert!(found(&names, " ").is_empty());
        assert!(found(&names, "skagen").is_empty());
    }

    #[test]
    fn the_name_itself_comes_first_then_harbours_then_the_nearest() {
        let mut names = PlaceNames::default();
        names.add(vec![
            named("Old Newport Light", "LIGHTS", 56.0, 11.0),
            named("Newport Buoy", "BOYLAT", 56.0, 11.0),
            named("Newport Marina", "SMCFAC", 50.0, 1.0),
            named("Newport", "BUAARE", 41.5, -71.3),
            named("Newport", "BUAARE", 55.0, 11.0),
        ]);
        let hits = names.find("newport", LatLon::new(56.0, 11.0));
        let hits: Vec<(&str, f64)> = hits.iter().map(|p| (p.name.as_str(), p.at.lat)).collect();
        assert_eq!(
            hits,
            [("Newport", 55.0), ("Newport", 41.5), ("Newport Marina", 50.0), ("Newport Buoy", 56.0), ("Old Newport Light", 56.0)]
        );
    }

    #[test]
    fn a_place_on_several_charts_is_listed_once_as_the_harbour_it_is() {
        let mut names = PlaceNames::default();
        names.add(vec![named("Skagen", "LIGHTS", 57.72, 10.59)]);
        names.add(vec![named("Skagen", "HRBFAC", 57.72, 10.58), named("Skagen", "BUAARE", 57.73, 10.58)]);
        let hits = names.find("skagen", LatLon::new(56.0, 11.0));
        assert_eq!(hits.iter().map(|p| p.kind.as_str()).collect::<Vec<_>>(), ["HRBFAC"]);
        // Cape Cod is some 60 NM round the arm, and one cape; two bays of
        // one name on two coasts are two.
        names.add(vec![named("Cape Cod", "LNDRGN", 41.7, -70.3), named("Cape Cod", "LNDARE", 42.05, -70.1)]);
        names.add(vec![named("Mill Bay", "SEAARE", 50.4, -4.2), named("Mill Bay", "SEAARE", 54.8, -5.8)]);
        assert_eq!(found(&names, "cape cod").len(), 1);
        assert_eq!(found(&names, "mill bay").len(), 2);
    }

    /// NOAA's own cell: its sea, its fairway and its buoy, each inside it.
    #[test]
    fn names_are_read_off_a_chart() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/s57/US4MA1BD.000");
        let cell = crate::s57::cell::Cell::open(Path::new(path)).unwrap();
        let bytes = crate::s57::senc_encode::encode(&cell);
        let header = crate::senc::SencReader::parse_header_only(&bytes).unwrap();
        let info = ChartInfo::from_header(header, path.into()).unwrap();
        let places = names_on(&ChartData::parse(bytes).unwrap(), &info);
        let area = info.extent_wgs84;
        for p in &places {
            assert!(!p.name.is_empty());
            assert!(p.at.lat >= area.min_lat - 0.01 && p.at.lat <= area.max_lat + 0.01, "{p:?}");
            assert!(p.at.lon >= area.min_lon - 0.01 && p.at.lon <= area.max_lon + 0.01, "{p:?}");
        }
        // As they stand in the bytes of the cell itself.
        for name in ["North Atlantic Ocean", "Nantucket to Ambrose Safety Fairway", "Beacon Wind Lighted Research Buoy A"] {
            assert_eq!(places.iter().filter(|p| p.name == name).count(), 1, "{name}");
        }
    }
}
