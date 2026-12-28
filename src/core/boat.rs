//! What the boat and the traffic are doing, the watch kept on them, and
//! the logbook.

use std::time::Instant;

use super::Core;



impl Core {
    /// The boat now, as one logbook sample: whatever it sends fresh.
    pub(crate) fn log_sample(&self) -> Option<crate::nav::logbook::Sample> {
        use crate::nav::logbook::{Field, Sample};
        let own = &self.fleet.own;
        let fresh = |path: &str| own.number_within(path, crate::signalk::state::stale_after(path));
        const KN: f64 = 3600.0 / 1852.0;
        let mut s = Sample::new(chrono::Utc::now().timestamp());
        if let Some((at, true)) = self.own_fix() {
            s.set(Field::Lat, Some(at.lat));
            s.set(Field::Lon, Some(at.lon));
        }
        s.set(Field::Sog, fresh("navigation.speedOverGround").map(|v| v * KN));
        s.set(Field::Cog, fresh("navigation.courseOverGroundTrue").map(f64::to_degrees));
        s.set(Field::Heading, own.compass_live().map(|h| h.to_degrees().rem_euclid(360.0)));
        s.set(Field::Stw, fresh("navigation.speedThroughWater").map(|v| v * KN));
        s.set(Field::Depth, self.depth_under_boat().map(|d| d.metres));
        s.set(Field::Aws, fresh("environment.wind.speedApparent").map(|v| v * KN));
        s.set(Field::Awa, fresh("environment.wind.angleApparent").map(f64::to_degrees));
        s.set(Field::Tws, fresh("environment.wind.speedTrue").map(|v| v * KN));
        s.set(Field::Twd, fresh("environment.wind.directionTrue").map(f64::to_degrees));
        s.set(Field::Baro, fresh("environment.outside.pressure").map(|v| v / 100.0));
        s.set(Field::WaterTemp, fresh("environment.water.temperature").map(|v| v - 273.15));
        // Nothing heard at all is not a sample.
        (s != Sample::new(s.t)).then_some(s)
    }

    /// A note in the logbook: today's stamped now with the position, a past
    /// day's at that day's last sample, without one.
    pub(crate) fn log_note(&mut self, day: Option<chrono::NaiveDate>, text: String) {
        use crate::nav::logbook::{self, Note};
        let note = match day {
            None => {
                // Where the boat is, not where she last was heard from.
                let at = crate::nav::alarms::live(self.own_fix());
                Note { t: chrono::Utc::now().timestamp(), lat: at.map(|p| p.lat), lon: at.map(|p| p.lon), text }
            }
            Some(d) => {
                let end = logbook::read_day(self.logbook.dir(), d).last().map(|s| s.t).unwrap_or_else(|| {
                    d.and_hms_opt(12, 0, 0)
                        .and_then(|t| t.and_local_timezone(chrono::Local).earliest())
                        .map(|t| t.timestamp())
                        .unwrap_or_default()
                });
                Note { t: end, lat: None, lon: None, text }
            }
        };
        let day = day.unwrap_or_else(|| logbook::day_of(note.t));
        match logbook::add_note(self.logbook.dir(), day, &note) {
            Ok(()) => self.log_state.message = None,
            Err(e) => self.log_state.message = Some(format!("Could not save the note: {e}")),
        }
        self.log_dirty = true;
    }

    /// Put the open day's track on the screen.
    pub(crate) fn log_fit(&mut self) {
        self.look = Some(self.log_samples.iter().filter_map(|s| s.position()).collect());
    }

    pub(crate) fn log_export(&mut self, day: chrono::NaiveDate, csv: bool) {
        use crate::nav::logbook;
        self.logbook.flush();
        let dir = self.logbook.dir().to_path_buf();
        let samples = logbook::read_day(&dir, day);
        let (text, ext) = if csv {
            (logbook::to_csv(&samples), "csv")
        } else {
            (logbook::to_gpx(day, &samples, &logbook::read_notes(&dir, day)), "gpx")
        };
        let mime = if csv { "text/csv" } else { "application/gpx+xml" };
        let name = format!("manx-log-{day}.{ext}");
        self.log_state.message =
            Some(crate::export::save(&name, mime, text.as_bytes()).unwrap_or_else(|e| e));
    }

    /// The logbook for the UI: the open day's track and notes on the chart,
    /// and the window's rows. The files are read only when the window opens
    /// or something changed; today's row is live.
    pub(crate) fn logbook_view(
        &mut self,
    ) -> (
        Vec<Vec<crate::geo::LatLon>>,
        Vec<(crate::geo::LatLon, String)>,
        crate::render::ui_logbook::LogbookState,
    ) {
        use crate::nav::logbook;
        use crate::render::ui_logbook::{DayDetail, DayRow};
        let view = self.views.logbook.clone();
        let dir = self.logbook.dir().to_path_buf();
        let today = self.logbook.day;
        let row = |day: chrono::NaiveDate, samples: &[logbook::Sample]| DayRow {
            day,
            summary: logbook::summarize(samples),
            notes: logbook::read_notes(&dir, day).len(),
            bytes: logbook::day_bytes(&dir, day),
        };
        // Closed, the rows are not read; the open day stays on the chart.
        if !view.open {
            self.log_dirty = true;
        } else if self.log_dirty {
            self.log_dirty = false;
            self.log_state.days = logbook::days(&dir)
                .into_iter()
                .map(|d| {
                    if Some(d) == today {
                        row(d, &self.logbook.today)
                    } else {
                        row(d, &logbook::read_day(&dir, d))
                    }
                })
                .collect();
            self.log_state.detail = view.selected.map(|d| DayDetail {
                row: if Some(d) == today { row(d, &self.logbook.today) } else { row(d, &self.log_samples) },
                notes: logbook::read_notes(&dir, d),
            });
        }
        // Today changes under the window: its numbers are summed afresh
        // (a few thousand samples at most).
        self.log_state.today = today.map(|d| DayRow {
            day: d,
            summary: logbook::summarize(&self.logbook.today),
            notes: 0,
            bytes: 0,
        });
        if let (Some(t), Some(first)) = (&self.log_state.today, self.log_state.days.first_mut()) {
            if first.day == t.day {
                first.summary = t.summary.clone();
            }
        }
        if let (Some(t), Some(detail)) = (&self.log_state.today, self.log_state.detail.as_mut()) {
            if detail.row.day == t.day {
                detail.row.summary = t.summary.clone();
                self.log_samples = self.logbook.today.clone();
            }
        }
        self.log_state.has_fix = self.own_fix().is_some_and(|(_, f)| f);

        let shown = view.show_on_chart && view.selected.is_some();
        let track = if shown {
            logbook::track(&self.log_samples)
        } else {
            Default::default()
        };
        let notes = if shown {
            self.log_state
                .detail
                .as_ref()
                .map(|d| {
                    d.notes.iter().filter_map(|n| Some((n.position()?, n.text.clone()))).collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        (track, notes, self.log_state.clone())
    }

    /// The boat's position and whether it is fresh.
    pub(crate) fn own_fix(&self) -> Option<(crate::geo::LatLon, bool)> {
        let (lat, lon) = self.fleet.own.position()?;
        let fresh = self
            .fleet
            .own
            .get("navigation.position")
            .is_some_and(|r| !r.is_stale());
        Some((crate::geo::LatLon::new(lat, lon), fresh))
    }

    /// Depth from the sounder: below the keel when the boat sends it or says
    /// how far under the transducer the keel is, else below the transducer.
    /// Stale readings are no reading.
    pub(crate) fn depth_under_boat(&self) -> Option<crate::nav::alarms::Depth> {
        use crate::nav::alarms::Depth;
        let own = &self.fleet.own;
        if let Some(metres) = own.live("environment.depth.belowKeel") {
            return Some(Depth { metres, below_keel: true });
        }
        let metres = own.live("environment.depth.belowTransducer")?;
        // The boat's own measure, told once.
        Some(match own.number("environment.depth.transducerToKeel") {
            Some(keel) => Depth { metres: metres - keel, below_keel: true },
            None => Depth { metres, below_keel: false },
        })
    }

    /// Man overboard: mark where the boat is now (the last known position if
    /// the fix is stale, nothing if there has never been one), ring, and
    /// keep the boat on screen.
    pub fn mark_mob(&mut self) {
        let fix = self.own_fix();
        let at = fix.map(|(at, _)| at);
        // The mark is only as good as the fix, and the crew must know.
        let old = match (fix, self.fleet.own.get("navigation.position")) {
            (Some((_, false)), Some(r)) => crate::nav::alarms::old_fix(r.age()),
            _ => String::new(),
        };
        let now = Instant::now();
        // A place once marked is not given up for one no better known.
        let kept = self.watch.mob.as_ref().filter(|m| m.at.is_some() && !matches!(fix, Some((_, true))));
        if let Some(mob) = kept {
            let message = mob.message.clone();
            self.alarms.set(crate::nav::alarms::AlarmKey::ManOverboard, None, now);
            self.alarms.set(crate::nav::alarms::AlarmKey::ManOverboard, Some(message), now);
            self.needs_redraw = true;
            return;
        }
        let clock = chrono::Local::now();
        let when = clock.format("%H:%M:%S");
        let message = match at {
            Some(p) => format!("marked at {when}, {}{old}", crate::geo::format_latlon(p.lat, p.lon)),
            None => format!("marked at {when} — no position fix"),
        };
        self.watch.mob = Some(crate::nav::watch::Mob { at, when: clock.into(), message: message.clone() });
        self.mob_pressed = Some(crate::clock::since_boot());
        // Marking again is a new man overboard: ring even if the last was
        // silenced.
        self.alarms.set(crate::nav::alarms::AlarmKey::ManOverboard, None, now);
        self.alarms.set(crate::nav::alarms::AlarmKey::ManOverboard, Some(message), now);
        if at.is_some() {
            self.views.instruments.follow = true;
            self.save_settings();
        }
        self.save_watch();
        self.needs_redraw = true;
    }

    /// Keep what is on watch, for the next start.
    pub(crate) fn save_watch(&mut self) {
        let Some(path) = crate::nav::watch::path() else { return };
        if let Err(e) = self.watch.save(&path) {
            log::warn!("could not save the watch to {}: {e}", path.display());
            self.trouble("The man overboard mark, anchor watch and followed route could not be saved for a restart", &e);
        }
    }

    /// Take up again what was on watch when Manx last ran. A man overboard
    /// rings anew: nobody can tell whether it was heard.
    pub(crate) fn restore_watch(&mut self) {
        let Some(path) = crate::nav::watch::path() else { return };
        self.watch = match crate::nav::watch::Watch::load(&path) {
            Ok(watch) => watch,
            Err(e) => {
                log::warn!("unreadable watch file {}: {e}", path.display());
                // Set aside, so that it is said once.
                let _ = std::fs::rename(&path, path.with_extension("json.unreadable"));
                self.trouble(
                    "The man overboard mark or anchor watch from before could not be read",
                    &"if the boat is at anchor, set the watch again.",
                );
                return;
            }
        };
        let now = Instant::now();
        self.watch_restored = Some(now);
        if let Some(ref mob) = self.watch.mob {
            self.alarms.set(
                crate::nav::alarms::AlarmKey::ManOverboard,
                Some(format!("{} — kept from before Manx restarted", mob.message)),
                now,
            );
        }
        self.restore_followed();
    }

    /// The watch, once a frame: decide every alarm from the boat's state,
    /// sound the ones ringing, and record the track.
    pub(crate) fn update_watch(&mut self) {
        use crate::nav::alarms::{self, AlarmKey};
        let now = Instant::now();
        let ui = &self.views;
        let (sound, depth_alarm, depth_limit, record) = (
            ui.safety.sound,
            ui.safety.depth_alarm,
            ui.safety.depth_alarm_m as f64,
            ui.logbook.record,
        );
        let depth_unit = ui.instruments.units.depth;
        let cpa = crate::render::ui_ais::CpaAlarm {
            distance_m: ui.instruments.cpa_alarm_nm * 1852.0,
            seconds: ui.instruments.tcpa_alarm_min * 60.0,
        };
        let fix = self.own_fix();

        // MANX_MOB=1 presses MOB once the boat has a fix — for captures.
        {
            use std::sync::atomic::{AtomicBool, Ordering};
            static PRESSED: AtomicBool = AtomicBool::new(false);
            if fix.is_some()
                && std::env::var_os("MANX_MOB").is_some()
                && !PRESSED.swap(true, Ordering::Relaxed)
            {
                self.mark_mob();
            }
        }

        if matches!(fix, Some((_, true))) {
            self.watch_restored = None;
        }
        let settling = crate::nav::watch::settling(self.watch_restored, now, fix);
        if let Some(crate::nav::watch::Anchor { at: anchor, radius_m: radius }) = self.watch.anchor.filter(|_| !settling) {
            self.alarms.set_held(
                AlarmKey::Anchor,
                alarms::anchor_check(anchor, radius, fix),
                alarms::anchor_held(anchor, radius, fix),
                alarms::anchor_grade(anchor, radius, fix),
                now,
            );
        }
        // Switched off, the alarm goes at once; switched on, it is held
        // through a reading that hovers at the limit.
        let under = self.depth_under_boat().filter(|_| depth_alarm);
        let metres = under.map(|d| d.metres);
        let say = |message: Option<String>| {
            let from = if under.is_some_and(|d| d.below_keel) { "under the keel" } else { "under the sounder" };
            message.map(|m| m.replacen(" —", &format!(" {from} —"), 1))
        };
        self.alarms.set_held(
            AlarmKey::Depth,
            say(alarms::depth_check(metres, depth_limit, depth_unit)),
            say(alarms::depth_held(metres, depth_limit, depth_unit)),
            metres.map_or(0, |d| alarms::halvings(d, depth_limit)),
            now,
        );

        // Collision: every target the CPA rule calls dangerous, whether or
        // not AIS is drawn — hiding the targets must not hide the danger.
        let (dangerous, others): (Vec<_>, Vec<_>) = self
            .ais_targets()
            .into_iter()
            .filter(|t| cpa.held_by(t.cpa, t.opening))
            // One gone silent while closing raises no alarm, and ends none.
            .partition(|t| !t.lost && cpa.triggered_by(t.cpa));
        let say = |targets: Vec<crate::render::ui_ais::AisTarget>| {
            targets
                .into_iter()
            .map(|t| {
                let name = t.label.clone().unwrap_or_else(|| "unnamed vessel".into());
                let how_near = match t.cpa {
                    Some((d, s)) => format!("{:.2} NM in {:.0} min", d / 1852.0, s / 60.0),
                    None => format!("{:.2} NM off, going clear", t.opening.unwrap_or_default() / 1852.0),
                };
                let lost = if t.lost { ", but no longer heard on AIS" } else { "" };
                let near = t.cpa.map(|(d, _)| d).or(t.opening).unwrap_or(cpa.distance_m);
                let grade = alarms::halvings(near as f64, cpa.distance_m as f64);
                (t.id, format!("{name} — {how_near}{lost}"), grade)
            })
            .collect()
        };
        if self.own_motion().is_none() && self.fleet.own.position().is_some() {
            // The GPS has dropped out, or its speed or course: nothing can
            // be said of an approach, least of all that a ship already
            // closing is no danger.
            self.alarms.keep_collisions("own position, speed or course lost: closest approach unknown");
        } else {
            self.alarms.set_collisions(say(dangerous), say(others), now);
        }

        if sound && self.alarms.due(now) {
            crate::sound::alarm();
        }

        // The logbook.
        let wrote = self.logbook.trouble.is_none();
        if record {
            if let Some(sample) = self.log_sample() {
                if self.logbook.offer(sample, now) {
                    self.needs_redraw = true;
                }
            }
        } else {
            self.logbook.flush();
        }
        // Said once, not at every try.
        if let (true, Some(e)) = (wrote, self.logbook.trouble.clone()) {
            self.trouble("The logbook cannot be written, and what is not is lost when Manx closes", &e);
        }
    }

    /// The watch as the UI draws it.
    pub(crate) fn watch_views(
        &self,
    ) -> (
        Vec<crate::render::ui_safety::AlarmLine>,
        Option<crate::render::ui_safety::MobView>,
        Option<crate::render::ui_safety::AnchorView>,
        Vec<Vec<crate::geo::LatLon>>,
    ) {
        use crate::render::ui_safety::{AlarmLine, AnchorView, MobView};
        let alarms = self
            .alarms
            .iter()
            .map(|(k, a)| AlarmLine { title: k.title(), message: a.message.clone(), acknowledged: a.acknowledged })
            .collect();
        let fix = self.own_fix();
        let mob = self.watch.mob.as_ref().map(|mob| {
            let at = mob.at;
            // Only a live fix: a bearing from where the boat was when the
            // GPS dropped out would send the helm the wrong way.
            let live = crate::nav::alarms::live(fix);
            let way = crate::nav::alarms::way_back(at, fix);
            MobView {
                at,
                bearing_deg: way.map(|(_, b)| b.to_degrees().rem_euclid(360.0)),
                distance_m: way.map(|(d, _)| d),
                elapsed_s: crate::nav::watch::in_the_water(mob, self.mob_pressed, chrono::Utc::now())
                    .map(|t| t.as_secs()),
                own: live,
            }
        });
        let anchor = self.watch.anchor.map(|crate::nav::watch::Anchor { at, radius_m: radius }| {
            AnchorView {
                at,
                radius_m: radius as f32,
                distance_m: fix.filter(|(_, fresh)| *fresh).map(|(p, _)| crate::geo::distance_m(at, p)),
            }
        });
        let track = crate::nav::logbook::track(&self.logbook.today);
        (alarms, mob, anchor, track)
    }

    /// Something on watch needs the clock: a ringing alarm, the MOB timer,
    /// the anchor watch (it must notice the fix going stale).
    pub fn watch_active(&self) -> bool {
        !self.alarms.is_empty() || self.watch.mob.is_some() || self.watch.anchor.is_some()
    }

    /// The boat as the overlay draws it.
    pub(crate) fn own_ship_view(&self) -> Option<crate::render::ui_ownship::OwnShip> {
        let (lat, lon) = self.fleet.own.position()?;

        // The fix, not the heading, decides staleness: a boat that has lost
        // its GPS must not keep drawing itself somewhere plausible.
        let stale = self
            .fleet
            .own
            .get("navigation.position")
            .map(|r| r.is_stale())
            .unwrap_or(true);

        Some(crate::render::ui_ownship::OwnShip {
            at: crate::geo::LatLon::new(lat, lon),
            heading: self.fleet.own.heading_live(),
            cog: self
                .fleet
                .own
                .live("navigation.courseOverGroundTrue"),
            sog: self
                .fleet
                .own
                .live("navigation.speedOverGround")
                .map(|s| s as f32),
            stale,
        })
    }

    /// Vessels under a tap, as query results.
    ///
    /// Presented as [`PickedObject`]s so the bubble that answers "what is
    /// that?" for a buoy answers it for a ship too, in the same place, with
    /// the same gesture. A watch officer should not have to learn that chart
    /// objects are tapped and vessels are found some other way.
    pub(crate) fn picked_vessels(
        &self,
        world: [f64; 2],
        tolerance_m: f64,
    ) -> Vec<crate::pick::PickedObject> {
        use crate::geo::{cpa, to_nm, LatLon};

        let (lat, lon) = crate::render::projection::Projection::to_wgs84(world[0], world[1]);
        let at = LatLon::new(lat, lon);
        let prefs = self.views.instruments.units;
        let show_ais = self.views.instruments.show_ais;
        if !show_ais {
            return Vec::new();
        }

        let own = self.own_motion();

        let mut out = Vec::new();
        for target in self.fleet.targets() {
            let Some(there) = target.motion_now().map(|m| m.at) else {
                continue;
            };
            let distance_m = crate::geo::distance_m(at, there);
            if distance_m > tolerance_m {
                continue;
            }

            let mut attributes: Vec<(String, String)> = Vec::new();
            let mut push = |k: &str, v: String| attributes.push((k.to_string(), v));
            if let Some(mmsi) = target.mmsi() {
                push("MMSI", mmsi.to_string());
            }
            if let Some(state) = target.vessel.text("navigation.state") {
                push("Status", state.to_string());
            }
            if let Some(sog) = target.speed() {
                let r = crate::signalk::Quantity::Speed.format(sog, &prefs);
                push("SOG", format!("{} {}", r.value, r.unit));
            }
            if let Some(cog) = target.course() {
                let r = crate::signalk::Quantity::Angle.format(cog, &prefs);
                push("COG", format!("{}{}", r.value, r.unit));
            }
            if let Some(hdg) = target.vessel.heading_true() {
                let r = crate::signalk::Quantity::Angle.format(hdg, &prefs);
                push("Heading", format!("{}{}", r.value, r.unit));
            }
            // Range and bearing *from us*, which is the first thing anyone
            // wants and the thing a chart cannot show.
            // From where she is by now, as the symbol and the alarm have it.
            if let (Some(own), Some(ship)) = (own, target.motion_now()) {
                let (range, bearing) = crate::geo::range_bearing(own.at, ship.at);
                push("Range", format!("{:.2} NM", to_nm(range)));
                push("Bearing", crate::geo::format_bearing(bearing.to_degrees()));

                if let Some(c) = cpa(own, ship).filter(|_| !target.is_lost()) {
                    if c.past {
                        push("CPA", "opening — closest approach is behind us".into());
                    } else {
                        push("CPA", format!("{:.2} NM", to_nm(c.distance_m)));
                        push("TCPA", format!("{:.0} min", c.seconds / 60.0));
                    }
                }
            }
            if target.is_lost() {
                push(
                    "Lost",
                    format!(
                        "no report for {:.0} min — drawn where she last said she was",
                        target.silent_for().as_secs_f64() / 60.0
                    ),
                );
            } else {
                push(
                    "Last report",
                    format!(
                        "{} s ago{}",
                        target.silent_for().as_secs(),
                        if target.carried() { " — position estimated since" } else { "" }
                    ),
                );
            }

            out.push(crate::pick::PickedObject {
                acronym: "AIS".into(),
                title: target
                    .label()
                    .map(str::to_string)
                    .unwrap_or_else(|| "AIS target".into()),
                chart: "Signal K".into(),
                chart_scale: 0,
                geometry: crate::senc::FeatureType::Point,
                attributes,
                notes: Vec::new(),
                distance_m,
                // A vessel's summary is its own line already: name, then the
                // numbers. Nothing for S-52 to compose.
                summary: None,
                duplicates: 0,
            });
        }
        out.sort_by(|a, b| a.distance_m.total_cmp(&b.distance_m));
        out
    }

    /// The AIS traffic, with its closest approaches.
    ///
    /// CPA is computed geodesically rather than in the Mercator plane: at 56°
    /// north a Mercator northing is stretched by nearly a factor of two, so a
    /// range measured there would be wrong in exactly the situation the number
    /// exists for.
    /// Own ship's position and motion, for CPA and range/bearing — `None`
    /// while the fix is stale. A CPA worked from where the boat was a minute
    /// ago is a confident wrong answer, the worst kind for collision work.
    pub(crate) fn own_motion(&self) -> Option<crate::geo::Motion> {
        let fresh = self
            .fleet
            .own
            .get("navigation.position")
            .is_some_and(|r| !r.is_stale());
        if !fresh {
            return None;
        }
        let (lat, lon) = self.fleet.own.position()?;
        // A speed with no course to go with it is not a motion: reckoned
        // along a made-up course of north it would put the closest approach
        // somewhere it is not. Without a course the boat is taken as
        // stopped, and the approach is the other vessel's doing alone.
        //
        // One that was sent and has gone quiet is another matter: the boat
        // is not stopped because her GPS stopped saying so.
        let own = &self.fleet.own;
        let quiet = |path: &str| own.number(path).is_some() && own.live(path).is_none();
        let course = own.live("navigation.courseOverGroundTrue").or_else(|| own.heading_live());
        if quiet("navigation.speedOverGround") {
            return None;
        }
        let speed = own.live("navigation.speedOverGround").unwrap_or(0.0);
        let sailing = crate::geo::still_if_slow(crate::geo::Motion {
            at: crate::geo::LatLon::new(lat, lon),
            course: 0.0,
            speed,
        })
        .speed
            > 0.0;
        if sailing && course.is_none() && quiet("navigation.courseOverGroundTrue") {
            return None;
        }
        Some(crate::geo::Motion {
            at: crate::geo::LatLon::new(lat, lon),
            course: course.unwrap_or(0.0),
            speed: if course.is_some() { speed } else { 0.0 },
        })
    }

    pub(crate) fn ais_targets(&self) -> Vec<crate::render::ui_ais::AisTarget> {
        use crate::geo::cpa;

        let own = self.own_motion();

        self.fleet
            .targets()
            .filter_map(|target| {
                let theirs = target.motion_now()?;
                let mut opening = None;
                let approach = own.and_then(|own| {
                    let c = cpa(crate::geo::still_if_slow(own), crate::geo::still_if_slow(theirs))?;
                    if c.past {
                        opening = Some(crate::geo::distance_m(own.at, theirs.at) as f32);
                        return None;
                    }
                    Some((c.distance_m as f32, c.seconds as f32))
                });

                Some(crate::render::ui_ais::AisTarget {
                    id: target.context.clone(),
                    at: theirs.at,
                    heading: target.heading(),
                    cog: target.course(),
                    sog: target.speed().map(|s| s as f32),
                    label: target.label().map(str::to_string),
                    under_way: target.under_way(),
                    lost: target.is_lost(),
                    cpa: approach,
                    opening,
                })
            })
            .collect()
    }

    /// Fold whatever the boat has said into the vessel state.
    pub(crate) fn poll_signalk(&mut self) -> bool {
        let Some(ref sk) = self.signalk else { return false };
        let events = sk.poll();
        self.fleet.notice_sleep(Instant::now(), chrono::Utc::now());
        if events.is_empty() {
            return false;
        }
        for event in events {
            match event {
                crate::signalk::service::Event::Status(s) => {
                    match s {
                        crate::signalk::service::Status::Connected(_) => self.fleet.reconnected(),
                        // What was under way when Disconnect was pressed
                        // arrived after the readings were cleared.
                        crate::signalk::service::Status::Disconnected => self.fleet.clear(),
                        _ => {}
                    }
                    self.views.instruments.connected = s.is_connected();
                    self.views.instruments.active =
                        !matches!(s, crate::signalk::service::Status::Disconnected);
                    self.views.instruments.status = s.summary();
                }
                crate::signalk::service::Event::Delta(d) => self.fleet.apply(&d),
                crate::signalk::service::Event::SelfContext(ctx) => {
                    self.fleet.set_self_context(ctx)
                }
            }
        }
        // Drop targets nothing has been heard from in a long time. Done here
        // rather than on receipt: a fleet that only shrinks when a different
        // vessel reports would keep a lone ghost for ever on a quiet sea.
        self.fleet.forget_stale();

        // The picker offers what the boat actually sends, which is the
        // only list worth showing: a menu of every path Signal K defines
        // would be hundreds long and mostly absent.
        if self.views.instruments.available.len() != self.fleet.own.len() {
            self.views.instruments.available = self.fleet.own.paths().map(str::to_string).collect();
        }
        self.needs_redraw = true;
        true
    }

    /// Is a worker (weather plan, motor plan, polar search, a Signal K
    /// exchange) still at it? The capture harness holds the shot — and the
    /// exit — for this, and the event loop keeps polling for it: nothing
    /// else would wake the app to collect a worker's answer, so without it a
    /// fetched route can sit in the channel until the user happens to move
    /// the mouse.
    /// A Signal K stream is wanted. Its deltas are only read during a frame,
    /// so while one is open something has to keep frames coming even when
    /// nobody touches the screen — otherwise an unattended plotter shows the
    /// boat, the traffic and the instruments as they were when last touched.
    pub fn signalk_live(&self) -> bool {
        self.signalk.is_some() && self.views.instruments.active
    }
}
