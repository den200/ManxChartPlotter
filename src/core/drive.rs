//! Manx driven by a program: a boat with its own folders, readings, buttons
//! and restarts, and what must hold after every one of them.

use std::collections::BTreeMap;
use std::time::Duration;

use super::Core;
use crate::geo::LatLon;
use crate::nav::alarms::AlarmKey;
use crate::render::ui::UiAction;

struct Boat {
    core: Core,
    home: tempfile::TempDir,
}

impl Boat {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        crate::paths::tests::live_in(home.path());
        let mut boat = Self { core: Core::new(), home };
        boat.start();
        boat
    }

    fn start(&mut self) {
        self.core.start();
        self.core.views.safety.sound = false;
    }

    /// The power goes, and comes back.
    fn restart(&mut self) {
        self.core = Core::new();
        self.start();
    }

    fn say(&mut self, path: &str, value: impl std::fmt::Display) {
        let json = format!(r#"{{"updates":[{{"values":[{{"path":"{path}","value":{value}}}]}}]}}"#);
        self.core.fleet.apply(&crate::signalk::delta::parse(&json).unwrap());
    }

    fn at(&mut self, p: LatLon) {
        self.say("navigation.position", format!(r#"{{"latitude":{},"longitude":{}}}"#, p.lat, p.lon));
        self.core.poll();
    }

    fn ship(&mut self, p: LatLon, course_deg: f64, knots: f64) {
        let json = format!(
            r#"{{"context":"vessels.urn:mrn:imo:mmsi:219000001","updates":[{{"values":[
                {{"path":"navigation.position","value":{{"latitude":{},"longitude":{}}}}},
                {{"path":"navigation.courseOverGroundTrue","value":{}}},
                {{"path":"navigation.speedOverGround","value":{}}}]}}]}}"#,
            p.lat, p.lon, course_deg.to_radians(), knots * 1852.0 / 3600.0,
        );
        self.core.fleet.apply(&crate::signalk::delta::parse(&json).unwrap());
        self.core.poll();
    }

    /// Nothing is heard for this long.
    fn silence(&mut self, seconds: u64) {
        self.core.fleet.own.age_all(Duration::from_secs(seconds));
        self.core.poll();
    }

    fn act(&mut self, action: UiAction) {
        self.core.act(action);
        self.core.poll();
    }

    fn alarm(&self, key: AlarmKey) -> Option<&crate::nav::alarms::Alarm> {
        self.core.alarms.iter().find(|(k, _)| **k == key).map(|(_, a)| a)
    }

    /// A route through these points, drawn as the crew draw one.
    fn draw(&mut self, points: &[LatLon]) -> uuid::Uuid {
        self.act(UiAction::RouteCreate);
        for p in points {
            self.act(UiAction::RouteAddPoint { lat: p.lat, lon: p.lon });
        }
        let id = self.core.views.routes.editing.unwrap();
        self.act(UiAction::RouteEdit { route_id: None });
        id
    }

    fn marks(&self, id: uuid::Uuid) -> Vec<uuid::Uuid> {
        self.core.route_store.as_ref().unwrap().route(id).unwrap().waypoints.clone()
    }

    fn steering_to(&self) -> Option<uuid::Uuid> {
        let follow = self.core.route_follow.as_ref()?;
        follow.target(self.core.route_store.as_ref()?.route(follow.route_id)?)
    }

    fn routes_dir(&self) -> std::path::PathBuf {
        self.home.path().join("config/manx/routes")
    }
}

const HERE: LatLon = LatLon { lat: 56.0, lon: 11.0 };

/// So many miles north and east of [`HERE`], reckoned on a flat sea: a minute
/// of latitude is a mile.
fn nm(north: f64, east: f64) -> LatLon {
    LatLon::new(HERE.lat + north / 60.0, HERE.lon + east / 60.0 / HERE.lat.to_radians().cos())
}

const M: f64 = 1.0 / 1852.0;

#[test]
fn a_man_overboard_mark_is_not_given_up_for_less() {
    let mut b = Boat::new();
    b.at(HERE);
    b.act(UiAction::MobMark);
    // The GPS goes, or never comes back after a restart: pressed again, the
    // place stays, and it rings.
    for _ in 0..2 {
        b.act(UiAction::AlarmsSilence);
        b.silence(60);
        b.act(UiAction::MobMark);
        assert_eq!(b.core.watch.mob.as_ref().unwrap().at, Some(HERE));
        assert!(!b.alarm(AlarmKey::ManOverboard).unwrap().acknowledged);
        b.restart();
    }
    // With a live position it is a new man overboard, there.
    b.at(nm(1.0, 0.0));
    b.act(UiAction::MobMark);
    assert_eq!(b.core.watch.mob.as_ref().unwrap().at, Some(nm(1.0, 0.0)));
    // One marked with no position at all takes the first there is.
    let mut b = Boat::new();
    b.act(UiAction::MobMark);
    assert_eq!(b.core.watch.mob.as_ref().unwrap().at, None);
    b.at(HERE);
    b.act(UiAction::MobMark);
    assert_eq!(b.core.watch.mob.as_ref().unwrap().at, Some(HERE));
}

/// Asked for two places one after the other, the answer that comes last may
/// be the first one's. And one that comes after the sheet was closed leaves
/// it closed.
#[test]
fn the_weather_shown_is_of_the_place_asked_for_last() {
    use super::plans::RouteNetEvent;
    use crate::nav::pointfx::PointForecast;
    let mut b = Boat::new();
    let tx = b.core.route_net_sender();
    b.core.point_asked = 2;
    b.core.views.sheet.busy = true;
    let of = |lat: f64| Box::new(PointForecast { lat, lon: 11.0, ..PointForecast::default() });
    tx.send(RouteNetEvent::PointLoaded(2, of(57.0))).unwrap();
    tx.send(RouteNetEvent::PointFailed(1, "no answer".into())).unwrap();
    tx.send(RouteNetEvent::PointLoaded(1, of(55.0))).unwrap();
    b.core.poll();
    let sheet = &b.core.views.sheet;
    assert_eq!(sheet.anchor, Some([57.0, 11.0]));
    assert!(!sheet.busy && !sheet.show && !sheet.status.contains("no answer"), "{}", sheet.status);
}

/// The route is kept, but the newest forecast knows of too little water on
/// it: said without being asked. That a wave forecast is missing is not.
#[test]
fn what_is_grave_about_a_kept_route_is_said_unasked() {
    use crate::nav::wxroute::Replanned;
    let mut b = Boat::new();
    b.at(HERE);
    let id = b.draw(&[HERE, nm(5.0, 0.0)]);
    b.act(UiAction::RouteActivate { route_id: id });
    let keep = |w: &str| Ok(Replanned::Keep(chrono::Utc::now(), vec![w.into()]));
    b.core.take_replanned(id, keep("planned without the waves"));
    assert_eq!(b.core.views.weather.reroute, None);
    b.core.take_replanned(id, keep("NOT ENOUGH WATER at all hours"));
    assert!(b.core.views.weather.reroute.as_ref().unwrap().text.contains("NOT ENOUGH WATER"));
    b.core.replan_asked = true;
    b.core.take_replanned(id, keep("planned without the waves"));
    assert!(b.core.views.weather.status.contains("Planned without the waves"));
}

#[test]
fn a_silenced_anchor_watch_rings_when_the_boat_drags() {
    let mut b = Boat::new();
    b.at(HERE);
    b.core.views.safety.anchor_radius_m = 40.0;
    b.act(UiAction::AnchorDrop);
    b.silence(60);
    assert!(b.core.alarms.ringing(), "no position");
    b.act(UiAction::AlarmsSilence);
    b.at(nm(100.0 * M, 0.0));
    assert!(b.core.alarms.ringing(), "100 m from a 40 m circle");
}

/// Signal K: `transducerToKeel` is how far the keel is under the sounder.
#[test]
fn the_depth_says_what_it_is_measured_from() {
    let mut b = Boat::new();
    b.core.views.safety.depth_alarm = true;
    b.core.views.safety.depth_alarm_m = 2.0;
    b.say("environment.depth.belowTransducer", 3.0);
    b.core.poll();
    let d = b.core.depth_under_boat().unwrap();
    assert_eq!((d.metres, d.below_keel), (3.0, false));
    assert!(b.alarm(AlarmKey::Depth).is_none());
    b.say("environment.depth.transducerToKeel", 1.5);
    b.core.poll();
    let d = b.core.depth_under_boat().unwrap();
    assert_eq!((d.metres, d.below_keel), (1.5, true));
    let said = b.alarm(AlarmKey::Depth).expect("1.5 m is less than 2").message.clone();
    assert!(said.starts_with("1.5 m under the keel — below the 2.0 m"), "{said}");
    b.silence(60);
    assert_eq!(b.core.depth_under_boat(), None);
}

/// 10 knots at a ship lying a mile ahead: there in six minutes.
#[test]
fn a_collision_alarm_outlives_what_it_was_reckoned_from() {
    let mut b = Boat::new();
    let ship = AlarmKey::Collision("vessels.urn:mrn:imo:mmsi:219000001".into());
    let sail = |b: &mut Boat| {
        b.say("navigation.speedOverGround", 10.0 * 1852.0 / 3600.0);
        b.say("navigation.courseOverGroundTrue", 0.0);
        b.at(HERE);
    };
    b.core.views.instruments.cpa_alarm_nm = 0.5;
    b.core.views.instruments.tcpa_alarm_min = 10.0;
    sail(&mut b);
    b.ship(nm(1.0, 0.0), 0.0, 0.0);
    assert!(b.alarm(ship.clone()).is_some());
    // The speed is no longer sent: she has not stopped.
    b.silence(60);
    b.at(HERE);
    assert!(b.alarm(ship.clone()).is_some(), "the speed went");
    b.say("navigation.speedOverGround", 10.0 * 1852.0 / 3600.0);
    b.at(HERE);
    assert!(b.alarm(ship.clone()).is_some(), "the course went");
    sail(&mut b);
    assert!(b.alarm(ship.clone()).unwrap().message.contains("0.00 NM in 6 min"));
    // Round her, it is over.
    b.say("navigation.courseOverGroundTrue", std::f64::consts::PI);
    b.at(HERE);
    b.at(nm(-1.0, 0.0));
    assert!(b.alarm(ship).is_none());
    // A boat that never sends a speed lies still, and a ship coming at her
    // is a danger.
    let mut b = Boat::new();
    b.at(HERE);
    b.ship(nm(1.0, 0.0), 180.0, 10.0);
    assert_eq!(b.core.alarms.iter().count(), 1);
}

#[test]
fn a_followed_route_steers_to_the_same_mark_whatever_is_pressed() {
    let mut b = Boat::new();
    let id = b.draw(&[nm(1.0, 0.0), nm(2.0, 0.0), nm(3.0, 0.0), nm(4.0, 0.0)]);
    let marks = b.marks(id);
    b.at(HERE);
    b.act(UiAction::RouteActivate { route_id: id });
    assert_eq!(b.steering_to(), Some(marks[0]), "a mile short of its start");
    assert_eq!(b.core.views.routes.guidance.as_ref().unwrap().to, marks[0]);
    b.at(nm(1.02, 0.0));
    assert_eq!(b.steering_to(), Some(marks[1]));
    b.at(nm(2.02, 0.0));
    assert_eq!(b.steering_to(), Some(marks[2]));
    // "Follow" pressed again.
    b.act(UiAction::RouteActivate { route_id: id });
    assert_eq!(b.steering_to(), Some(marks[2]));
    // The mark is drawn past the boat and back.
    b.act(UiAction::RouteEdit { route_id: Some(id) });
    b.core.route_drag_begin(marks[2]);
    b.core.route_drag_move(nm(2.03, 0.0));
    b.core.poll();
    b.core.route_drag_move(nm(3.0, 1.0));
    b.core.poll();
    b.core.route_drag_end();
    b.core.poll();
    assert_eq!(b.steering_to(), Some(marks[2]));
}

/// The boat beyond a route's start, or beside its first leg, is on it.
#[test]
fn a_route_joined_on_the_way_is_not_begun_again() {
    for at in [nm(1.5, 0.2), nm(1.02, 0.0), nm(1.05, 1.0)] {
        let mut b = Boat::new();
        let id = b.draw(&[nm(1.0, 0.0), nm(2.0, 0.0)]);
        b.at(at);
        b.act(UiAction::RouteActivate { route_id: id });
        assert_eq!(b.steering_to(), Some(b.marks(id)[1]), "{at:?}");
    }
}

#[test]
fn the_offer_of_a_better_way_goes_with_its_route() {
    let mut b = Boat::new();
    let (one, two) = (b.draw(&[HERE, nm(1.0, 0.0)]), b.draw(&[HERE, nm(0.0, 1.0)]));
    let offer = b.draw(&[HERE, nm(1.0, 1.0)]);
    b.at(HERE);
    b.act(UiAction::RouteActivate { route_id: one });
    let better = |offer| crate::render::ui::RerouteView { text: "GALE".into(), route_id: Some(offer) };
    b.core.views.weather.reroute = Some(better(offer));
    // No answer to a new look leaves the warning standing.
    b.core.take_replanned(one, Err("no network".into()));
    assert!(b.core.views.weather.reroute.is_some());
    b.act(UiAction::RouteActivate { route_id: two });
    assert!(b.core.views.weather.reroute.is_none());
    assert!(b.core.route_store.as_ref().unwrap().route(offer).is_none());
}

/// A disk that takes nothing: a file stands where the folder should be.
#[test]
fn what_cannot_be_saved_is_said_over_the_chart() {
    let mut b = Boat::new();
    let id = b.draw(&[HERE, nm(1.0, 0.0)]);
    let dir = b.routes_dir();
    assert!(dir.is_dir());
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::write(&dir, "").unwrap();
    b.act(UiAction::RouteReverse { route_id: id });
    let said = &b.core.views.charts.trouble;
    assert!(said.contains("route could not be saved"), "{said}");
    // And does not take the place of what was said before.
    b.core.trouble("Charts that could not be read", &"A");
    b.core.trouble("Charts that could not be read", &"A, B");
    let said: Vec<_> = b.core.views.charts.trouble.lines().collect();
    assert_eq!(said.len(), 2, "{said:?}");
    assert_eq!(said[1], "Charts that could not be read: A, B");
}

fn empty_folder(b: &Boat) -> std::path::PathBuf {
    let dir = b.home.path().join("charts");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn wait_for_charts(b: &mut Boat) {
    let t = std::time::Instant::now();
    while b.core.chart_load_pending() {
        assert!(t.elapsed() < Duration::from_secs(20), "charts never loaded");
        std::thread::sleep(Duration::from_millis(5));
        b.core.poll();
    }
}

/// The last free package removed: its cells leave the screen.
#[test]
fn a_folder_emptied_is_an_empty_chart() {
    let mut b = Boat::new();
    let dir = empty_folder(&b);
    b.core.set_chart_root(dir.clone());
    b.core.start_chart_folder_load(dir.clone(), true);
    wait_for_charts(&mut b);
    assert!(b.core.opened.is_some(), "still showing what is gone");
    assert!(b.core.views.charts.trouble.contains("could not be opened"));
    // Chosen by mistake, an empty folder changes nothing.
    b.core.opened = None;
    b.core.start_chart_folder_load(dir, false);
    wait_for_charts(&mut b);
    assert!(b.core.opened.is_none());
}

/// A folder chosen while another loads is the one that opens, whatever
/// else asks for a reload meanwhile.
#[test]
fn a_reload_does_not_bring_the_old_folder_back() {
    let mut b = Boat::new();
    let (old, new) = (empty_folder(&b), b.home.path().join("new"));
    b.core.set_chart_root(old.clone());
    b.core.start_chart_folder_load(old.clone(), true);
    b.core.start_chart_folder_load(new.clone(), false);
    b.core.start_chart_folder_load(old, true);
    assert_eq!(b.core.reload_wanted, Some((new, false)));
}

/// xorshift: the same boat every time for the same seed.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % sides as u64) as usize
    }

    fn between(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.roll(1_000_000) as f64 / 1e6
    }

    fn pick<T: Clone>(&mut self, of: &[T]) -> Option<T> {
        (!of.is_empty()).then(|| of[self.roll(of.len())].clone())
    }
}

/// What is on disk, as the crew would miss it.
type Kept = BTreeMap<uuid::Uuid, (String, Vec<(i64, i64)>)>;

fn kept(core: &Core) -> (Kept, Vec<(uuid::Uuid, String)>, String) {
    let store = core.route_store.as_ref().unwrap();
    // To a tenth of a metre: the last digit may be lost in a file.
    let rounded = |p: LatLon| ((p.lat * 1e6).round() as i64, (p.lon * 1e6).round() as i64);
    let place = |id: &uuid::Uuid| rounded(store.waypoints.get(*id).unwrap().position);
    let routes = store.routes().map(|r| (r.id, (r.name.clone(), r.waypoints.iter().map(place).collect()))).collect();
    let mut notes: Vec<_> = store.loose_waypoints().map(|w| (w.id, w.note())).collect();
    notes.sort();
    let mob = core.watch.mob.as_ref().map(|m| (m.at.map(rounded), m.when, &m.message));
    let anchor = core.watch.anchor.map(|a| (rounded(a.at), a.radius_m.round()));
    (routes, notes, format!("{mob:?} {anchor:?}"))
}

/// A passage as the planner hands it over.
fn planned(name: &str, points: &[LatLon]) -> crate::nav::wxroute::WxPlanned {
    use crate::nav::model::{Route, Waypoint, WaypointSet};
    let mut set = WaypointSet::default();
    let mut route = Route::new(name);
    let waypoints: Vec<_> = points.iter().map(|p| Waypoint::new("", p.lat, p.lon)).collect();
    for w in &waypoints {
        route.waypoints.push(set.insert(w.clone()));
    }
    route.make_legs_rhumb(&set);
    crate::nav::wxroute::WxPlanned {
        route, waypoints, arrival: chrono::Utc::now(), warnings: vec!["GALE".into()], agreement: None,
    }
}

/// Metres on a flat sea, by other sums than Manx's own.
fn flat_m(a: LatLon, b: LatLon) -> f64 {
    let north = (b.lat - a.lat) * 60.0 * 1852.0;
    let east = (b.lon - a.lon) * 60.0 * 1852.0 * a.lat.to_radians().cos();
    north.hypot(east)
}

fn sail_at_random(seed: u64, steps: usize) {
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut b = Boat::new();
    let mut at = HERE;
    // What the crew know, kept apart from what Manx makes of it.
    let mut live = false;
    let mut mob: Option<Option<LatLon>> = None;
    let mut said_depth: Option<f64> = None;
    // Routes nobody asked to be rid of.
    let mut keep: std::collections::BTreeSet<uuid::Uuid> = Default::default();
    for step in 0..steps {
        let what = dice.roll(42);
        let routes: Vec<_> = b.core.route_store.as_ref().unwrap().routes().map(|r| r.id).collect();
        let route = dice.pick(&routes);
        let mark = route.and_then(|id| {
            let marks = b.marks(id);
            let i = dice.roll(marks.len().max(1));
            Some((id, i, *marks.get(i)?))
        });
        let place = nm(dice.between(-5.0, 5.0), dice.between(-5.0, 5.0));
        let before = b.steering_to();
        let follows = b.core.route_follow.as_ref().map(|f| f.route_id);
        let list = follows.map(|id| b.marks(id)).unwrap_or_default();
        let ahead: Vec<_> = list.iter().copied().skip_while(|m| Some(*m) != before).collect();
        // Without a position she is not steered anywhere yet.
        let mut may_turn = b.core.views.routes.guidance.is_none();
        let ctx = format!("seed {seed} step {step} what {what}");
        match what {
            0..=6 => {
                at = if dice.roll(20) == 0 { place } else {
                    let (n, e) = (dice.between(-60.0, 60.0), dice.between(-60.0, 60.0));
                    LatLon::new(at.lat + n * M / 60.0, at.lon + e * M / 60.0 / at.lat.to_radians().cos())
                };
                live = true;
                may_turn = true;
                b.at(at);
            }
            7 => {
                b.silence(60);
                live = false;
                said_depth = None;
            }
            8 => b.say("navigation.position", "null"),
            9 => {
                let d = dice.between(0.5, 6.0);
                said_depth = Some(d);
                b.say("environment.depth.belowKeel", d);
            }
            10 => {
                b.act(UiAction::MobMark);
                let heard = b.core.fleet.own.position().map(|_| at);
                mob = Some(match mob {
                    Some(Some(p)) if !live => Some(p),
                    _ => heard,
                });
            }
            11 if dice.roll(3) == 0 => {
                b.act(UiAction::MobClear);
                mob = None;
            }
            12 => {
                b.core.views.safety.anchor_radius_m = dice.between(20.0, 100.0) as f32;
                b.act(UiAction::AnchorDrop);
            }
            13 => b.act(UiAction::AnchorUp),
            14 => b.act(UiAction::AlarmsSilence),
            15 => {
                b.core.views.safety.depth_alarm = dice.roll(3) > 0;
                b.core.views.safety.depth_alarm_m = dice.between(1.0, 4.0) as f32;
                b.act(UiAction::SafetyChanged);
            }
            16 => b.act(UiAction::RouteCreate),
            17..=19 => {
                // Past the end of the route there was nothing further.
                may_turn |= follows.is_some_and(|id| b.marks(id).last().copied() == before);
                b.act(UiAction::RouteAddPoint { lat: place.lat, lon: place.lon });
            }
            20 => b.act(UiAction::RouteEdit { route_id: route }),
            21 => b.act(UiAction::RouteEdit { route_id: None }),
            22 | 23 => {
                if let Some(id) = route {
                    may_turn |= follows != Some(id);
                    b.act(UiAction::RouteActivate { route_id: id });
                }
            }
            24 => b.act(UiAction::RouteDeactivate),
            25 if dice.roll(3) == 0 => {
                if let Some(id) = route {
                    b.act(UiAction::RouteDelete { route_id: id });
                }
            }
            26 => {
                if let Some((route_id, index, waypoint)) = mark {
                    may_turn |= follows == Some(route_id) && Some(waypoint) == before;
                    b.act(UiAction::RouteWaypointDelete { route_id, index, waypoint });
                }
            }
            27 => {
                if let Some((route_id, index, waypoint)) = mark {
                    may_turn |= follows == Some(route_id);
                    let delta = if dice.roll(2) == 0 { -1 } else { 1 };
                    b.act(UiAction::RouteWaypointMove { route_id, index, waypoint, delta });
                }
            }
            28 => {
                if let Some(id) = route {
                    may_turn |= follows == Some(id);
                    b.act(UiAction::RouteReverse { route_id: id });
                }
            }
            29 => {
                if let Some((route_id, _, waypoint)) = mark.filter(|(id, ..)| b.core.views.routes.editing == Some(*id)) {
                    may_turn |= follows == Some(route_id) && Some(waypoint) == before;
                    b.core.route_drag_begin(waypoint);
                    for _ in 0..dice.roll(4) {
                        let p = nm(dice.between(-5.0, 5.0), dice.between(-5.0, 5.0));
                        b.core.route_drag_move(p);
                        b.core.poll();
                        assert_eq!(b.steering_to(), before, "{ctx}: turned by a mark in the hand");
                    }
                    b.core.route_drag_end();
                    b.core.poll();
                }
            }
            30 => {
                may_turn |= b.core.views.routes.editing == follows;
                b.act(UiAction::RouteWaypointUndo);
            }
            31 => b.act(UiAction::NoteSave { id: uuid::Uuid::new_v4(), lat: place.lat, lon: place.lon, text: format!("note {step}") }),
            32 => {
                let notes: Vec<_> = b.core.notes().iter().map(|n| n.id).collect();
                if let Some(id) = dice.pick(&notes) {
                    b.act(UiAction::NoteDelete { id });
                }
            }
            33 if dice.roll(4) == 0 => {
                // What is being drawn is put away first, and the offer of a
                // better way refused: neither is kept.
                b.act(UiAction::RouteEdit { route_id: None });
                b.act(UiAction::RerouteKeep);
                let was = kept(&b.core);
                b.restart();
                assert_eq!(kept(&b.core), was, "{ctx}: lost in a restart");
                // A plan not yet answered is not lost either.
                keep.extend(b.core.route_store.as_ref().unwrap().routes().map(|r| r.id));
                // As opening the Routes window does.
                b.core.refresh_route_rows();
                live = false;
                said_depth = None;
            }
            34 | 35 => {
                // A plan for three departures, one of them refused; or for none.
                use super::plans::RouteNetEvent;
                let refused = dice.roll(4);
                let departures = (0..3)
                    .map(|i| crate::nav::wxroute::Departure {
                        at: chrono::Utc::now() + chrono::TimeDelta::hours(3 * i),
                        plan: if refused == i as usize { Err("wind".into()) } else { Ok(planned(&format!("plan {step}.{i}"), &[at, place])) },
                    })
                    .collect();
                let (plans, show) = super::plans::ready_plans(departures, None, true);
                let tx = b.core.route_net_sender();
                b.core.drop_unsaved_plan();
                b.core.views.weather.busy = true;
                if dice.roll(6) > 0 {
                    tx.send(RouteNetEvent::WxPlanned { plans, show }).unwrap();
                }
                drop(super::plans::JobGuard(tx));
                b.core.poll();
                assert!(!b.core.views.weather.busy, "{ctx}: still planning");
            }
            36 => b.act(UiAction::PlanDeparture { index: dice.roll(4) }),
            37 => {
                // Kept, or thrown away, as the card does it.
                if let Some(p) = b.core.views.weather.planned.clone() {
                    if dice.roll(2) == 0 {
                        b.act(UiAction::RouteDelete { route_id: p.route_id });
                    } else {
                        keep.insert(p.route_id);
                    }
                    b.act(UiAction::PlanDismiss);
                }
            }
            38 => {
                if let Some(id) = follows {
                    use crate::nav::wxroute::Replanned;
                    let answer = match dice.roll(5) {
                        0 => Err("no network".into()),
                        1 => Ok(Replanned::Keep(chrono::Utc::now(), vec!["GALE".into()])),
                        2 => Ok(Replanned::NoWay("GALE".into())),
                        _ => Ok(Replanned::Better(Box::new(planned(&format!("better {step}"), &[at, place])), "sooner".into())),
                    };
                    let tx = b.core.route_net_sender();
                    tx.send(super::plans::RouteNetEvent::Replanned { followed: id, answer }).unwrap();
                    drop(super::plans::JobGuard(tx));
                }
            }
            39 => {
                may_turn = b.core.views.weather.reroute.is_some();
                keep.extend(b.core.views.weather.reroute.as_ref().and_then(|r| r.route_id));
                b.act(UiAction::RerouteTake);
            }
            40 => b.act(UiAction::RerouteKeep),
            41 => {
                // The boat's server has a route of ours, changed or not.
                if let Some(mut r) = route.and_then(|id| b.core.route_store.as_ref().unwrap().route(id).cloned()) {
                    may_turn |= follows == Some(r.id);
                    let set = b.core.route_store.as_ref().unwrap().waypoints.clone();
                    let marks = r.waypoints.iter().filter_map(|w| set.get(*w).cloned()).collect();
                    if dice.roll(2) == 0 {
                        r.name = format!("fetched {step}");
                    }
                    let tx = b.core.route_net_sender();
                    tx.send(super::plans::RouteNetEvent::Fetched(vec![(r, marks)])).unwrap();
                    drop(super::plans::JobGuard(tx));
                }
            }
            _ => {}
        }
        b.core.poll();
        // Every route on a card is there to be sailed, and shown.
        {
            let core = &b.core;
            let there = |id: uuid::Uuid| core.route_store.as_ref().unwrap().route(id).is_some();
            let on_cards = [core.views.weather.planned.as_ref().map(|p| p.route_id), core.views.weather.reroute.as_ref().and_then(|r| r.route_id)];
            for id in on_cards.into_iter().flatten() {
                assert!(there(id), "{ctx}: a card offers a route that is gone");
                assert!(core.views.routes.visible.contains(&id), "{ctx}: the route offered is not on the chart");
            }
            // One thrown away does not stay in the list, nor one kept leave it.
            for r in core.route_store.as_ref().unwrap().routes().filter(|r| r.name.starts_with("plan ") || r.name.starts_with("better ")) {
                let followed = core.route_follow.as_ref().is_some_and(|f| f.route_id == r.id);
                let edited = core.views.routes.editing == Some(r.id);
                if followed || edited {
                    keep.insert(r.id);
                }
                assert!(keep.contains(&r.id) || on_cards.contains(&Some(r.id)), "{ctx}: {} was left behind", r.name);
            }
            if let Some(f) = &core.route_follow {
                assert!(there(f.route_id), "{ctx}: she follows a route that is gone");
            }
        }

        // The man overboard is never lost, nor moved, and always on screen.
        assert_eq!(b.core.watch.mob.as_ref().map(|m| m.at.map(|p| flat_m(p, mob.flatten().unwrap_or(HERE)) < 0.01)),
            mob.map(|p| p.map(|_| true)), "{ctx}");
        assert_eq!(b.alarm(AlarmKey::ManOverboard).is_some(), mob.is_some(), "{ctx}");
        // The anchor watch, by other sums.
        let settling = b.core.watch_restored.is_some() && !live;
        if let Some(a) = b.core.watch.anchor.filter(|_| !settling) {
            let out = flat_m(a.at, at) - a.radius_m;
            if !live || out.abs() > a.radius_m * 0.02 {
                let must = !live || out > 0.0;
                assert!(!must || b.alarm(AlarmKey::Anchor).is_some(), "{ctx}: {out} m outside, live {live}");
            }
            if live && out < -a.radius_m.min(30.0) * 0.25 {
                assert!(b.alarm(AlarmKey::Anchor).is_none(), "{ctx}: {out} m");
            }
        }
        let limit = b.core.views.safety.depth_alarm_m as f64;
        let shallow = b.core.views.safety.depth_alarm && said_depth.is_some_and(|d| d < limit);
        assert!(!shallow || b.alarm(AlarmKey::Depth).is_some(), "{ctx}");
        let depth = b.core.depth_under_boat().map(|d| d.metres);
        assert_eq!(depth.is_some(), said_depth.is_some(), "{ctx}");
        assert!((depth.unwrap_or(0.0) - said_depth.unwrap_or(0.0)).abs() < 1e-9, "{ctx}");
        // Nothing old passes for new.
        assert_eq!(b.core.own_ship_view().is_some_and(|s| !s.stale), live, "{ctx}");
        assert!(live || b.core.views.routes.guidance.is_none(), "{ctx}: guidance from an old position");
        assert!(live || b.core.own_motion().is_none(), "{ctx}");
        // Following.
        let follow = b.core.route_follow.as_ref().map(|f| f.route_id);
        assert_eq!(follow, b.core.views.routes.active, "{ctx}");
        if let (Some(a), Some(z), false) = (before, b.steering_to(), may_turn) {
            if follows == follow {
                let place = |m| flat_m(at, b.core.route_store.as_ref().unwrap().waypoints.get(m).unwrap().position);
                assert_eq!(a, z, "{ctx}: turned for another mark, {:.0} m and {:.0} m; {list:?} now {:?}, {:?}", place(a), place(z), b.marks(follow.unwrap()), b.core.route_follow);
            }
        }
        // No edit jumps to the end of the route past marks still ahead.
        if let (26..=28 | 30, Some(id), Some(to)) = (what, follow, b.steering_to()) {
            let now = b.marks(id);
            if follows == follow && b.core.views.routes.guidance.is_some() {
                let place = now.iter().position(|m| *m == to).unwrap();
                let skipped = now[..place].iter().find(|m| {
                    let place = b.core.route_store.as_ref().unwrap().waypoints.get(**m).unwrap().position;
                    ahead.contains(m) && flat_m(at, place) > 0.11 * 1852.0
                });
                let turned = now.iter().eq(list.iter().rev());
                assert!(turned || skipped.is_none(), "{ctx}: {skipped:?} skipped");
            }
        }
        if let (Some(g), Some(to)) = (&b.core.views.routes.guidance, b.steering_to()) {
            let mark = b.core.route_store.as_ref().unwrap().waypoints.get(to).unwrap().position;
            assert_eq!(g.to, to, "{ctx}");
            assert!((g.dtw_nm * 1852.0 - flat_m(at, mark)).abs() < 20.0 + g.dtw_nm * 1852.0 * 0.01, "{ctx}");
        }
        // The windows show what there is.
        let store = b.core.route_store.as_ref().unwrap();
        assert_eq!(b.core.views.routes.rows.len(), store.routes().count(), "{ctx}");
        assert!(b.core.views.routes.editing.is_none_or(|id| store.route(id).is_some()), "{ctx}");
        assert_eq!(b.core.views.charts.trouble, "", "{ctx}");
        assert_eq!(b.core.views.note.as_ref().map(|n| n.error.as_str()).unwrap_or(""), "", "{ctx}");
    }
}

#[test]
fn a_boat_sailed_at_random_keeps_its_rules() {
    for seed in 1..=8 {
        sail_at_random(seed, 400);
    }
}

/// The same for longer: `MANX_SEEDS=from..to`.
#[test]
#[ignore]
fn a_boat_sailed_at_random_for_longer() {
    let seeds = std::env::var("MANX_SEEDS").unwrap_or("100..130".into());
    let (from, to) = seeds.split_once("..").unwrap();
    for seed in from.parse().unwrap()..to.parse().unwrap() {
        sail_at_random(seed, 3000);
    }
}

/// The route followed is the copy of the server's, whose marks get new
/// numbers each time. Its end is moved there: she goes on where she was.
#[test]
fn a_change_far_ahead_on_the_server_does_not_send_her_back() {
    use super::plans::RouteNetEvent;
    use crate::nav::model::{Route, Waypoint};
    let mut b = Boat::new();
    let rid = uuid::Uuid::new_v4();
    // A route from a program that sends no guids: new ids at each fetch.
    let fetched = |far: f64| {
        let mut r = Route::new("theirs");
        r.id = rid;
        let pts = [nm(0.0, 0.0), nm(2.0, 0.0), nm(2.0, 3.0), nm(0.0, 3.0), nm(0.0, far)];
        let w: Vec<Waypoint> = pts.iter().enumerate().map(|(i, p)| Waypoint::new(format!("WP {}", i + 1), p.lat, p.lon)).collect();
        r.waypoints = w.iter().map(|w| w.id).collect();
        RouteNetEvent::Fetched(vec![(r, w)])
    };
    let tx = b.core.route_net_sender();
    tx.send(fetched(6.0)).unwrap(); b.core.poll();
    tx.send(fetched(7.0)).unwrap(); b.core.poll();
    let copy = b.core.route_store.as_ref().unwrap().routes().find(|r| r.name.ends_with("(Signal K)")).unwrap().id;
    b.at(HERE);
    b.act(UiAction::RouteActivate { route_id: copy });
    for p in [nm(1.0, 0.0), nm(2.0, 0.0), nm(2.0, 1.5), nm(2.0, 3.0), nm(1.0, 3.0)] { b.at(p); }
    assert_eq!(b.core.views.routes.guidance.as_ref().unwrap().to_name, "WP 4");
    // The end of the route is moved there; the rest is as it was.
    tx.send(fetched(8.0)).unwrap(); b.core.poll();
    b.at(nm(0.9, 3.0));
    assert_eq!(b.core.views.routes.guidance.as_ref().unwrap().to_name, "WP 4");
}

/// The same with marks that have no names: they are numbered along the
/// route, and one put in far behind her renames every one after it.
#[test]
fn a_mark_put_in_behind_her_on_the_server_does_not_send_her_back() {
    use super::plans::RouteNetEvent;
    let mut b = Boat::new();
    let fetched = |points: &[LatLon]| {
        let line: Vec<_> = points.iter().map(|p| serde_json::json!([p.lon, p.lat])).collect();
        let v = serde_json::json!({"name": "theirs", "feature": {"geometry": {"type": "LineString", "coordinates": line}, "properties": {}}});
        RouteNetEvent::Fetched(vec![crate::signalk::resources::resource_to_route("theirs", &v).unwrap()])
    };
    let mut r = vec![nm(0.0, 0.0), nm(2.0, 0.0), nm(2.0, 3.0), nm(0.0, 3.0), nm(0.0, 6.0)];
    let tx = b.core.route_net_sender();
    tx.send(fetched(&r)).unwrap();
    b.core.poll();
    r[4] = nm(0.0, 7.0);
    tx.send(fetched(&r)).unwrap();
    b.core.poll();
    let copy = b.core.route_store.as_ref().unwrap().routes().find(|r| r.name.ends_with("(Signal K)")).unwrap().id;
    b.at(HERE);
    b.act(UiAction::RouteActivate { route_id: copy });
    for p in [nm(1.0, 0.0), nm(2.0, 0.0), nm(2.0, 1.5), nm(2.0, 3.0), nm(1.0, 3.0)] {
        b.at(p);
    }
    r.insert(1, nm(1.0, -0.5));
    tx.send(fetched(&r)).unwrap();
    b.core.poll();
    b.at(nm(0.9, 3.0));
    let g = b.core.views.routes.guidance.as_ref().unwrap();
    assert!((g.dtw_nm - 0.9).abs() < 0.01, "{g:?}");
    assert_eq!(g.to_name, "WP 5", "its new number");
}

/// Up one side of a headland and down the other; at the end the crew turn
/// the route round, and she goes back the way she came. And a mark deleted
/// behind her that is brought back is still behind her.
#[test]
fn turned_round_she_goes_back_the_way_she_came() {
    let mut b = Boat::new();
    let id = b.draw(&[nm(0.0, 0.0), nm(3.0, 0.0), nm(3.0, 3.0), nm(0.0, 3.0)]);
    let marks = b.marks(id);
    b.at(HERE);
    b.act(UiAction::RouteActivate { route_id: id });
    b.at(nm(1.0, 0.0));
    b.act(UiAction::RouteEdit { route_id: Some(id) });
    b.act(UiAction::RouteWaypointDelete { route_id: id, index: 0, waypoint: marks[0] });
    b.at(nm(1.1, 0.0));
    b.act(UiAction::RouteWaypointUndo);
    b.at(nm(1.2, 0.0));
    assert_eq!((b.marks(id).len(), b.steering_to()), (4, Some(marks[1])));
    for p in [nm(3.0, 0.0), nm(3.0, 3.0), nm(0.0, 3.0)] {
        b.at(p);
    }
    b.act(UiAction::RouteReverse { route_id: id });
    for (at, to) in [(nm(0.1, 3.0), 2), (nm(2.9, 3.0), 2), (nm(3.0, 3.0), 1), (nm(3.0, 0.0), 0)] {
        b.at(at);
        assert_eq!(b.steering_to(), Some(marks[to]), "{at:?}");
    }
}
