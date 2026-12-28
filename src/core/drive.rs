//! Manx driven by a program: a boat with its own folders, readings, buttons
//! and restarts, and what must hold after every one of them.

use std::collections::{BTreeMap, BTreeSet};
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

    /// Some time later she is here.
    fn at(&mut self, p: LatLon) {
        self.core.steady.later(100_000);
        self.at_once(p);
    }

    /// The next moment the GPS says this.
    fn at_once(&mut self, p: LatLon) {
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
    let here = WATERS.with(|b| b.get());
    LatLon::new(here.lat + north / 60.0, short_way(here.lon + east / 60.0 / here.lat.to_radians().cos()))
}

thread_local! {
    /// Where [`nm`] counts from, for the same trips in other waters.
    static WATERS: std::cell::Cell<LatLon> = const { std::cell::Cell::new(HERE) };
}

fn short_way(lon: f64) -> f64 {
    (lon + 180.0).rem_euclid(360.0) - 180.0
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
    let east = short_way(b.lon - a.lon) * 60.0 * 1852.0 * a.lat.to_radians().cos();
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
                b.core.poll();
                // One with a single mark left is no route to go on with.
                let followed = b.core.route_follow.as_ref().filter(|f| !f.done()).map(|f| f.route_id);
                let followed = followed.filter(|id| b.marks(*id).len() > 1);
                b.restart();
                assert_eq!(b.core.route_follow.as_ref().map(|f| f.route_id), followed, "{ctx}: the route followed");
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

/// Follow a route sailed so far, its editor open.
fn under_way(points: &[LatLon], sailed: &[LatLon]) -> (Boat, uuid::Uuid, Vec<uuid::Uuid>) {
    let mut b = Boat::new();
    let id = b.draw(points);
    b.at(sailed[0]);
    b.act(UiAction::RouteActivate { route_id: id });
    sailed.iter().for_each(|p| b.at(*p));
    b.act(UiAction::RouteEdit { route_id: Some(id) });
    let marks = b.marks(id);
    (b, id, marks)
}

impl Boat {
    fn add(&mut self, p: LatLon) {
        self.act(UiAction::RouteAddPoint { lat: p.lat, lon: p.lon });
    }
    fn delete(&mut self, id: uuid::Uuid, index: usize) {
        self.act(UiAction::RouteWaypointDelete { route_id: id, index, waypoint: self.marks(id)[index] });
    }
    fn drag(&mut self, mark: uuid::Uuid, to: LatLon) {
        self.core.route_drag_begin(mark);
        self.core.route_drag_move(to);
        self.core.route_drag_end();
        self.core.poll();
    }
}

fn line() -> Vec<LatLon> {
    vec![nm(0.0, 0.0), nm(3.0, 0.0), nm(6.0, 0.0), nm(9.0, 0.0)]
}

/// Nearly abeam of a mark, 0.2 miles off: whatever is done to the route now,
/// also to that mark, she has passed it once she is by.
#[test]
fn an_edit_abeam_of_a_mark_does_not_hold_her_there() {
    let points = [nm(0.0, 0.0), nm(3.0, 0.0), nm(6.0, -3.0), nm(9.0, -3.0)];
    for edit in 0..4 {
        let (mut b, _, m) = under_way(&points, &[nm(0.0, 0.0), nm(1.0, -0.1), nm(2.98, -0.2)]);
        match edit {
            0 => {}
            1 => b.add(nm(12.0, -3.0)),
            2 => b.drag(m[3], nm(9.0, -2.0)),
            _ => b.drag(m[1], nm(3.0, 0.01)),
        }
        assert_eq!(b.steering_to(), Some(m[1]), "edit {edit}");
        b.at(nm(3.2, -0.3));
        assert_eq!(b.steering_to(), Some(m[2]), "edit {edit}");
    }
    // The same at the route's first mark.
    let (mut b, _, m) = under_way(&[nm(3.0, 0.0), nm(3.0, -5.0), nm(8.0, -5.0)], &[nm(0.0, 0.5), nm(2.0, 0.2)]);
    b.drag(m[2], nm(9.0, -5.0));
    b.at(nm(2.8, -0.2));
    assert_eq!(b.steering_to(), Some(m[1]));
}

/// A mark far ahead is moved while there is no position, or held while she
/// passes the next one: passed is passed.
#[test]
fn a_mark_passed_during_an_edit_elsewhere_stays_passed() {
    let (mut b, _, m) = under_way(&line(), &[nm(0.0, 0.0), nm(2.0, 0.0)]);
    b.silence(60);
    b.drag(m[3], nm(9.0, 1.0));
    b.at(nm(4.0, 0.0));
    assert_eq!(b.steering_to(), Some(m[2]));

    let (mut b, _, m) = under_way(&line(), &[nm(0.0, 0.0), nm(2.0, 0.0)]);
    b.core.route_drag_begin(m[3]);
    b.core.route_drag_move(nm(9.0, 1.0));
    b.at(nm(2.9, 0.15));
    b.at(nm(3.1, 0.15));
    b.core.route_drag_end();
    b.core.poll();
    assert_eq!(b.steering_to(), Some(m[2]));
}

/// Undo at once is as if nothing had been done, on every leg.
#[test]
fn undo_leaves_her_where_she_was_on_the_route() {
    let points: Vec<_> = (0..5).map(|k| nm(3.0 * k as f64, (k % 2) as f64)).collect();
    let middle = |a: LatLon, b: LatLon| LatLon::new((a.lat + b.lat) / 2.0, (a.lon + b.lon) / 2.0);
    let mut tried = 0;
    for leg in 0..4 {
        for i in 0..5 {
            for delta in [0, -1, 1] {
                let mut sailed = points[..=leg].to_vec();
                sailed.push(middle(points[leg], points[leg + 1]));
                let (mut b, id, m) = under_way(&points, &sailed);
                assert_eq!(b.steering_to(), Some(m[leg + 1]));
                match delta {
                    0 => b.delete(id, i),
                    _ => b.act(UiAction::RouteWaypointMove { route_id: id, index: i, waypoint: m[i], delta }),
                }
                if b.marks(id) == m {
                    continue;
                }
                b.act(UiAction::RouteWaypointUndo);
                assert_eq!((b.marks(id), b.steering_to()), (m.clone(), Some(m[leg + 1])), "leg {leg}, mark {i}, {delta}");
                b.at(points[leg + 1]);
                if leg < 3 {
                    assert_eq!(b.steering_to(), Some(m[leg + 2]), "leg {leg}, mark {i}, {delta}");
                }
                tried += 1;
            }
        }
    }
    assert!(tried > 40, "{tried}");
}

/// The last mark taken out and another put somewhere else; a route made
/// longer after she reached its end, or passed it close by.
#[test]
fn a_new_destination_is_steered_to_and_not_the_mark_behind() {
    let (mut b, id, _) = under_way(&line(), &[nm(0.0, 0.0), nm(3.0, 0.0), nm(6.0, 0.0), nm(7.5, 0.0)]);
    b.delete(id, 3);
    b.at(nm(7.6, 0.0));
    b.add(nm(9.0, 2.0));
    b.at(nm(7.8, 0.5));
    assert_eq!(b.steering_to(), b.marks(id).last().copied());

    for (reached, now) in [(true, nm(9.4, 0.0)), (true, nm(9.0, 0.4)), (true, nm(8.7, 0.0)), (false, nm(9.3, 0.15))] {
        let mut sailed = vec![nm(0.0, 0.0), nm(3.0, 0.0), nm(6.0, 0.0)];
        sailed.extend(reached.then_some(nm(9.0, 0.0)));
        sailed.push(now);
        let (mut b, id, _) = under_way(&line(), &sailed);
        b.add(nm(12.0, 0.0));
        assert_eq!(b.steering_to(), b.marks(id).last().copied(), "{now:?}");
    }
}

/// All its marks taken out and others put in: she begins at the first.
#[test]
fn a_route_drawn_anew_under_way_is_entered_at_its_beginning() {
    let (mut b, id, _) = under_way(&line()[..2], &[nm(0.0, 0.0), nm(1.0, 0.0)]);
    b.delete(id, 1);
    b.delete(id, 0);
    for p in [nm(2.0, 2.0), nm(5.0, 2.0), nm(8.0, 2.0)] {
        b.add(p);
    }
    assert_eq!((b.marks(id).len(), b.steering_to()), (3, Some(b.marks(id)[0])));
}

/// The server's marks have all been shifted a little, or one behind her has.
#[test]
fn marks_shifted_on_the_server_are_still_the_same_marks() {
    use super::plans::RouteNetEvent;
    use crate::nav::model::{Route, Waypoint};
    for leg in 0..3 {
        for shifted in [vec![1, 2, 3], vec![1], vec![2, 3], vec![0, 1, 2, 3]] {
            let mut b = Boat::new();
            let rid = uuid::Uuid::new_v4();
            let fetched = |points: &[LatLon]| {
                let mut r = Route::new("theirs");
                r.id = rid;
                let marks: Vec<_> = points.iter().enumerate().map(|(i, p)| Waypoint::new(format!("WP {}", i + 1), p.lat, p.lon)).collect();
                r.waypoints = marks.iter().map(|w| w.id).collect();
                RouteNetEvent::Fetched(vec![(r, marks)])
            };
            let tx = b.core.route_net_sender();
            for points in [&line()[..2], &line()] {
                tx.send(fetched(points)).unwrap();
                b.core.poll();
            }
            let copy = b.core.route_store.as_ref().unwrap().routes().find(|r| r.name.ends_with("(Signal K)")).unwrap().id;
            b.at(HERE);
            b.act(UiAction::RouteActivate { route_id: copy });
            (0..=leg).for_each(|k| b.at(line()[k]));
            b.at(nm(3.0 * leg as f64 + 1.0, 0.0));
            let mut points = line();
            shifted.iter().for_each(|&i| points[i] = nm(3.0 * i as f64, 0.5));
            tx.send(fetched(&points)).unwrap();
            b.core.poll();
            b.at(nm(3.0 * leg as f64 + 1.1, 0.0));
            assert_eq!(b.steering_to(), Some(b.marks(copy)[leg + 1]), "leg {leg}, shifted {shifted:?}");
        }
    }
}

/// On the way to the first mark, that mark is put behind her: she goes back
/// to it, as to any other.
#[test]
fn the_first_mark_put_behind_her_is_not_skipped() {
    let (mut b, _, m) = under_way(&[nm(5.0, 0.0), nm(5.0, 5.0), nm(8.0, 5.0)], &[nm(0.0, 0.0), nm(3.0, 0.0)]);
    b.drag(m[0], nm(2.0, 0.0));
    assert_eq!(b.steering_to(), Some(m[0]));
}

/// A leg checked along the straight line on the chart is sailed along it,
/// also once an edit was undone; and so is a leg drawn by hand.
#[test]
fn a_leg_is_steered_along_the_line_on_the_chart() {
    let (mut b, id, _) = under_way(&[nm(0.0, 0.0), nm(0.0, 60.0), nm(0.0, 120.0)], &[nm(0.0, 0.0), nm(0.0, 30.0)]);
    let off = |b: &Boat| b.core.views.routes.guidance.as_ref().unwrap().xte_nm.abs() * 1852.0;
    assert!(off(&b) < 1.0, "{} m", off(&b));
    b.delete(id, 1);
    b.act(UiAction::RouteWaypointUndo);
    assert!(off(&b) < 1.0, "{} m", off(&b));
}

/// A better way to where the route led is no offer once it leads elsewhere.
#[test]
fn a_better_way_to_the_old_destination_is_not_offered() {
    use crate::nav::wxroute::Replanned;
    for edit_first in [true, false] {
        let (mut b, id, m) = under_way(&line(), &[nm(0.0, 0.0), nm(1.0, 0.0)]);
        let better = Replanned::Better(Box::new(planned("better", &[nm(1.0, 0.0), nm(9.0, 0.0)])), "sooner".into());
        b.core.replanning = true;
        if edit_first {
            b.drag(m[3], nm(6.0, 5.0));
        }
        b.core.take_replanned(id, Ok(better));
        if !edit_first {
            assert!(b.core.views.weather.reroute.is_some());
            b.drag(m[3], nm(6.0, 5.0));
        }
        assert_eq!(b.core.views.weather.reroute, None, "edit first: {edit_first}");
    }
}

/// She sails along her route, always for the mark shown, while the crew
/// change it. Kept beside her is a plain list of the marks she has rounded,
/// and from that alone it is known which one is next: after an edit the
/// first past those rounded. At the end of it she gets to the end.
fn sail_and_edit(seed: u64) {
    let mut dice = Dice(seed * 6_364_136_223 + 7);
    let points: Vec<_> = (0..5).map(|_| nm(dice.between(0.0, 6.0), dice.between(0.0, 6.0))).collect();
    let mut at = nm(-1.0, -1.0);
    let (mut b, id, marks) = under_way(&points, &[at]);
    // Those she was past already when she joined.
    let mut rounded: BTreeSet<_> = marks.into_iter().take_while(|m| Some(*m) != b.steering_to()).collect();
    // What Undo takes back: a move or not, what was rounded before
    // and after.
    let mut done: Vec<(bool, BTreeSet<uuid::Uuid>, BTreeSet<uuid::Uuid>)> = Vec::new();
    for step in 0..550 {
        let place = |b: &Boat, m| b.core.route_store.as_ref().unwrap().waypoints.get(m).unwrap().position;
        let list = b.marks(id);
        let to = b.steering_to();
        let to_at = to.map(|m| place(&b, m));
        let what = if step < 300 { dice.roll(24) } else { 23 };
        let ctx = format!("seed {seed} step {step} what {what}: {list:?} to {to:?}, rounded {rounded:?}, {:?}", b.core.route_follow);
        let marks_left = |m: &uuid::Uuid| list.contains(m);
        let (mut moved, mut as_before) = (false, false);
        let mut edited = None;
        match what {
            0 | 1 if list.len() < 9 => {
                b.add(nm(dice.between(0.0, 6.0), dice.between(0.0, 6.0)));
                edited = Some(rounded.clone());
            }
            2 if list.len() > 2 => {
                b.delete(id, dice.roll(list.len()));
                edited = Some(rounded.clone());
            }
            3 => {
                let m = dice.pick(&list).unwrap();
                b.drag(m, nm(dice.between(0.0, 6.0), dice.between(0.0, 6.0)));
                edited = Some(rounded.clone());
            }
            // (Two marks swapped are a route turned round.)
            4 | 5 if list.len() > 2 => {
                let index = dice.roll(list.len());
                let delta = if dice.roll(3) == 0 { 1 } else { -1 };
                b.act(UiAction::RouteWaypointMove { route_id: id, index, waypoint: list[index], delta });
                moved = b.marks(id) != list;
                edited = moved.then(|| rounded.clone());
            }
            6 | 7 if !done.is_empty() => {
                b.act(UiAction::RouteWaypointUndo);
                let (was_move, then, after) = done.pop().unwrap();
                moved = was_move;
                // Put back where she had been at it already.
                as_before = to.is_some_and(|m| then.contains(&m));
                let same = |m: &uuid::Uuid| after.contains(m) == rounded.contains(m);
                if list.iter().all(same) {
                    rounded = then;
                    moved = false;
                    as_before = true;
                }
            }
            _ => {
                let Some(mark) = to else { panic!("{ctx}") };
                let mark = place(&b, mark);
                let far = flat_m(at, mark) / 1852.0;
                let go = (0.3 / far.max(1e-9)).min(1.0);
                at = LatLon::new(at.lat + (mark.lat - at.lat) * go, short_way(at.lon + short_way(mark.lon - at.lon) * go));
                b.at(at);
                let now = b.steering_to().unwrap();
                let (was, is) = (list.iter().position(|m| Some(*m) == to).unwrap(), list.iter().position(|m| *m == now).unwrap());
                assert!(is >= was, "{ctx}: turned back while sailing");
                assert!(go < 1.0 || is > was || was + 1 == list.len(), "{ctx}: held at a mark she is on");
                let end = b.core.views.routes.guidance.as_ref().unwrap().finished;
                rounded.extend(&list[was..is + usize::from(end)]);
                continue;
            }
        }
        let list_now = b.marks(id);
        if list_now == list && what != 3 && what < 6 {
            continue;
        }
        // The mark she makes for, or has just reached, in another place is one
        // to go to.
        if !as_before && to.is_some_and(|m| list_now.contains(&m) && place(&b, m) != to_at.unwrap()) {
            rounded.remove(&to.unwrap());
        }
        // What comes after it is ahead, also what she was at once before.
        if let Some(k) = list_now.iter().position(|m| Some(*m) == to && !rounded.contains(m)) {
            rounded.retain(|m| !list_now[k..].contains(m));
        }
        if moved {
            // The first she has not rounded; the marks after it are ahead.
            let next = list_now.iter().position(|m| !rounded.contains(m) || (!marks_left(m) && rounded.is_empty())).unwrap_or(list_now.len());
            rounded = list_now[..next].iter().copied().collect();
        }
        // The end of the route is not passed, only reached; but like any mark
        // she is by, across the leg, it is behind her once another follows.
        if let (Some(m), Some(k)) = (to.filter(|m| list.last() == Some(m)), list_now.iter().position(|m| Some(*m) == to)) {
            if k > 0 && k + 1 < list_now.len() {
                let (from, mark) = (place(&b, list_now[k - 1]), place(&b, m));
                let east = mark.lat.to_radians().cos();
                let by = (mark.lat - from.lat) * (at.lat - mark.lat) + short_way(mark.lon - from.lon) * short_way(at.lon - mark.lon) * east * east;
                if by > 0.0 && b.steering_to() == Some(list_now[k + 1]) {
                    rounded.insert(m);
                }
            }
        }
        let mut next = list_now.iter().rposition(|m| rounded.contains(m)).map_or(0, |i| i + 1).min(list_now.len() - 1);
        // One she is on already is reached.
        let on_it = |m| {
            let off_nm = flat_m(at, place(&b, m)) / 1852.0;
            // Right on the circle a flat sea and a round one may differ.
            off_nm < 0.1 && (off_nm < 0.099 || b.steering_to() != Some(m))
        };
        while next + 1 < list_now.len() && on_it(list_now[next]) {
            next += 1;
        }
        assert_eq!(b.steering_to(), Some(list_now[next]), "{ctx}: now {list_now:?}");
        // One that came back behind her stays there.
        rounded.extend(&list_now[..next]);
        if b.core.views.routes.guidance.as_ref().is_some_and(|g| g.finished) {
            rounded.insert(list_now[next]);
        }
        if let Some(before) = edited {
            done.push((moved, before, rounded.clone()));
        }
    }
    let g = b.core.views.routes.guidance.as_ref().unwrap();
    assert!(g.finished, "seed {seed}: did not get to the end: {g:?}");
}

#[test]
fn whatever_is_done_to_her_route_she_sails_all_of_it_in_order() {
    (1..=60).for_each(sail_and_edit);
}

#[test]
#[ignore = "the same for longer"]
fn whatever_is_done_to_her_route_for_longer() {
    (100..4000).for_each(sail_and_edit);
}

/// A mark is held while the GPS falls silent: the strip may not go on showing
/// the bearing and distance of a minute ago as if they were live.
#[test]
fn a_held_mark_does_not_freeze_the_guidance() {
    let (mut b, _, m) = under_way(&line(), &[nm(0.0, 0.0), nm(1.0, 0.0)]);
    b.core.route_drag_begin(m[3]);
    b.core.route_drag_move(nm(9.0, 1.0));
    b.at(nm(2.0, 0.0));
    let shown = b.core.views.routes.guidance.as_ref().map(|g| g.dtw_nm);
    b.silence(60);
    let silent = b.core.views.routes.guidance.as_ref().map(|g| g.dtw_nm);
    assert!(shown.is_none_or(|d| (d - 1.0).abs() < 0.01) && silent.is_none(), "a mile off: {shown:?}, no GPS: {silent:?}");
}

/// She rounds a hairpin mark while a mark far ahead is held.
#[test]
fn a_hairpin_rounded_while_a_mark_is_held() {
    let points = [nm(0.0, 0.0), nm(3.0, 0.0), nm(0.0, 1.0), nm(-3.0, 1.0)];
    let (mut b, _, m) = under_way(&points, &[nm(0.0, 0.0), nm(2.7, 0.0)]);
    b.core.route_drag_begin(m[3]);
    b.core.route_drag_move(nm(-3.0, 2.0));
    for p in [nm(2.95, 0.0), nm(3.0, 0.0), nm(2.7, 0.1)] {
        b.at(p);
    }
    b.core.route_drag_end();
    b.at(nm(2.4, 0.2));
    assert_eq!(b.steering_to(), Some(m[2]));
}

/// One wild position, eight miles off, and the next is right again.
#[test]
fn one_wild_position_does_not_pass_marks() {
    let points = [nm(0.0, 0.0), nm(3.0, 0.0), nm(3.0, 3.0), nm(6.0, 3.0), nm(6.0, 6.0)];
    let (mut b, _, m) = under_way(&points, &[nm(0.0, 0.0), nm(1.0, 0.0)]);
    b.at_once(nm(8.0, 8.0));
    assert!(b.core.views.routes.guidance.is_none() && b.core.views.routes.guidance_waiting.is_some(), "it says so");
    b.at_once(nm(1.01, 0.0));
    assert_eq!(b.steering_to(), Some(m[1]), "three marks lie ahead of her");
    // One that stays is where she is: the GPS had been wrong before.
    b.at_once(nm(1.0, 2.0));
    b.core.steady.later(12);
    b.at_once(nm(1.0, 2.0));
    assert_eq!(b.steering_to(), Some(m[1]));
}

/// At the end of the route she sails on into the harbour.
#[test]
fn a_route_completed_does_not_call_her_back() {
    let (mut b, _, _) = under_way(&line(), &[nm(0.0, 0.0), nm(3.0, 0.0), nm(6.0, 0.0), nm(9.0, 0.0)]);
    assert!(b.core.views.routes.guidance.as_ref().unwrap().finished);
    b.at(nm(9.3, 0.0));
    let g = b.core.views.routes.guidance.clone();
    assert!(g.as_ref().is_none_or(|g| g.finished), "{g:?}");
}

/// The destination is taken out of the route on the last leg.
#[test]
fn the_destination_deleted_does_not_call_her_back() {
    let (mut b, id, _) = under_way(&line(), &[nm(0.0, 0.0), nm(3.0, 0.0), nm(6.0, 0.0), nm(8.0, 0.0)]);
    b.delete(id, 3);
    b.at(nm(8.1, 0.0));
    let g = b.core.views.routes.guidance.clone();
    assert!(g.as_ref().is_none_or(|g| g.finished), "{g:?}");
}

/// The better way begins where she was when it was looked for; its first
/// tack is away from the one she is on, and it is taken ten minutes later.
#[test]
fn a_better_way_does_not_send_her_back_to_where_she_was() {
    use crate::nav::wxroute::Replanned;
    let (mut b, id, _) = under_way(&line(), &[nm(0.0, 0.0), nm(1.0, 0.0)]);
    let new = planned("better", &[nm(1.0, 0.0), nm(2.0, -3.0), nm(9.0, 0.0)]);
    b.core.replanning = true;
    b.core.take_replanned(id, Ok(Replanned::Better(Box::new(new), "sooner".into())));
    // On the other tack, 45 degrees; the new leg lies 288.
    b.at(nm(1.7, 0.7));
    b.act(UiAction::RerouteTake);
    let g = b.core.views.routes.guidance.clone().unwrap();
    let followed = b.core.route_follow.as_ref().unwrap().route_id;
    assert_eq!(g.to, b.marks(followed)[1], "{g:?}");
}

/// A sharp turn, cut on the inside just outside the circle.
#[test]
fn a_sharp_turn_cut_inside() {
    let points = [nm(0.0, 0.0), nm(3.0, 0.0), nm(0.0, 1.0), nm(-3.0, 1.0)];
    let (mut b, _, m) = under_way(&points, &[nm(0.0, 0.0), nm(2.7, 0.0), nm(2.88, 0.03), nm(2.7, 0.1), nm(1.5, 0.5), nm(0.0, 1.0), nm(-1.0, 1.0)]);
    b.at(nm(-1.1, 1.0));
    assert_eq!(b.steering_to(), Some(m[3]), "{:?}", b.core.views.routes.guidance);
}

/// Out and home again: the first mark of the way home lies beside the way
/// out. She tacks through its circle, and still goes round the far one.
#[test]
fn a_mark_for_the_way_home_does_not_skip_the_far_one() {
    let points = [nm(0.0, 0.0), nm(5.0, 0.0), nm(2.0, 0.05), nm(-2.0, 0.5)];
    let (mut b, _, m) = under_way(&points, &[nm(0.0, 0.0), nm(1.5, -0.3), nm(2.2, 0.4), nm(1.95, 0.05), nm(2.0, 0.05), nm(4.0, 0.2)]);
    assert_eq!(b.steering_to(), Some(m[1]));
    b.at(nm(5.0, 0.05));
    assert_eq!(b.steering_to(), Some(m[2]));
}

/// Abeam of a mark, 0.2 miles off; it is put a cable back; she sails on.
#[test]
fn a_mark_moved_a_little_back_does_not_hold_her_for_good() {
    let points = [nm(0.0, 0.0), nm(3.0, 0.0), nm(6.0, -3.0), nm(9.0, -3.0)];
    let (mut b, _, m) = under_way(&points, &[nm(0.0, 0.0), nm(1.0, -0.1), nm(2.98, -0.2)]);
    b.drag(m[1], nm(2.9, 0.0));
    for p in [nm(3.2, -0.3), nm(4.5, -1.6), nm(6.0, -3.0), nm(7.0, -3.0)] {
        b.at(p);
    }
    assert_eq!(b.steering_to(), Some(m[3]), "{:?}", b.core.views.routes.guidance);
}

/// The copy of the server's route, with these places, followed so far.
fn fetched_again(first: &[LatLon], sailed: &[LatLon], then: &[LatLon]) -> (usize, Option<LatLon>) {
    use super::plans::RouteNetEvent;
    use crate::nav::model::{Route, Waypoint};
    let mut b = Boat::new();
    let rid = uuid::Uuid::new_v4();
    let fetched = |points: &[LatLon]| {
        let mut r = Route::new("theirs");
        r.id = rid;
        let marks: Vec<_> = points.iter().enumerate().map(|(i, p)| Waypoint::new(format!("WP {}", i + 1), p.lat, p.lon)).collect();
        r.waypoints = marks.iter().map(|w| w.id).collect();
        RouteNetEvent::Fetched(vec![(r, marks)])
    };
    let tx = b.core.route_net_sender();
    for points in [&first[..2], first] {
        tx.send(fetched(points)).unwrap();
        b.core.poll();
    }
    let copy = b.core.route_store.as_ref().unwrap().routes().find(|r| r.name.ends_with("(Signal K)")).unwrap().id;
    b.at(sailed[0]);
    b.act(UiAction::RouteActivate { route_id: copy });
    sailed.iter().for_each(|p| b.at(*p));
    tx.send(fetched(then)).unwrap();
    b.core.poll();
    b.at(*sailed.last().unwrap());
    let to = b.steering_to().unwrap();
    let at = b.core.route_store.as_ref().unwrap().waypoints.get(to).unwrap().position;
    (b.marks(copy).iter().position(|m| *m == to).unwrap(), Some(at))
}

#[test]
fn two_marks_behind_her_swapped_on_the_server() {
    let p: Vec<_> = (0..5).map(|k| nm(3.0 * k as f64, (k % 2) as f64)).collect();
    let (i, at) = fetched_again(&p, &[p[0], p[1], p[2], nm(7.5, 0.5)], &[p[0], p[2], p[1], p[3], p[4]]);
    assert_eq!((i, at), (3, Some(p[3])));
}

#[test]
fn turned_round_on_the_server() {
    let p: Vec<_> = (0..4).map(|k| nm(3.0 * k as f64, (k % 2) as f64)).collect();
    let back: Vec<_> = p.iter().rev().copied().collect();
    let (_, at) = fetched_again(&p, &[p[0], p[1], nm(4.5, 0.5)], &back);
    assert_eq!(at, Some(p[1]), "back along the leg she is on");
}

/// 120 miles along 56 N: the line drawn and checked is the parallel, course
/// 090. Steered by the bearing shown she stays on it.
#[test]
fn the_bearing_shown_keeps_her_on_the_line() {
    let points = [nm(0.0, 0.0), nm(0.0, 120.0)];
    let (mut b, _, _) = under_way(&points, &[nm(0.0, 0.0), nm(0.0, 0.2)]);
    let (mut at, mut worst) = (nm(0.0, 0.2), 0f64);
    let first = b.core.views.routes.guidance.as_ref().unwrap().btw_deg;
    for _ in 0..119 {
        let g = b.core.views.routes.guidance.clone().unwrap();
        worst = worst.max((at.lat - 56.0).abs() * 60.0);
        let c = g.btw_deg.to_radians();
        at = LatLon::new(at.lat + c.cos() / 60.0, at.lon + c.sin() / 60.0 / at.lat.to_radians().cos());
        b.at(at);
    }
    assert!(worst < 0.1, "bearing {first:.1}, {worst:.2} miles off the parallel");
}

/// The random trips in other waters: both sides of the date line, the
/// equator, south, and far north.
#[test]
fn the_same_trips_in_other_waters() {
    let mut failed = Vec::new();
    for (lat, lon) in [(0.0, 179.97), (-17.0, 179.95), (-0.05, -0.05), (-45.0, 170.0), (70.0, 179.9), (78.0, 15.0)] {
        let bad = (1..=60).filter(|&seed| {
            std::panic::catch_unwind(|| {
                WATERS.with(|b| b.set(LatLon::new(lat, lon)));
                sail_and_edit(seed);
            }).is_err()
        }).collect::<Vec<_>>();
        if !bad.is_empty() { failed.push((lat, lon, bad)); }
    }
    WATERS.with(|b| b.set(HERE));
    assert!(failed.is_empty(), "{failed:?}");
}

/// Passing her marks up to half a mile wide, she is given each in turn,
/// whatever is done meanwhile to a mark far ahead or far behind, or to
/// another route. (No turn is sharper than square.)
#[test]
fn marks_passed_wide_while_others_are_edited() {
    for seed in 1..=300u64 {
        let mut dice = Dice(seed * 6_364_136_223 + 11);
        let points: Vec<_> = (0..8).map(|k| nm(3.0 * k as f64, dice.between(-1.0, 1.0))).collect();
        let (mut b, id, m) = under_way(&points, &[points[0]]);
        for step in 0..100 {
            let north = 0.2 * step as f64 + 0.1;
            let k = (north / 3.0) as usize + 1;
            // Between this mark's line and the last one's, clear of both.
            if k > 5 { break; }
            let part = north - 3.0 * (k - 1) as f64;
            let e = |i: usize| (points[i].lon - points[0].lon) * 60.0 * points[0].lat.to_radians().cos() + 0.0;
            let on = e(k - 1) + (e(k) - e(k - 1)) * part / 3.0;
            let east = on + dice.between(-0.5, 0.5);
            let first = (points[0].lon - HERE.lon) * 60.0 * HERE.lat.to_radians().cos();
            b.at(nm(north, first + east));
            match dice.roll(6) {
                0 => b.drag(m[7], nm(21.0, dice.between(-1.0, 1.0))),
                1 => b.add(nm(24.0, dice.between(-1.0, 1.0))),
                2 if b.marks(id).len() > 8 => b.delete(id, 8),
                3 if b.core.views.routes.undo.is_some() => b.act(UiAction::RouteWaypointUndo),
                _ => {}
            }
            if (0.6..2.4).contains(&part) {
                assert_eq!(b.steering_to(), Some(m[k]), "seed {seed} step {step} mark {k}");
                let g = b.core.views.routes.guidance.as_ref().unwrap();
                let off = (on - east) * -1.0;
                assert!((g.xte_nm - off * (1.0 / (1.0 + ((e(k) - e(k - 1)) / 3.0).powi(2)).sqrt())).abs() < 0.01, "seed {seed}: {} for {off}", g.xte_nm);
            }
        }
    }
}

/// The mark she makes for is dragged in another route that shares it, and
/// that route is deleted: she goes to the mark where it now is.
#[test]
fn a_mark_shared_with_another_route() {
    let mut b = Boat::new();
    let (one, two) = (b.draw(&line()), b.draw(&[HERE]));
    let m = b.marks(one);
    b.core.edit_route(two, |r| { r.waypoints = vec![m[2], m[1]]; true });
    b.at(HERE);
    b.act(UiAction::RouteActivate { route_id: one });
    b.at(nm(1.0, 0.0));
    b.act(UiAction::RouteEdit { route_id: Some(two) });
    b.drag(m[1], nm(0.5, 0.5));
    assert_eq!(b.steering_to(), Some(m[1]));
    b.act(UiAction::RouteDelete { route_id: two });
    assert_eq!(b.steering_to(), Some(m[1]));
    b.at(nm(0.5, 0.5));
    assert_eq!(b.steering_to(), Some(m[2]));
}

/// A weather route is made 16 miles longer by hand, far ahead: the arrival
/// planned for the end of the short one is not that of the long one.
#[test]
fn a_detour_ahead_does_not_keep_the_old_arrival() {
    use crate::nav::model::{LegPlan, PointOfSail, TackState};
    let mut p = planned("wx", &line());
    let start = chrono::Utc::now();
    for (i, leg) in p.route.legs.iter_mut().enumerate() {
        leg.plan = Some(LegPlan {
            eta: start + chrono::Duration::minutes(30 * (i as i64 + 1)),
            twa_deg: 90.0, tws_kt: 12.0, point_of_sail: PointOfSail::BeamReach, expected_stw_kt: 6.0, tack_state: TackState::Port,
        });
    }
    let mut b = Boat::new();
    b.core.ensure_route_store();
    let id = p.route.id;
    let store = b.core.route_store.as_mut().unwrap();
    p.waypoints.into_iter().for_each(|w| { store.waypoints.insert(w); });
    store.upsert_route(p.route).unwrap();
    b.at(HERE);
    b.act(UiAction::RouteActivate { route_id: id });
    b.act(UiAction::RouteEdit { route_id: Some(id) });
    let before = b.core.views.routes.guidance.clone().unwrap();
    // A mark eight miles to the side, put into the second leg.
    let extra = b.draw(&[nm(4.5, 8.0)]);
    let far = b.marks(extra)[0];
    b.core.edit_route(id, |r| { r.waypoints.insert(2, far); true });
    let after = b.core.views.routes.guidance.clone().unwrap();
    assert!(after.dtg_nm > before.dtg_nm + 13.0, "{} {}", before.dtg_nm, after.dtg_nm);
    assert!(after.dest_plan_eta.is_none() || after.dest_plan_eta > before.dest_plan_eta, "{} NM more, arrival still {:?}", after.dtg_nm - before.dtg_nm, after.dest_plan_eta);
}

/// Manx is started again under way: the route goes on from where she had
/// got to, and what she has sailed of it is shown as done.
#[test]
fn a_followed_route_goes_on_after_a_restart() {
    let points = [nm(0.0, 0.0), nm(3.0, 0.0), nm(3.0, 3.0), nm(0.0, 3.0)];
    let (mut b, id, m) = under_way(&points, &[nm(0.0, 0.0), nm(3.0, 0.0), nm(3.0, 3.0), nm(2.0, 3.0)]);
    let sailed = |b: &Boat| {
        let r = b.core.routes_display().into_iter().find(|r| r.is_active).unwrap();
        (r.active_leg, r.abeam)
    };
    let sailed_leg = |b: &Boat| sailed(b).0;
    b.restart();
    // Before the GPS has spoken.
    assert_eq!((b.steering_to(), sailed(&b)), (Some(m[3]), (Some(2), None)));
    b.at(nm(1.5, 3.1));
    assert_eq!(b.steering_to(), Some(m[3]));
    let (leg, abeam) = sailed(&b);
    assert!(leg == Some(2) && flat_m(abeam.unwrap(), nm(1.5, 3.0)) < 10.0, "{abeam:?}");

    // Done: all of it is, and nothing is left to go on with.
    b.at(nm(0.0, 3.0));
    assert_eq!(sailed(&b), (Some(3), None));
    b.restart();
    assert_eq!(b.steering_to(), None);

    // Short of the first mark it is still the first she goes to; and a route
    // that was stopped stays so.
    b.act(UiAction::RouteActivate { route_id: id });
    b.at(nm(-1.0, 0.0));
    b.restart();
    assert_eq!((b.steering_to(), sailed_leg(&b)), (Some(m[0]), None));
    b.at(nm(-0.9, 0.0));
    assert_eq!(b.steering_to(), Some(m[0]));
    b.act(UiAction::RouteDeactivate);
    b.restart();
    assert_eq!(b.steering_to(), None);
}
