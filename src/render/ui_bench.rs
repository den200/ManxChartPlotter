//! The interface on a screen of any size, without one: what is written
//! where, and what a tap on it does. For the tests.

use super::ui::{UiAction, UiState, Views};
use super::{camera::Camera, chart_view::ChartView};
use egui::{pos2, vec2, Event, PointerButton, Pos2, Rect};

pub const TABLET: [f32; 2] = [1280.0, 800.0];
pub const PHONE: [f32; 2] = [390.0, 844.0];
pub const PHONE_SIDEWAYS: [f32; 2] = [844.0, 390.0];

pub struct Bench {
    ctx: egui::Context,
    screen: Rect,
    pub views: Views,
    /// The words of the last frame, where they stand, and the part of the
    /// screen they may show in.
    words: Vec<(String, Rect, Rect)>,
    /// The same, line by line.
    lines: Vec<(String, Rect)>,
}

impl Bench {
    /// A screen this big, the notice of the first start accepted.
    pub fn new(size: [f32; 2]) -> Self {
        let ctx = egui::Context::default();
        super::ui::style(&ctx);
        let mut views = Views::default();
        views.safety.notice_accepted = u32::MAX;
        Self { ctx, screen: Rect::from_min_size(Pos2::ZERO, size.into()), views, words: Vec::new(), lines: Vec::new() }
    }

    fn state(&self) -> UiState<'static> {
        let at = crate::geo::LatLon::new(42.34, -70.95);
        let (x, y) = super::Projection::to_mercator(at.lat, at.lon);
        let camera = Camera::new(x, y, 10.0, self.screen.width(), self.screen.height());
        UiState::empty(ChartView { camera, ppp: 1.0 })
    }

    fn frame(&mut self, events: Vec<Event>) -> Vec<UiAction> {
        let state = self.state();
        self.show(&state, events)
    }

    /// One frame with these events.
    pub fn show(&mut self, state: &UiState<'_>, events: Vec<Event>) -> Vec<UiAction> {
        let input = egui::RawInput { screen_rect: Some(self.screen), events, ..Default::default() };
        let mut actions = Vec::new();
        let (views, fleet) = (&mut self.views, crate::signalk::Fleet::default());
        let output = self.ctx.run(input, |ctx| super::ui_panels::build(ctx, state, views, &fleet, &mut actions));
        self.words.clear();
        self.lines.clear();
        for shape in &output.shapes {
            collect(&shape.shape, shape.clip_rect, &mut self.words, &mut self.lines);
        }
        actions
    }

    /// Frames enough for windows to have found their size.
    pub fn settle(&mut self) {
        for _ in 0..4 {
            self.frame(Vec::new());
        }
    }

    pub fn tap_at(&mut self, at: Pos2) -> Vec<UiAction> {
        let button = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Default::default() };
        // As a finger does it: there and down at once, and gone afterwards.
        let mut actions = self.frame(vec![Event::PointerMoved(at), button(true)]);
        actions.extend(self.frame(vec![button(false), Event::PointerGone]));
        self.settle();
        actions
    }

    /// Where these words can be seen.
    pub fn find(&self, text: &str) -> Option<Rect> {
        self.words.iter().find(|(t, r, clip)| t.trim() == text && clip.contains(r.center())).map(|(_, r, _)| *r)
    }

    pub fn tap(&mut self, text: &str) -> Vec<UiAction> {
        let at = self.find(text).unwrap_or_else(|| panic!("no \"{text}\" on the screen: {:?}", self.seen()));
        self.tap_at(at.center())
    }

    /// Scroll what is under these words until those come into sight.
    pub fn scroll_to(&mut self, over: &str, text: &str) {
        let at = self.find(over).unwrap_or_else(|| panic!("no \"{over}\" on the screen: {:?}", self.seen())).center();
        for _ in 0..40 {
            if self.find(text).is_some() {
                return;
            }
            let wheel = Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, -30.0), modifiers: Default::default() };
            self.frame(vec![Event::PointerMoved(at), wheel]);
            self.settle();
        }
        panic!("no \"{text}\" below \"{over}\"");
    }

    pub fn type_text(&mut self, text: &str) -> Vec<UiAction> {
        let actions = self.frame(vec![Event::Text(text.into())]);
        self.settle();
        actions
    }

    pub fn seen(&self) -> Vec<&str> {
        self.words.iter().filter(|(_, r, clip)| clip.contains(r.center())).map(|w| w.0.as_str()).collect()
    }

    /// What is cut off at a side, and the windows that reach past the screen.
    pub fn cut_off(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .words
            .iter()
            .filter(|(_, r, clip)| clip.is_positive() && r.intersects(clip.expand2(vec2(1e4, 0.0))))
            .filter(|(_, r, clip)| {
                let shown = clip.intersect(self.screen);
                r.left() < shown.left() - 1.0 || r.right() > shown.right() + 1.0
            })
            .map(|(t, r, _)| format!("\"{t}\" at {:.0}–{:.0}", r.left(), r.right()))
            .collect();
        self.ctx.memory(|m| {
            for layer in m.layer_ids().filter(|l| m.areas().is_visible(l)) {
                if let Some(r) = m.area_rect(layer.id).filter(|r| !self.screen.expand(1.0).contains_rect(*r)) {
                    out.push(format!("a window at {r:?}"));
                }
            }
        });
        out
    }

    /// Words written over other words.
    pub fn piled_up(&self) -> Vec<String> {
        let seen: Vec<(&str, Rect)> = self
            .lines
            .iter()
            .map(|(t, r)| (t.as_str(), r.intersect(self.screen)))
            .filter(|(t, r)| r.is_positive() && !t.trim().is_empty())
            .collect();
        let mut out = Vec::new();
        for (i, (a, ra)) in seen.iter().enumerate() {
            for (b, rb) in &seen[i + 1..] {
                let both = ra.intersect(*rb);
                if both.width() > 3.0 && both.height() > 3.0 {
                    out.push(format!("\"{a}\" and \"{b}\" at {both:?}"));
                }
            }
        }
        out
    }

    pub fn corner(&self) -> Pos2 {
        pos2(self.screen.left() + 3.0, self.screen.top() + 3.0)
    }
}

fn collect(shape: &egui::Shape, clip: Rect, out: &mut Vec<(String, Rect, Rect)>, lines: &mut Vec<(String, Rect)>) {
    match shape {
        egui::Shape::Text(t) => {
            out.push((t.galley.text().to_string(), t.galley.rect.translate(t.pos.to_vec2()), clip));
            for row in &t.galley.rows {
                let words = row.glyphs.iter().map(|g| g.chr).collect::<String>();
                let ink = row.glyphs.iter().fold(Rect::NOTHING, |r, g| r.union(g.logical_rect()));
                lines.push((words, ink.translate(t.pos.to_vec2()).intersect(clip)));
            }
        }
        egui::Shape::Vec(v) => v.iter().for_each(|s| collect(s, clip, out, lines)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREENS: [[f32; 2]; 4] = [TABLET, [800.0, 480.0], PHONE, PHONE_SIDEWAYS];

    fn place() -> super::super::ui::PlaceRow {
        super::super::ui::PlaceRow {
            name: "Marblehead Harbor".into(),
            about: "Sea area · 12.3 NM from the boat".into(),
            at: crate::geo::LatLon::new(42.5, -70.85),
        }
    }

    /// Search, type, tap: no tap on the field first, and the whole row is
    /// the place.
    #[test]
    fn a_place_is_typed_at_once_and_its_whole_row_opens_it() {
        for size in SCREENS {
            let mut b = Bench::new(size);
            b.views.search.started = true;
            b.settle();
            b.tap("Where to?");
            assert_eq!(b.type_text("marble"), [UiAction::PlaceSearch], "{size:?}");
            assert_eq!(b.views.search.query, "marble");
            b.views.search.results = vec![place()];
            b.settle();
            let row = b.find("Marblehead Harbor\nSea area · 12.3 NM from the boat").expect("the row");
            let actions = b.tap_at(row.right_bottom() - vec2(2.0, 2.0));
            assert_eq!(actions, [UiAction::PlaceShow { index: 0 }], "{size:?}");
        }
    }

    /// The answer to "where to?": when, two warnings and Follow. What can
    /// sink the boat is never folded away, however much of it there is.
    #[test]
    fn a_plan_is_short_until_its_details_are_asked_for() {
        let grave = "THIS ROUTE GOES AGAINST THE TRAFFIC IN A SHIPPING LANE, near 42°21.0'N 70°54.0'W";
        let warnings = [grave, "A bridge must open for you", "Goes through a lock", "Too little wind to sail part of the route"];
        for size in SCREENS {
            let mut b = Bench::new(size);
            let route_id = uuid::Uuid::from_u128(7);
            b.views.weather.planned = Some(super::super::ui::PlannedView {
                route_id,
                headline: "Arrive 18:57 · 25 min".into(),
                warnings: warnings.map(String::from).to_vec(),
                about: "3.2 NM, 5 waypoints".into(),
                details: false,
                name: "Sail to Marblehead".into(),
                suggested: "Sail to Marblehead".into(),
            });
            b.settle();
            assert!(b.find("Arrive 18:57 · 25 min").is_some(), "{size:?}: {:?}", b.seen());
            assert!(b.find(warnings[1]).is_some() && b.find(warnings[2]).is_none(), "{size:?}");
            assert!(b.find("Save").is_none());
            assert_eq!(b.cut_off(), Vec::<String>::new(), "{size:?}");
            b.tap("Details (2 more warnings)");
            assert!(b.find(warnings[3]).is_some(), "{size:?}: {:?}", b.seen());
            assert!(b.find("Save").is_some(), "{size:?}: {:?}", b.seen());
            assert_eq!(b.cut_off(), Vec::<String>::new(), "{size:?}");
            let follow = b.tap("Follow");
            assert_eq!(follow, [UiAction::RouteActivate { route_id }, UiAction::PlanDismiss], "{size:?}");
        }
        let capitals = super::super::ui::PlannedView {
            route_id: uuid::Uuid::nil(),
            headline: String::new(),
            warnings: vec![grave.into(), grave.into(), grave.into(), "A lock".into()],
            about: String::new(),
            details: false,
            name: String::new(),
            suggested: String::new(),
        };
        assert_eq!(capitals.first_warnings(), 3);
    }

    /// Tapping the chart instead: the window makes way and the next tap is
    /// the answer.
    #[test]
    fn where_to_can_be_answered_on_the_chart() {
        let mut b = Bench::new(PHONE);
        b.views.search.started = true;
        b.settle();
        b.tap("Where to?");
        assert_eq!(b.tap("Tap it on the chart"), [UiAction::DismissPick]);
        assert!(!b.views.search.open);
        assert!(b.find("Tap where you want to go").is_some(), "{:?}", b.seen());
    }

    /// What the weather has to say is read in full: the MOB button does not
    /// stand on it.
    #[test]
    fn the_mob_button_does_not_cover_the_weather_message() {
        for size in SCREENS {
            let mut b = Bench::new(size);
            b.views.sheet.show = true;
            b.settle();
            let mob = b.find("MOB").expect("the button").expand2(vec2(10.0, 12.0));
            let text = b.find("No forecast here yet. Press \"Update here\".").expect("the message");
            assert!(!mob.intersects(text), "{size:?}: {mob:?} on {text:?}");
        }
    }

    #[test]
    fn the_first_notice_can_be_accepted_on_any_screen_whatever_was_tapped_first() {
        for size in SCREENS {
            let mut b = Bench::new(size);
            b.views.safety.notice_accepted = 0;
            b.settle();
            b.tap_at(b.corner());
            assert_eq!(b.views.safety.notice_accepted, 0);
            let actions = b.tap("I understand");
            assert_eq!(actions, [UiAction::SafetyChanged], "{size:?}");
            assert!(b.find("I understand").is_none(), "{size:?}");
        }
    }

    fn tap_in(b: &mut Bench, state: &UiState<'_>, at: Pos2) -> Vec<UiAction> {
        let button = |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Default::default() };
        let mut actions = b.show(state, vec![Event::PointerMoved(at), button(true)]);
        actions.extend(b.show(state, vec![button(false), Event::PointerGone]));
        (0..4).for_each(|_| drop(b.show(state, Vec::new())));
        actions
    }

    /// Reading in the recovery guide while an alarm rings: Silence still
    /// silences, and the alarm is still to be read.
    #[test]
    fn nothing_that_is_touched_hides_an_alarm() {
        for size in SCREENS {
            let mut b = Bench::new(size);
            b.views.safety.guide_open = true;
            (0..5).for_each(|_| b.settle());
            let mut state = b.state();
            state.alarms = vec![super::super::ui_safety::AlarmLine { title: "Shallow water", message: "2.1 m under the keel".into(), acknowledged: false }];
            (0..4).for_each(|_| drop(b.show(&state, Vec::new())));
            let silence = b.find("Silence").unwrap().center();
            if let Some(text) = b.find("At once").map(|r| r.center()) {
                tap_in(&mut b, &state, text);
            }
            assert!(matches!(tap_in(&mut b, &state, silence)[..], [UiAction::AlarmsSilence]), "{size:?}");
        }
    }

    /// A window dragged into the corner of the MOB button lies under it.
    #[test]
    fn no_window_can_be_dragged_over_mob() {
        let windows: [(&str, fn(&mut Views)); 5] = [
            ("Charts", |v| v.shop.open = true),
            ("Boat", |v| v.boat.open = true),
            ("Display", |v| v.display.open = true),
            ("Logbook", |v| v.logbook.open = true),
            ("Man overboard — recovery", |v| v.safety.guide_open = true),
        ];
        for size in [TABLET, [1024.0, 600.0], [800.0, 480.0]] {
            for (title, open) in windows {
                let mut b = Bench::new(size);
                b.settle();
                let mob = b.find("MOB").unwrap().center();
                let state = b.state();
                open(&mut b.views);
                (0..6).for_each(|_| drop(b.show(&state, Vec::new())));
                let from = b.find(title).unwrap().center();
                let to = pos2(from.x - 200.0, size[1] + 50.0);
                let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() };
                b.show(&state, vec![Event::PointerMoved(from), button(from, true)]);
                for i in 1..=10 {
                    b.show(&state, vec![Event::PointerMoved(from + (to - from) * (i as f32 / 10.0))]);
                }
                b.show(&state, vec![button(to, false), Event::PointerGone]);
                (0..4).for_each(|_| drop(b.show(&state, Vec::new())));
                assert!(matches!(tap_in(&mut b, &state, mob)[..], [UiAction::MobMark]), "{title} {size:?}");
            }
        }
    }

    /// Every window, on every screen: nothing past a side, where no finger
    /// can bring it back.
    #[test]
    fn no_window_is_cut_off_at_the_side() {
        let windows: [(&str, fn(&mut Views)); 13] = [
            ("chart", |_| {}),
            ("charts", |v| v.shop.open = true),
            ("connection", |v| v.instruments.open = true),
            ("boat", |v| v.boat.open = true),
            ("display", |v| v.display.open = true),
            ("alarms", |v| v.safety.open = true),
            ("anchor", |v| v.safety.anchor_open = true),
            ("guide", |v| v.safety.guide_open = true),
            ("log", |v| v.logbook.open = true),
            ("routes", |v| v.routes.open = true),
            ("weather", |v| v.sheet.show = true),
            ("weather with news", |v| {
                v.sheet.show = true;
                v.sheet.status = "The forecast could not be fetched just now: the server is busy. Try again in a minute.".into();
                v.wind.status = "The wind forecast could not be fetched".into();
            }),
            ("where to", |v| {
                v.search.open = true;
                v.search.results = vec![place()];
            }),
        ];
        let mut bad = Vec::new();
        for size in SCREENS {
            for (name, open) in windows {
                let mut b = Bench::new(size);
                open(&mut b.views);
                b.settle();
                if name == "where to" {
                    b.tap("From the boat, now");
                }
                if name == "boat" {
                    b.scroll_to("Draft", "Advanced");
                    b.tap("Advanced");
                }
                let cut = b.cut_off();
                if !cut.is_empty() {
                    bad.push(format!("{name} on {size:?}: {}", cut.join(", ")));
                }
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    /// The windows with something in them: long names, many of them, a
    /// question standing. Empty they fitted; bought charts did not.
    fn filled(v: &mut Views, state: &mut UiState) {
        use super::super::ui::{FreeRow, PendingDownload};
        use super::super::ui_logbook::{DayDetail, DayRow};
        use super::super::ui_routes::{RouteRow, RouteWaypointRow};
        use crate::shop::types::{Chart, Quantity, Slot};
        v.shop.signed_in = true;
        v.shop.email = "skipper@example-harbour.dk".into();
        v.shop.system_name = Some("saloon-raspberry".into());
        v.shop.systems = vec!["saloon-raspberry".into(), "sgl0123abcd".into(), "chart-table-laptop".into()];
        v.shop.status = "The shop's answer could not be read. Try again in a minute, or sign in again.".into();
        v.shop.charts = (0..6)
            .map(|i| Chart {
                id: i.to_string(),
                name: "Denmark, Kattegat and the Western Baltic vector charts 2026".into(),
                purchased: "2026-05-01".into(),
                expires: "2027-05-01".into(),
                expired: i == 2,
                edition: crate::shop::types::Edition { year: 2026, major: 12, minor: 3 },
                max_slots: 2,
                quantities: vec![Quantity {
                    id: "q".into(),
                    slots: vec![Slot { assigned_system: "chart-table-laptop".into(), ..Default::default() }],
                }],
                ..Default::default()
            })
            .collect();
        v.shop.grants.insert("1".into(), "Answered: this chart set is ready, 214 MB to download".into());
        v.shop.pending = Some(PendingDownload {
            chart_id: "1".into(),
            chart_name: "Denmark, Kattegat and the Western Baltic vector charts 2026".into(),
            because: "A newer edition is out.".into(),
            new_slot: true,
            slot_note: Some("This uses one of 2 licence slots, for good.".into()),
            understood: false,
            accepted: false,
        });
        v.free.folder = "/home/skipper/.local/share/manx/charts/noaa".into();
        v.free.status = "Download failed: the server did not answer for a minute".into();
        let newer = crate::shop::noaa::Remote { size: 214_000_000, last_modified: "b".into() };
        let have = crate::shop::noaa::Installed { downloaded: "2026-12-01".into(), last_modified: "a".into() };
        v.free.rows = [("MA", "Massachusetts"), ("PO", "Pacific islands"), ("NC", "North Carolina"), ("NY", "New York")]
            .into_iter()
            .enumerate()
            .map(|(i, (code, name))| FreeRow {
                code,
                name,
                remote: Some(newer.clone()),
                installed: (i < 2).then(|| have.clone()),
            })
            .collect();
        v.free.active = Some(("NC".into(), 100_000_000, 214_000_000));
        v.free.confirm_remove = Some("PO".into());
        v.charts.at = "/home/skipper/very/long/way/down/to/the/charts/of/denmark".into();
        v.charts.scanned = Some(v.charts.at.clone());
        v.charts.entries = vec!["oeuSENC-DK-2026-12-3-base-hp".into(); 9];
        v.charts.cells = 600;
        v.charts.cells_partial = true;

        let id = |n| uuid::Uuid::from_u128(n);
        let waypoints: Vec<_> = (0..7)
            .map(|i| RouteWaypointRow {
                id: id(100 + i),
                name: "WP 12".into(),
                lat: 42.5,
                lon: -170.85,
                leg: (i > 0).then_some((123.45, 279.0)),
            })
            .collect();
        v.routes.rows = (0..3)
            .map(|i| RouteRow {
                id: id(i),
                name: if i == 1 { "Outer way".into() } else { "Sail to Marblehead Harbor and back by the outer way".into() },
                legs: 6,
                distance_nm: 1234.5,
                active: i == 0,
                visible: true,
                provenance: Some("GFS run 2026-08-01 06Z · built-in cruiser, 38 ft".into()),
                waypoints: waypoints.clone(),
            })
            .collect();
        v.routes.status = "Added 3 routes from the boat's Signal K server".into();
        v.routes.undo = Some("Moved Marblehead Harbor entrance".into());

        let day = chrono::NaiveDate::from_ymd_opt(2026, 9, 30).unwrap();
        let row = DayRow { day, summary: Default::default(), notes: 2, bytes: 48_000 };
        let note = |text: &str| crate::nav::logbook::Note { t: 1_790_000_000, lat: None, lon: None, text: text.into() };
        state.logbook.days = vec![row.clone(); 20];
        state.logbook.today = Some(row.clone());
        state.logbook.message = Some("Saved /home/skipper/Downloads/manx-log-2026-09-30.gpx".into());
        state.logbook.detail = Some(DayDetail {
            row,
            notes: vec![note("Reefed. Swell from the north-west, everybody well, tea at four and the genoa sheet chafed.")],
        });
    }

    const EVERY: [[f32; 2]; 6] = [TABLET, [800.0, 480.0], PHONE, PHONE_SIDEWAYS, [360.0, 640.0], [320.0, 568.0]];

    #[test]
    fn no_window_full_of_data_is_cut_off() {
        use super::super::ui::ChartsTab;
        let route = Some(uuid::Uuid::from_u128(1));
        let day = chrono::NaiveDate::from_ymd_opt(2026, 9, 30);
        type Open = Box<dyn Fn(&mut Views)>;
        let step = |n: u8| -> Open {
            Box::new(move |v| {
                v.shop.open = true;
                v.shop.step = Some(n);
            })
        };
        let tab = |t: ChartsTab| -> Open {
            Box::new(move |v| {
                v.shop.open = true;
                v.charts.tab = t;
            })
        };
        let windows: Vec<(&str, Open)> = vec![
            ("sign in", Box::new(|v| (v.shop.open, v.shop.signed_in) = (true, false))),
            ("system", step(2)),
            ("bought charts", step(3)),
            ("free charts", tab(ChartsTab::Free)),
            ("folder", tab(ChartsTab::Folder)),
            ("routes", Box::new(|v| v.routes.open = true)),
            ("route list", Box::new(move |v| (v.routes.open, v.routes.editing) = (true, route))),
            ("drawing", Box::new(move |v| (v.routes.selected, v.routes.editing) = (Some(1), route))),
            ("log", Box::new(|v| v.logbook.open = true)),
            ("log day", Box::new(move |v| (v.logbook.open, v.logbook.selected) = (true, day))),
        ];
        let mut bad = Vec::new();
        for size in EVERY {
            for (name, open) in &windows {
                let mut b = Bench::new(size);
                let mut state = b.state();
                filled(&mut b.views, &mut state);
                open(&mut b.views);
                (0..4).for_each(|_| drop(b.show(&state, Vec::new())));
                for what in b.cut_off() {
                    bad.push(format!("{name} on {size:?}: {what}"));
                }
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }

    /// Everything that can stand on the chart at once: the card of a tap, a
    /// route followed, the forecast, a person overboard, alarms.
    #[test]
    fn what_stands_on_the_chart_does_not_stand_on_top_of_itself() {
        use super::super::ui_safety::{AlarmLine, AnchorView, MobView};
        let at = crate::geo::LatLon::new(42.6, -70.4);
        let mut bad = Vec::new();
        for &size in &EVERY[..5] {
            for mix in 0..128 {
                let on = |bit: u32| mix & (1 << bit) != 0;
                let mut b = Bench::new(size);
                let mut state = b.state();
                if on(0) {
                    state.mob = Some(MobView { at: Some(at), bearing_deg: Some(211.0), distance_m: Some(4200.0), elapsed_s: Some(754), own: None });
                }
                if on(1) {
                    state.picked = Some(&[]);
                    state.pick_geo = Some([42.34, -70.95]);
                }
                if on(2) {
                    b.views.routes.guidance_waiting = Some("Waiting for the boat's position".into());
                }
                if on(3) {
                    b.views.sheet.show = true;
                }
                if on(4) {
                    state.alarms = vec![
                        AlarmLine { title: "SHALLOW WATER", message: "1.8 m under the keel".into(), acknowledged: false },
                        AlarmLine { title: "COLLISION", message: "NORDIC STAR in 7 min, 0.1 NM".into(), acknowledged: true },
                    ];
                }
                if on(6) {
                    // Marked without a position, and asked to clear it.
                    let Some(mob) = &mut state.mob else { continue };
                    (mob.at, mob.bearing_deg, mob.distance_m) = (None, None, None);
                }
                if on(5) {
                    state.anchor = Some(AnchorView { at, radius_m: 40.0, distance_m: Some(3.0) });
                }
                (0..4).for_each(|_| drop(b.show(&state, Vec::new())));
                for what in b.piled_up().into_iter().chain(b.cut_off()) {
                    bad.push(format!("{mix:07b} on {size:?}: {what}"));
                }
            }
        }
        assert!(bad.is_empty(), "{} of them\n{}", bad.len(), bad.join("\n"));
    }

    /// A phone's bottom row: MOB and the four, whole, whatever is open; and
    /// one window at a time over the chart.
    #[test]
    fn a_phone_has_one_row_at_the_bottom_and_one_window() {
        for size in [PHONE, PHONE_SIDEWAYS, [360.0, 640.0]] {
            let mut b = Bench::new(size);
            b.settle();
            assert!(b.find("Routes").is_none() && b.find("Day").is_none(), "behind More");
            for word in ["MOB", "Where to?", "Weather", "Anchor", "More"] {
                let at = b.find(word).expect(word);
                assert!(at.top() > size[1] - 60.0 && at.right() < size[0], "{word} at {at:?} on {size:?}");
            }
            b.tap("More");
            b.settle();
            for word in ["Night", "Routes", "Charts", "Connection", "Boat", "Display", "Alarms", "Log", "About"] {
                assert!(b.find(word).is_some(), "{word} on {size:?}");
            }
            b.tap("Boat");
            b.settle();
            assert!(b.views.boat.open && !b.views.display.more_open);
            b.tap("Where to?");
            b.settle();
            assert!(b.views.search.open && !b.views.boat.open, "one at a time");
            assert!(b.tap("MOB").iter().any(|a| matches!(a, UiAction::MobMark)), "never covered");
        }
    }

    /// The card of a tap and a window share a phone's little room no better
    /// than two windows do.
    #[test]
    fn on_a_phone_a_window_and_the_card_of_a_tap_replace_each_other() {
        let mut b = Bench::new(PHONE);
        b.views.boat.open = true;
        b.settle();
        let card = |b: &Bench, id| UiState { picked: Some(&[]), pick_geo: Some([42.3, -70.9]), pick_id: id, ..b.state() };
        let first = card(&b, 1);
        assert_eq!(b.show(&first, vec![]), []);
        assert!(!b.views.boat.open);
        b.views.shop.open = true;
        assert_eq!(b.show(&first, vec![]), [UiAction::DismissPick]);
        b.settle();
        assert!(b.views.shop.open);
        let second = card(&b, 2);
        assert_eq!(b.show(&second, vec![]), []);
        assert!(!b.views.shop.open);
    }

    /// The Pi's panel and a tablet keep the bar along the top.
    #[test]
    fn a_plotter_keeps_its_bar_at_the_top() {
        for size in [TABLET, [800.0, 480.0]] {
            let mut b = Bench::new(size);
            b.settle();
            for word in ["Where to?", "Routes", "Weather", "Anchor", "Day", "More"] {
                assert!(b.find(word).expect(word).bottom() < 60.0, "{word}");
            }
        }
    }

    /// Following a route: how far, where, how long, how to get back on the
    /// track and how to stop are on the screen, whole, on every screen.
    #[test]
    fn the_guidance_is_never_cut_off() {
        for size in [TABLET, [800.0, 480.0], PHONE, PHONE_SIDEWAYS, [360.0, 640.0]] {
            let mut b = Bench::new(size);
            b.views.routes.weather_routed = true;
            b.views.routes.guidance = Some(crate::nav::Guidance {
                leg: 0,
                from: uuid::Uuid::nil(),
                to: uuid::Uuid::nil(),
                to_name: "Marblehead Harbor entrance".into(),
                xte_nm: 0.12, // to starboard of the track
                btw_deg: 193.0,
                dtw_nm: 3.0,
                bod_deg: 193.0,
                vmg_kt: Some(6.0),
                dtg_nm: 3.0,
                sog_kt: Some(6.0),
                wp_plan_eta: None,
                dest_plan_eta: None,
                arrived: false,
                finished: false,
            });
            b.settle();
            let seen = b.seen().join(" | ");
            for words in ["3.00 NM · 193°T · 0:30 to go", "Steer to port, 0.12 NM off track", "Replan"] {
                assert!(seen.contains(words), "{words} on {size:?}: {seen}");
            }
            assert_eq!(b.cut_off(), Vec::<String>::new(), "{size:?}");
            let steer = b.find("◀ Steer to port, 0.12 NM off track").expect("the way to steer");
            assert!(steer.height() < 30.0, "on one row on {size:?}: {steer:?}");
            assert_eq!(b.tap("Stop"), [UiAction::RouteDeactivate]);
        }
    }

    #[test]
    fn a_route_page_without_a_route_says_so() {
        for size in SCREENS {
            let mut b = Bench::new(size);
            b.views.instruments.active = true;
            let page = b.views.instruments.pages.iter().position(|p| p.name == "Route").expect("the built-in route page");
            b.views.instruments.page = page;
            b.settle();
            assert!(b.find("No route followed. Choose one with Where to?").is_some(), "{size:?}: {:?}", b.seen());
        }
    }

    /// Half of Europe writes 2,1. Taken for 2, that is ten centimetres of
    /// water that are not there; or for 1.8, eighty.
    #[test]
    fn a_number_typed_with_a_comma_is_that_number() {
        let type_in = |typed: &str| {
            let mut b = Bench::new(super::TABLET);
            b.views.safety.open = true;
            b.views.safety.depth_alarm_m = 2.04;
            b.settle();
            b.tap("2.0 m");
            if !typed.is_empty() {
                b.type_text(typed);
            }
            b.tap("Alarms");
            b.views.safety.depth_alarm_m
        };
        assert_eq!(type_in("2,1"), 2.1);
        assert_eq!(type_in("2.1"), 2.1);
        assert_eq!(type_in("1,75 m"), 1.75);
        assert_eq!(type_in(""), 2.04, "looked at, not changed");
    }

    /// A crew whose sounder reads feet sets the shallow alarm in feet: ten
    /// feet are 3.048 m.
    #[test]
    fn the_shallow_alarm_is_set_in_the_sounders_unit() {
        let mut b = Bench::new(super::TABLET);
        b.views.safety.open = true;
        b.views.instruments.units.depth = crate::signalk::units::DepthUnit::Feet;
        b.views.safety.depth_alarm_m = 1.524;
        b.settle();
        b.tap("5.0 ft");
        b.type_text("10");
        b.tap("Alarms");
        assert!((b.views.safety.depth_alarm_m - 3.048).abs() < 0.001);
    }

    /// A second tap on the same spot does not undo the first: the anchor
    /// watch, the man overboard mark.
    #[test]
    fn a_double_tap_does_not_undo_what_the_first_did() {
        use super::super::ui_safety::{AnchorView, MobView};
        // Off the chart shown, where its mark also reads "MOB".
        let at = crate::geo::LatLon::new(43.0, -70.0);
        let mut b = Bench::new(super::TABLET);
        b.views.safety.anchor_open = true;
        let watched = UiState { anchor: Some(AnchorView { at, radius_m: 40.0, distance_m: Some(3.0) }), ..b.state() };
        (0..4).for_each(|_| drop(b.show(&watched, vec![])));
        let mob = UiState { mob: Some(MobView { at: Some(at), bearing_deg: None, distance_m: None, elapsed_s: None, own: None }), ..b.state() };
        for (state, button, asks, does) in [
            (&watched, "Anchor is up — stop watching", "Tap again to stop watching", UiAction::AnchorUp),
            (&mob, "Clear MOB", "Tap again to clear", UiAction::MobClear),
            (&mob, "MOB", "Mark\nagain?", UiAction::MobMark),
        ] {
            (0..4).for_each(|_| drop(b.show(state, vec![])));
            let mut tap = |text: &str| {
                let p = b.find(text).unwrap_or_else(|| panic!("no {text}: {:?}", b.words)).center();
                let press = |pressed| Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Default::default() };
                let mut out = b.show(state, vec![Event::PointerMoved(p), press(true)]);
                out.extend(b.show(state, vec![press(false), Event::PointerGone]));
                b.show(state, vec![]);
                out
            };
            assert_eq!(tap(button), [], "{button}");
            assert_eq!(tap(asks), [does]);
            assert_eq!(tap(button), [], "{button}, and it asks anew");
        }
    }

    /// The licence agreement can be accepted wherever was tapped first.
    #[test]
    fn a_tap_beside_the_licence_does_not_lock_the_screen() {
        for size in SCREENS {
            let mut b = Bench::new(size);
            b.views.shop.eula.gate =
                Some(crate::shop::eula::Pending { id: "x".into(), set: "Denmark".into(), text: "Terms. ".repeat(400) });
            b.settle();
            b.tap_at(pos2(3.0, 3.0));
            let accept = "I accept the agreement and understand this";
            b.scroll_to("The charts in Denmark are licensed by o-charts. Read the agreement and accept it to use them.", accept);
            assert_eq!(b.tap(accept), [UiAction::EulaAccept], "{size:?}");
        }
    }

    /// Tap the chart, Add note, type, Save; tap the note, and its words are
    /// there to read, change and delete. On every screen.
    #[test]
    fn a_note_is_written_read_and_deleted_on_the_card() {
        use super::super::ui_notes::NoteView;
        let at = [42.34, -70.95];
        for size in SCREENS {
            let mut b = Bench::new(size);
            let click = |b: &mut Bench, state: &UiState, text: &str| {
                let p = b.find(text).unwrap_or_else(|| panic!("no {text} on {size:?}: {:?}", b.seen())).center();
                let press = |pressed| Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Default::default() };
                let mut out = b.show(state, vec![Event::PointerMoved(p), press(true)]);
                out.extend(b.show(state, vec![press(false), Event::PointerGone]));
                (0..4).for_each(|_| drop(b.show(state, Vec::new())));
                out
            };
            let state = UiState { picked: Some(&[]), pick_geo: Some(at), ..b.state() };
            (0..4).for_each(|_| drop(b.show(&state, Vec::new())));
            assert_eq!(click(&mut b, &state, "Add note"), []);
            assert!(b.find("Close").is_none(), "nothing there to lose the note with");
            // No tap on the field first.
            b.show(&state, vec![Event::Text("Rock not on the chart".into())]);
            b.show(&state, Vec::new());
            assert!(b.views.note.as_ref().is_some_and(|n| n.unsaved()));
            assert_eq!(b.cut_off(), Vec::<String>::new(), "{size:?}");
            let saved = click(&mut b, &state, "Save");
            let [UiAction::NoteSave { id, lat, lon, text }] = &saved[..] else { panic!("{saved:?}") };
            assert_eq!(([*lat, *lon], text.as_str()), (at, "Rock not on the chart"));
            b.views.note = None; // as the store does once it is written

            let note = NoteView { id: *id, at: crate::geo::LatLon::new(*lat, *lon), text: text.clone() };
            let state = UiState { picked: Some(&[]), pick_geo: Some(at), pick_note: Some(*id), notes: vec![note], ..b.state() };
            (0..4).for_each(|_| drop(b.show(&state, Vec::new())));
            assert!(b.find("Rock not on the chart").is_some(), "{size:?}: {:?}", b.seen());
            click(&mut b, &state, "Edit note");
            assert_eq!(click(&mut b, &state, "Delete note"), []);
            assert_eq!(click(&mut b, &state, "Tap again to delete"), [UiAction::NoteDelete { id: *id }], "{size:?}");
        }
    }
}
