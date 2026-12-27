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
pub use follow::{FollowConfig, Following, Guidance};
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

#[cfg(test)]
mod net_error_tests {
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
