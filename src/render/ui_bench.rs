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
}

impl Bench {
    /// A screen this big, the notice of the first start accepted.
    pub fn new(size: [f32; 2]) -> Self {
        let ctx = egui::Context::default();
        super::ui::style(&ctx);
        let mut views = Views::default();
        views.safety.notice_accepted = u32::MAX;
        Self { ctx, screen: Rect::from_min_size(Pos2::ZERO, size.into()), views, words: Vec::new() }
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
        for shape in &output.shapes {
            collect(&shape.shape, shape.clip_rect, &mut self.words);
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

    pub fn corner(&self) -> Pos2 {
        pos2(self.screen.left() + 3.0, self.screen.top() + 3.0)
    }
}

fn collect(shape: &egui::Shape, clip: Rect, out: &mut Vec<(String, Rect, Rect)>) {
    match shape {
        egui::Shape::Text(t) => out.push((t.galley.text().to_string(), t.galley.rect.translate(t.pos.to_vec2()), clip)),
        egui::Shape::Vec(v) => v.iter().for_each(|s| collect(s, clip, out)),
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
