//! What the boat is doing, as last heard.
//!
//! Every path the server sends is kept, whether Manx knows what it means or
//! not: an unrecognised path is still something a user may want on the bar,
//! and a plotter that silently discards half a boat's instruments is worse
//! than one that shows them raw.
//!
//! Each reading carries when it arrived. Stale data on a chart is dangerous in
//! a way that missing data is not — a heading frozen ten minutes ago still
//! looks like a heading — so age is recorded at the point of receipt and the
//! display is expected to say when a value has gone quiet.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use super::delta::{Delta, Value};

/// How long before a reading is treated as stale.
///
/// Position and heading update at least once a second on any real installation;
/// several seconds of silence means the sensor, the bus or the server has
/// stopped, and the number on screen is a memory rather than a measurement.
pub const STALE_AFTER: Duration = Duration::from_secs(5);

/// How long a reading of this kind stands. The weather and the tanks change
/// over hours, and their sensors report by the minute.
pub fn stale_after(path: &str) -> Duration {
    let slow = path.starts_with("tanks.")
        || path.starts_with("environment.")
            && ["temperature", "pressure", "humidity"].iter().any(|kind| path.to_ascii_lowercase().ends_with(kind));
    if slow { Duration::from_secs(300) } else { STALE_AFTER }
}

#[derive(Debug, Clone)]
pub struct Reading {
    pub value: Value,
    /// When it arrived here.
    pub at: Instant,
    /// How old it already was when it arrived, by the server's timestamp:
    /// a server replays its cache on every connect, and a value measured
    /// an hour ago does not become fresh by being sent again.
    pub late: Duration,
    /// Whether `late` came from a server timestamp (and so can be put right
    /// when the server's clock becomes better known).
    pub stamped: bool,
}

impl Reading {
    pub fn age(&self) -> Duration {
        self.at.elapsed() + self.late
    }
    pub fn is_stale(&self) -> bool {
        self.age() > STALE_AFTER
    }
    pub fn number(&self) -> Option<f64> {
        self.value.as_number()
    }
}

/// The vessel's current state, by path.
#[derive(Debug, Clone, Default)]
pub struct Vessel {
    /// Sorted, so the path list a user picks from does not reshuffle itself
    /// between frames as readings arrive.
    readings: BTreeMap<String, Reading>,
}

impl Vessel {
    pub fn apply(&mut self, delta: &Delta) {
        self.apply_aged(delta, Instant::now(), |_| Duration::ZERO);
    }

    /// As [`apply`](Self::apply), with the arrival time given and each
    /// value's age on arrival (`late`) worked out by the caller.
    pub fn apply_aged(
        &mut self,
        delta: &Delta,
        now: Instant,
        mut late: impl FnMut(&super::delta::Update) -> Duration,
    ) {
        for update in &delta.updates {
            let late = late(update);
            // "No position now" does not unsay where she was: the last one
            // is kept and grows old, so a ship already closing stays an
            // alarm and MOB marks the last place known.
            if update.path == "navigation.position"
                && matches!(update.value, Value::Null)
                && self.position().is_some()
            {
                continue;
            }
            // What a server only remembers does not take the place of a
            // newer measurement.
            if late > STALE_AFTER && self.get(&update.path).is_some_and(|held| held.age() < late) {
                continue;
            }
            self.readings.insert(
                update.path.clone(),
                Reading {
                    value: update.value.clone(),
                    at: now,
                    late,
                    stamped: update.sent.is_some(),
                },
            );
        }
    }

    /// Every timestamped reading turns out to be this much older than was
    /// thought when it arrived.
    /// Everything held is older than it was taken for: the computer slept.
    pub fn age_all(&mut self, by: Duration) {
        for reading in self.readings.values_mut() {
            reading.late += by;
        }
    }

    pub fn age_stamped(&mut self, by: Duration) {
        for reading in self.readings.values_mut().filter(|r| r.stamped) {
            reading.late += by;
        }
    }

    pub fn get(&self, path: &str) -> Option<&Reading> {
        self.readings.get(path)
    }

    pub fn number(&self, path: &str) -> Option<f64> {
        self.readings.get(path).and_then(Reading::number)
    }

    /// As [`number`](Self::number), but only while the reading is no older
    /// than `limit`.
    pub fn number_within(&self, path: &str, limit: Duration) -> Option<f64> {
        self.readings.get(path).filter(|r| r.age() <= limit).and_then(Reading::number)
    }

    /// A number that is a measurement, not a memory: `None` once stale. What
    /// anything that acts on our own boat's motion must ask for.
    pub fn live(&self, path: &str) -> Option<f64> {
        self.number_within(path, STALE_AFTER)
    }

    /// Our own heading while it is live — see [`live`](Self::live).
    pub fn heading_live(&self) -> Option<f64> {
        self.heading_within(STALE_AFTER)
    }

    /// A reading that is a string — a vessel's name, a GNSS fix type, a
    /// navigational state.
    pub fn text(&self, path: &str) -> Option<&str> {
        match self.readings.get(path).map(|r| &r.value) {
            Some(Value::Text(t)) => Some(t.as_str()),
            _ => None,
        }
    }

    /// Every path heard so far, in a stable order.
    pub fn paths(&self) -> impl Iterator<Item = &str> {
        self.readings.keys().map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.readings.len()
    }

    pub fn is_empty(&self) -> bool {
        self.readings.is_empty()
    }

    /// Where the boat is, if it has said.
    pub fn position(&self) -> Option<(f64, f64)> {
        match self.readings.get("navigation.position").map(|r| &r.value) {
            Some(Value::Position { lat, lon }) => Some((*lat, *lon)),
            _ => None,
        }
    }

    /// Which way it is pointing, in radians. True heading if the boat reports
    /// it, otherwise magnetic corrected by the reported variation (without
    /// one it is not known to within tens of degrees), otherwise
    /// course over ground — which is not the same thing but is better than an
    /// arrow that will not turn.
    pub fn heading_true(&self) -> Option<f64> {
        self.heading_within(Duration::MAX)
    }

    /// As [`heading_true`](Self::heading_true), from readings no older than
    /// `limit`: a compass that has died gives way to one that has not. The
    /// variation may be any age — it changes over miles, not seconds.
    pub fn heading_within(&self, limit: Duration) -> Option<f64> {
        self.compass_within(limit).or_else(|| self.number_within("navigation.courseOverGroundTrue", limit))
    }

    fn compass_within(&self, limit: Duration) -> Option<f64> {
        self.number_within("navigation.headingTrue", limit).or_else(|| {
            let magnetic = self.number_within("navigation.headingMagnetic", limit)?;
            Some(magnetic + self.number("navigation.magneticVariation")?)
        })
    }

    /// The true heading while a compass gives one.
    pub fn compass_live(&self) -> Option<f64> {
        self.compass_within(STALE_AFTER)
    }

    /// The server's clock is about to be judged afresh: what is held keeps
    /// the age it has.
    pub fn settle_ages(&mut self) {
        for reading in self.readings.values_mut() {
            reading.stamped = false;
        }
    }

    pub fn clear(&mut self) {
        self.readings.clear();
    }

    /// Take readings from another vessel, keeping whichever is newer.
    ///
    /// Used when readings were filed against the wrong vessel and have to be
    /// moved without losing what has arrived since.
    pub fn merge(&mut self, other: &Vessel) {
        for (path, reading) in &other.readings {
            match self.readings.get(path) {
                Some(mine) if mine.age() <= reading.age() => {}
                _ => {
                    self.readings.insert(path.clone(), reading.clone());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signalk::delta;

    fn apply(v: &mut Vessel, json: &str) {
        v.apply(&delta::parse(json).expect("a delta"));
    }

    #[test]
    fn readings_land_and_the_latest_wins() {
        let mut v = Vessel::default();
        apply(&mut v, r#"{"updates":[{"values":[
            {"path":"navigation.speedOverGround","value":3.42}]}]}"#);
        assert_eq!(v.number("navigation.speedOverGround"), Some(3.42));
        apply(&mut v, r#"{"updates":[{"values":[
            {"path":"navigation.speedOverGround","value":4.0}]}]}"#);
        assert_eq!(v.number("navigation.speedOverGround"), Some(4.0));
        assert_eq!(v.len(), 1);
    }

    #[test]
    fn unknown_paths_are_kept_because_someone_may_want_them() {
        let mut v = Vessel::default();
        apply(&mut v, r#"{"updates":[{"values":[
            {"path":"propulsion.port.coolantTemperature","value":355.0},
            {"path":"some.vendor.extension","value":"odd"}]}]}"#);
        assert_eq!(v.len(), 2);
        assert!(v.paths().any(|p| p == "some.vendor.extension"));
    }

    #[test]
    fn position_is_read_back_as_a_pair() {
        let mut v = Vessel::default();
        assert_eq!(v.position(), None);
        apply(&mut v, r#"{"updates":[{"values":[
            {"path":"navigation.position","value":{"latitude":55.68,"longitude":12.57}}]}]}"#);
        assert_eq!(v.position(), Some((55.68, 12.57)));
    }

    /// A GPS that says it has no fix, as null or as ITU-R M.1371's 91° 181°,
    /// leaves the last position to grow old: MOB and the collision watch
    /// still know where she was.
    #[test]
    fn a_lost_fix_leaves_the_last_position() {
        for none in ["null", r#"{"latitude":91,"longitude":181}"#] {
            let mut v = Vessel::default();
            let say = |v: &mut Vessel, at: &str| {
                apply(v, &format!(r#"{{"updates":[{{"values":[{{"path":"navigation.position","value":{at}}}]}}]}}"#));
            };
            say(&mut v, none);
            assert_eq!(v.position(), None, "never had one");
            say(&mut v, r#"{"latitude":55.68,"longitude":12.57}"#);
            let heard = v.get("navigation.position").unwrap().at;
            say(&mut v, none);
            assert_eq!(v.position(), Some((55.68, 12.57)));
            assert_eq!(v.get("navigation.position").unwrap().at, heard, "and is no newer for it");
        }
    }

    /// A true heading last heard a minute ago is not where she points now:
    /// the magnetic compass that still reports is, and then the course.
    #[test]
    fn a_dead_compass_gives_way_to_a_live_reading() {
        let mut v = Vessel::default();
        let send = |v: &mut Vessel, path: &str, value: f64, late: u64| {
            let d = delta::parse(&format!(r#"{{"updates":[{{"values":[{{"path":"{path}","value":{value}}}]}}]}}"#));
            v.apply_aged(&d.unwrap(), Instant::now(), |_| Duration::from_secs(late));
        };
        send(&mut v, "navigation.headingTrue", 1.0, 60);
        send(&mut v, "navigation.speedOverGround", 4.0, 60);
        assert_eq!((v.heading_live(), v.live("navigation.speedOverGround")), (None, None));
        send(&mut v, "navigation.courseOverGroundTrue", 2.0, 0);
        assert_eq!(v.heading_live(), Some(2.0));
        send(&mut v, "navigation.magneticVariation", 0.5, 60);
        send(&mut v, "navigation.headingMagnetic", 2.5, 0);
        assert_eq!(v.heading_live(), Some(3.0));
        // Another ship's, told every few minutes, is still her last word.
        assert_eq!(v.heading_true(), Some(1.0));
    }

    /// A server's memory of an hour ago does not overwrite what a sensor has
    /// just said, and each value keeps its own age whatever is skipped.
    #[test]
    fn an_old_value_does_not_replace_a_fresh_one() {
        let mut v = Vessel::default();
        apply(&mut v, r#"{"updates":[{"values":[{"path":"environment.depth.belowKeel","value":2.0},
            {"path":"navigation.position","value":{"latitude":55.0,"longitude":12.0}}]}]}"#);
        let d = delta::parse(r#"{"updates":[{"values":[{"path":"navigation.position","value":null},
            {"path":"environment.depth.belowKeel","value":9.0},
            {"path":"navigation.speedOverGround","value":3.0}]}]}"#).unwrap();
        let mut ages = [0, 3600, 1].into_iter().map(Duration::from_secs);
        v.apply_aged(&d, Instant::now(), |_| ages.next().unwrap());
        assert_eq!(v.live("environment.depth.belowKeel"), Some(2.0));
        assert_eq!(v.live("navigation.speedOverGround"), Some(3.0));
    }

    #[test]
    fn heading_falls_back_through_magnetic_to_course() {
        let mut v = Vessel::default();
        assert_eq!(v.heading_true(), None);

        // Course over ground is the last resort — not a heading, but it turns.
        apply(&mut v, r#"{"updates":[{"values":[
            {"path":"navigation.courseOverGroundTrue","value":1.0}]}]}"#);
        assert_eq!(v.heading_true(), Some(1.0));

        // Magnetic alone does not: in places the compass points tens of
        // degrees off true.
        apply(&mut v, r#"{"updates":[{"values":[
            {"path":"navigation.headingMagnetic","value":2.0}]}]}"#);
        assert_eq!(v.heading_true(), Some(1.0));

        // Magnetic plus variation beats it.
        apply(&mut v, r#"{"updates":[{"values":[
            {"path":"navigation.headingMagnetic","value":2.0},
            {"path":"navigation.magneticVariation","value":0.1}]}]}"#);
        assert_eq!(v.heading_true(), Some(2.1));

        // True beats everything.
        apply(&mut v, r#"{"updates":[{"values":[
            {"path":"navigation.headingTrue","value":3.0}]}]}"#);
        assert_eq!(v.heading_true(), Some(3.0));
    }

    /// A reading received `ago` in the past.
    fn reading_from(ago: Duration, value: f64) -> Reading {
        Reading {
            value: Value::Number(value),
            at: Instant::now()
                .checked_sub(ago)
                .expect("the clock reaches back far enough"),
            late: Duration::ZERO,
            stamped: false,
        }
    }

    #[test]
    fn a_fresh_reading_is_not_stale() {
        let mut v = Vessel::default();
        apply(&mut v, r#"{"updates":[{"values":[
            {"path":"navigation.headingTrue","value":3.0}]}]}"#);
        let r = v.get("navigation.headingTrue").expect("the reading");
        assert!(!r.is_stale());
        assert!(r.age() < STALE_AFTER);
    }

    /// The other half, without which `is_stale` could answer `false` for
    /// ever and the test above would still pass: a reading older than the
    /// limit is stale, one comfortably inside it is not.
    #[test]
    fn a_barometer_that_reports_by_the_minute_is_not_dead() {
        for path in ["environment.outside.pressure", "environment.water.temperature", "environment.inside.relativeHumidity", "tanks.fuel.0.currentLevel"] {
            assert!(stale_after(path) >= Duration::from_secs(120), "{path}");
        }
        for path in ["navigation.position", "environment.depth.belowKeel", "environment.wind.speedApparent", "propulsion.port.temperature"] {
            assert_eq!(stale_after(path), STALE_AFTER, "{path}");
        }
    }

    #[test]
    fn a_reading_that_has_gone_quiet_is_stale() {
        assert!(reading_from(STALE_AFTER + Duration::from_secs(1), 3.0).is_stale());
        assert!(reading_from(Duration::from_secs(60), 3.0).is_stale());
        assert!(!reading_from(STALE_AFTER - Duration::from_secs(1), 3.0).is_stale());
    }

    /// Merging moves readings filed against the wrong vessel without letting
    /// an older one overwrite what has arrived since.
    #[test]
    fn a_merge_keeps_whichever_reading_is_newer() {
        let mut own = Vessel::default();
        own.readings.insert(
            "navigation.speedOverGround".into(),
            reading_from(Duration::from_secs(1), 3.0),
        );
        own.readings.insert(
            "navigation.headingTrue".into(),
            reading_from(Duration::from_secs(30), 1.0),
        );

        let mut misfiled = Vessel::default();
        // Older than ours: must not win.
        misfiled.readings.insert(
            "navigation.speedOverGround".into(),
            reading_from(Duration::from_secs(20), 9.0),
        );
        // Newer than ours: must win.
        misfiled.readings.insert(
            "navigation.headingTrue".into(),
            reading_from(Duration::from_secs(2), 2.0),
        );
        // Not held at all: must arrive.
        misfiled.readings.insert(
            "environment.depth.belowKeel".into(),
            reading_from(Duration::from_secs(2), 4.5),
        );

        own.merge(&misfiled);
        assert_eq!(own.number("navigation.speedOverGround"), Some(3.0));
        assert_eq!(own.number("navigation.headingTrue"), Some(2.0));
        assert_eq!(own.number("environment.depth.belowKeel"), Some(4.5));
        assert_eq!(own.len(), 3);
    }

    #[test]
    fn a_null_or_a_string_is_not_a_number() {
        // A sensor that has gone quiet sends null; a path the boat fills with
        // text is not a reading either. Neither may surface as a number.
        let mut v = Vessel::default();
        apply(&mut v, r#"{"updates":[{"values":[
            {"path":"environment.depth.belowKeel","value":4.2}]}]}"#);
        apply(&mut v, r#"{"updates":[{"values":[
            {"path":"environment.depth.belowKeel","value":null},
            {"path":"navigation.state","value":"motoring"}]}]}"#);
        assert_eq!(v.number("environment.depth.belowKeel"), None, "the null replaced the old depth");
        assert_eq!(v.number("navigation.state"), None);
        assert_eq!(v.text("navigation.state"), Some("motoring"));
        assert_eq!(v.text("environment.depth.belowKeel"), None);
    }

    #[test]
    fn paths_come_back_sorted_so_the_picker_does_not_reshuffle() {
        let mut v = Vessel::default();
        apply(&mut v, r#"{"updates":[{"values":[
            {"path":"navigation.speedOverGround","value":1.0},
            {"path":"environment.depth.belowKeel","value":2.0},
            {"path":"navigation.headingTrue","value":3.0}]}]}"#);
        let paths: Vec<_> = v.paths().collect();
        assert_eq!(
            paths,
            vec![
                "environment.depth.belowKeel",
                "navigation.headingTrue",
                "navigation.speedOverGround"
            ]
        );
    }
}
