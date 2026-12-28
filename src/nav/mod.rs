//! Waypoints, routes and — in later milestones — the router that writes them.
//!
//! The layering, and where each milestone of the routing spec lands:
//!
//! - [`model`] — the §4 data model: waypoints, routes, derived legs (M1)
//! - [`gpx`] — GPX 1.1 interchange, lossless through other plotters (M1)
//! - [`store`] — a directory of GPX files that *is* the store (M1)
//! - [`follow`] — XTE, bearings, arrival advance: the active-route logic (M2)
//! - [`autoroute`] — the land-avoiding grid router; owns confined waters (M3)
//! - [`polar`] — the boat's performance and its VMG tables (M4)
//! - [`isochrone`] — the minimum-time sailing router, offshore (M4)
//! - [`grib`] — forecast wind: download, decode, interpolate U/V (M5)
//! - [`wxroute`] — the weather-routing job: forecast + polar + charts (M5)
//! - [`angles`] — BAM u16 angles, where wraparound bugs go to die
//!
//! Steering data leaves Manx over **Signal K only** — Den's call, no NMEA
//! double work. The route resources side lives in `signalk::resources`.
//!
//! Nothing in here draws. The chart rendering of routes is a separate task
//! that consumes this data model, which is exactly how the spec scopes it.

pub mod alarms;
pub mod angles;
pub mod autoroute;
pub mod currents;
pub mod ensemble;
pub mod follow;
pub mod gpx;
pub mod grib;
pub mod isochrone;
pub mod logbook;
pub mod orc;
pub mod places;
pub mod pointfx;
pub mod polar;
pub mod sun;
pub mod watch;
pub mod water;
pub mod wxroute;
pub mod model;
pub mod store;

pub use model::{Comfort, Leg, LegKind, LegPlan, Route, RouteProvenance, RoutingConfig, Waypoint, WaypointSet, CREW_POLAR};
pub use follow::{FollowConfig, Following, Guidance, Steady};
pub use store::RouteStore;

/// Why a download failed, for the crew: what it means at sea, not what the
/// library calls it.
pub fn net_error(e: &ureq::Error) -> String {
    match e {
        ureq::Error::StatusCode(429) => "the service is busy, try again in a few minutes".into(),
        ureq::Error::StatusCode(500..=599) => "the service is out of order just now, try again later".into(),
        ureq::Error::HostNotFound | ureq::Error::ConnectionFailed | ureq::Error::Timeout(_) | ureq::Error::Io(_) => {
            "no answer, check the internet connection".into()
        }
        other => other.to_string(),
    }
}

/// An answer from Open-Meteo. A refusal comes with its reason in the body,
/// and that is what is said; without one, what the status means.
pub(crate) fn get_text(agent: &ureq::Agent, url: &str) -> Result<String, String> {
    let mut answer = agent
        .get(url)
        .config()
        .http_status_as_error(false)
        .build()
        .call()
        .map_err(|e| net_error(&e))?;
    let status = answer.status();
    let text = answer.body_mut().read_to_string().map_err(|e| net_error(&e));
    if status.is_success() {
        return text;
    }
    let reason = text.ok().and_then(|t| {
        let answer: serde_json::Value = serde_json::from_str(&t).ok()?;
        Some(answer.get("reason")?.as_str()?.trim_end_matches('.').to_string())
    });
    Err(reason.unwrap_or_else(|| net_error(&ureq::Error::StatusCode(status.as_u16()))))
}

#[cfg(test)]
mod net_error_tests {
    /// The service says why it refuses; that is worth more than "400".
    #[test]
    fn a_refusal_is_told_in_the_services_own_words() {
        use std::io::{Read, Write};
        let ask = |status: &str, body: &str| {
            let answer = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/", server.local_addr().unwrap());
            let serve = std::thread::spawn(move || {
                let (mut s, _) = server.accept().unwrap();
                let _ = s.read(&mut [0; 2048]);
                s.write_all(answer.as_bytes()).unwrap();
            });
            let agent: ureq::Agent = ureq::Agent::config_builder().proxy(None).build().into();
            let got = super::get_text(&agent, &url);
            serve.join().unwrap();
            got
        };
        let no = r#"{"error":true,"reason":"Too many places at once"}"#;
        assert_eq!(ask("400 Bad", no).unwrap_err(), "Too many places at once");
        assert!(ask("503 No", "no").unwrap_err().contains("out of order"));
        assert_eq!(ask("200 OK", "hi").unwrap(), "hi");
    }

    /// RFC 6585: 429 is too many requests; RFC 9110: 5xx is the server's fault.
    #[test]
    fn a_failed_download_is_told_in_plain_words() {
        let says = |e| super::net_error(&e);
        assert!(says(ureq::Error::StatusCode(429)).contains("busy"));
        assert!(says(ureq::Error::StatusCode(503)).contains("out of order"));
        assert!(says(ureq::Error::HostNotFound).contains("internet connection"));
        assert!(says(ureq::Error::StatusCode(404)).contains("404"), "the rest keeps its own words");
    }
}
