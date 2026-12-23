//! Finding a place by name: marinas, harbours, towns, islands and bays, the
//! world over. The names are OpenStreetMap's, asked of Photon
//! (<https://photon.komoot.io>), which needs no key. It needs the internet.

use crate::geo::LatLon;

const ENDPOINT: &str = "https://photon.komoot.io/api/";

/// What a sailor looks for. Without this the first answers for a harbour
/// are its bus stops.
const KINDS: [&str; 6] =
    ["place", "leisure:marina", "landuse:harbour", "harbour", "natural:bay", "natural:cape"];

#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    pub name: String,
    /// What and where: "marina · Provincetown, Massachusetts, United States".
    pub about: String,
    pub at: LatLon,
}

/// Look a name up, places near `near` first. Blocking; run it on a worker.
pub fn search(query: &str, near: LatLon) -> Result<Vec<Place>, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(20)))
        .build()
        .into();
    let mut ask = agent
        .get(ENDPOINT)
        .query("q", query.trim())
        .query("limit", "15")
        .query("lang", "en")
        // To the degree: enough to put the right Newport first, and no more
        // than that of where the boat is.
        .query("lat", format!("{:.0}", near.lat))
        .query("lon", format!("{:.0}", near.lon))
        .query("zoom", "8");
    for kind in KINDS {
        ask = ask.query("osm_tag", kind);
    }
    let text = ask
        .call()
        .and_then(|mut r| r.body_mut().read_to_string())
        .map_err(|e| format!("The place search needs the internet, and did not answer ({e})"))?;
    parse(&text)
}

fn parse(text: &str) -> Result<Vec<Place>, String> {
    let json: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("The place search answered nonsense ({e})"))?;
    let found = json["features"].as_array().ok_or("The place search answered without places")?;
    Ok(found.iter().filter_map(place).collect())
}

fn place(feature: &serde_json::Value) -> Option<Place> {
    let p = &feature["properties"];
    let name = p["name"].as_str()?.to_string();
    let kind = match (p["osm_key"].as_str()?, p["osm_value"].as_str()?) {
        (_, "house" | "square" | "plot" | "farm") => return None,
        ("harbour", _) => "harbour".to_string(),
        (_, value) => value.replace('_', " "),
    };
    let mut parts: Vec<&str> = Vec::new();
    for key in ["city", "state", "country"] {
        if let Some(part) = p[key].as_str().filter(|s| *s != name && !parts.contains(s)) {
            parts.push(part);
        }
    }
    let about = if parts.is_empty() { kind } else { format!("{kind} · {}", parts.join(", ")) };
    // GeoJSON: longitude first.
    let at = &feature["geometry"]["coordinates"];
    let (lon, lat) = (at[0].as_f64()?, at[1].as_f64()?);
    (lat.abs() <= 85.0 && lon.abs() <= 180.0).then(|| Place { name, about, at: LatLon::new(lat, lon) })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Photon's own answer for "Provincetown", shortened, with a house as it
    /// lists them and a place without a name.
    const ANSWER: &str = r#"{"type":"FeatureCollection","features":[
        {"type":"Feature","properties":{"osm_key":"place","osm_value":"town","type":"city","name":"Provincetown",
         "county":"Barnstable","state":"Massachusetts","country":"United States"},
         "geometry":{"type":"Point","coordinates":[-70.1858639,42.0525612]}},
        {"type":"Feature","properties":{"osm_key":"leisure","osm_value":"marina","type":"house","housenumber":"9",
         "name":"Provincetown Marina","street":"Ryder Street Extension","city":"Provincetown","state":"Massachusetts",
         "country":"United States"},"geometry":{"type":"Point","coordinates":[-70.1821806,42.0484644]}},
        {"type":"Feature","properties":{"osm_key":"place","osm_value":"house","name":"No. 9"},
         "geometry":{"type":"Point","coordinates":[-70.18,42.04]}},
        {"type":"Feature","properties":{"osm_key":"leisure","osm_value":"marina"},
         "geometry":{"type":"Point","coordinates":[-70.18,42.04]}}]}"#;

    #[test]
    fn towns_and_marinas_are_read_with_what_and_where_they_are() {
        assert_eq!(
            parse(ANSWER).unwrap(),
            [
                Place {
                    name: "Provincetown".into(),
                    about: "town · Massachusetts, United States".into(),
                    at: LatLon::new(42.0525612, -70.1858639),
                },
                Place {
                    name: "Provincetown Marina".into(),
                    about: "marina · Provincetown, Massachusetts, United States".into(),
                    at: LatLon::new(42.0484644, -70.1821806),
                },
            ]
        );
    }

    #[test]
    fn nothing_found_is_an_empty_list_and_a_broken_answer_an_error() {
        assert_eq!(parse(r#"{"features":[]}"#), Ok(vec![]));
        assert!(parse("<html>").is_err());
        assert!(parse(r#"{"message":"busy"}"#).is_err());
    }
}
