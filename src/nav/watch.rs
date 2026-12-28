//! What is on watch, kept on disk: the man overboard mark, the anchor and the
//! route followed.
//!
//! A crash, a flat battery or Android closing the app must not lose the
//! mark on a person in the water, nor leave a boat at anchor unwatched. The
//! file is written when either changes and read when Manx starts.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::geo::LatLon;

/// A man overboard mark.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mob {
    /// Where the boat was, if there was a fix.
    pub at: Option<LatLon>,
    pub when: DateTime<Utc>,
    /// What the alarm says: when, where, and how good the fix was.
    pub message: String,
}

/// The anchor and the circle watched round it.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Anchor {
    pub at: LatLon,
    pub radius_m: f64,
}

/// The route being followed, and how far she has got.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Followed {
    pub route: uuid::Uuid,
    /// The leg she is on and the waypoint at its end; none before she has
    /// reached the route's first.
    pub on: Option<(usize, uuid::Uuid)>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Watch {
    pub mob: Option<Mob>,
    pub anchor: Option<Anchor>,
    #[serde(default)]
    pub followed: Option<Followed>,
}

/// After a restart the boat's data takes a while to arrive; on a Pi that
/// also runs the Signal K server, the best part of a minute. Until then a
/// missing fix is not yet something to wake the crew for.
pub const SETTLING: Duration = Duration::from_secs(60);

pub fn path() -> Option<PathBuf> {
    Some(crate::paths::config_dir()?.join("watch.json"))
}

impl Watch {
    /// What was on watch when Manx last ran: nothing if there is no file, an
    /// error if there is one that cannot be read.
    pub fn load(path: &Path) -> std::io::Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        crate::paths::write_whole(path, &serde_json::to_vec_pretty(self)?)
    }
}

/// How long the person has been in the water. `pressed` is when the button
/// was by [`crate::clock::since_boot`], if in this run of Manx; after a restart only the clock on the wall
/// can tell, and it says nothing while it is set earlier than the mark — a
/// Pi has no clock of its own and starts in the past.
pub fn in_the_water(mob: &Mob, pressed: Option<Duration>, now: DateTime<Utc>) -> Option<Duration> {
    match pressed {
        Some(pressed) => Some(crate::clock::since_boot().saturating_sub(pressed)),
        None => (now - mob.when).to_std().ok(),
    }
}

/// Whether a missing fix is only the boat's data not having arrived yet:
/// a watch taken up again at `restored`, no fresh fix since.
pub fn settling(restored: Option<Instant>, now: Instant, fix: Option<(LatLon, bool)>) -> bool {
    super::alarms::live(fix).is_none()
        && restored.is_some_and(|t| now.duration_since(t) < SETTLING)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mob() -> Mob {
        Mob {
            at: Some(LatLon::new(56.123456789, -11.987654321)),
            when: "2026-07-27T11:00:00Z".parse().unwrap(),
            message: "marked at 13:00:00".into(),
        }
    }

    #[test]
    fn what_is_on_watch_survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        // The folder is not there on a first start.
        let file = dir.path().join("manx/watch.json");
        assert_eq!(Watch::load(&file).unwrap(), Watch::default());

        let kept = Watch {
            mob: Some(mob()),
            anchor: Some(Anchor { at: LatLon::new(-36.8, 174.8), radius_m: 60.0 }),
            followed: Some(Followed { route: uuid::Uuid::from_u128(7), on: Some((2, uuid::Uuid::from_u128(9))) }),
        };
        kept.save(&file).unwrap();
        assert_eq!(Watch::load(&file).unwrap(), kept);

        // Cleared stays cleared, one without the other.
        Watch { mob: None, ..kept.clone() }.save(&file).unwrap();
        let back = Watch::load(&file).unwrap();
        assert_eq!((back.mob, back.anchor), (None, kept.anchor));
    }

    /// A damaged file is not "nothing on watch": somebody may be in the water.
    #[test]
    fn a_damaged_file_is_an_error_not_an_empty_watch() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("watch.json");
        for damaged in ["", "{\"mob\": {\"at\"", "[]x", "{\"anchor\": {\"at\": 7}}"] {
            std::fs::write(&file, damaged).unwrap();
            assert!(Watch::load(&file).is_err(), "{damaged:?}");
        }
    }

    #[test]
    fn the_time_in_the_water_goes_on_through_a_restart() {
        let later = |s| mob().when + chrono::Duration::seconds(s);
        assert_eq!(in_the_water(&mob(), None, later(754)), Some(Duration::from_secs(754)));
        // The clock is behind the mark: no time rather than a wrong one.
        assert_eq!(in_the_water(&mob(), None, later(-3600)), None);
        // Marked in this run, the wall clock being set changes nothing.
        let t = in_the_water(&mob(), Some(crate::clock::since_boot()), later(86_400)).unwrap();
        assert!(t < Duration::from_secs(5), "{t:?}");
    }

    #[test]
    fn a_watch_taken_up_again_waits_a_minute_for_the_boat() {
        let start = Instant::now();
        let at = LatLon::new(56.0, 11.0);
        let after = |s| start + Duration::from_secs(s);
        assert!(settling(Some(start), after(59), None));
        assert!(settling(Some(start), after(59), Some((at, false))));
        // The minute is up, or the fix is there, or it is not a restart.
        assert!(!settling(Some(start), after(60), None));
        assert!(!settling(Some(start), after(1), Some((at, true))));
        assert!(!settling(None, after(1), None));
    }
}
