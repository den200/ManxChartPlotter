//! What the hand does to the chart: a click or a tap, a drag, a pinch, a
//! twist, a waypoint carried along — told apart from the raw events of a
//! mouse or a touch screen.
//!
//! The chart is behind [`Chart`], so a program can play the hand too.

use std::collections::BTreeMap;

use winit::event::TouchPhase;

/// What a hand can do to the chart. Positions are physical pixels.
pub trait Chart {
    /// Whether this spot is covered by a window or a bar.
    fn covered(&self, x: f32, y: f32) -> bool;
    /// Take hold of the waypoint being edited here, if there is one.
    fn grab(&mut self, x: f32, y: f32) -> bool;
    fn carry(&mut self, x: f32, y: f32);
    fn let_go(&mut self);
    fn tap(&mut self, x: f32, y: f32);
    /// Moved by the hand; the chart stops following the boat.
    fn drag(&mut self, dx: f32, dy: f32);
    fn pan(&mut self, dx: f32, dy: f32);
    fn zoom(&mut self, factor: f32, x: f32, y: f32);
    fn twist(&mut self, angle: f64, x: f32, y: f32);
    /// The middle of the screen while the chart follows the boat: she stays
    /// there, whatever the fingers do.
    fn held_at(&self) -> Option<(f32, f32)>;
}

type Spot = (f32, f32);

/// How far a pointer may move between press and release and still count as a
/// click rather than a drag, in logical points. A mouse is steady; a finger
/// never lifts from quite where it landed.
const CLICK_SLOP: f32 = 4.0;
const TOUCH_SLOP: f32 = 10.0;

/// How far above the finger a dragged waypoint is held, in logical points:
/// clear of a fingertip, near enough to feel attached.
const TOUCH_LIFT: f32 = 48.0;

/// How far two fingers must turn before the chart turns with them. A pinch
/// always twists a little, and a chart that wobbled with every zoom would be
/// a chart that was never quite north-up.
const TWIST_SLOP_DEG: f32 = 12.0;

/// One press of the button or the first finger, until it is let go.
#[derive(Debug, Clone, Copy)]
struct Press {
    start: Spot,
    /// It landed on the interface, so all of it belongs to it — press, drag
    /// and release alike: a drag that starts on a window and wanders over
    /// the chart is still the window's drag.
    on_ui: bool,
    /// It has moved far enough to be a drag rather than a click. Until then
    /// the chart stays put: it used to slip by the pixel or two a hand moves
    /// in clicking. Once it has, coming back does not make it a click again.
    dragging: bool,
    /// It landed on a waypoint of the route being drawn, which goes along.
    carrying: bool,
}

impl Press {
    fn at(spot: Spot, chart: &mut impl Chart) -> Self {
        let on_ui = chart.covered(spot.0, spot.1);
        let carrying = !on_ui && chart.grab(spot.0, spot.1);
        Self { start: spot, on_ui, dragging: false, carrying }
    }

    /// Moved from `old` to `new`; a waypoint is held `lift` above that.
    fn moved(&mut self, old: Spot, new: Spot, slop: f32, lift: f32, chart: &mut impl Chart) {
        if self.on_ui {
            return;
        }
        self.dragging |= apart(self.start, new) > slop;
        if self.dragging && self.carrying {
            chart.carry(new.0, new.1 - lift);
        } else if self.dragging {
            chart.drag(new.0 - old.0, new.1 - old.1);
        }
    }

    /// Put down whatever is in hand.
    fn drop(&mut self, chart: &mut impl Chart) {
        if std::mem::take(&mut self.carrying) {
            chart.let_go();
        }
    }

    /// Let go here. A waypoint stays where it was carried; one that never
    /// moved was tapped.
    fn released(mut self, spot: Spot, slop: f32, chart: &mut impl Chart) {
        self.drop(chart);
        if !self.on_ui && !self.dragging && apart(self.start, spot) <= slop {
            chart.tap(spot.0, spot.1);
        }
    }
}

fn apart(a: Spot, b: Spot) -> f32 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

/// Two fingers, as they were at the last move.
#[derive(Debug, Clone, Copy)]
struct Pair {
    middle: Spot,
    distance: f32,
    /// The screen angle of the line from one to the other, clockwise.
    angle: f32,
    /// How far they have turned since they landed, until that passes
    /// [`TWIST_SLOP_DEG`]; `None` once it has.
    pending: Option<f32>,
}

/// The mouse and the fingers now on the screen.
#[derive(Debug, Default)]
pub struct Hand {
    pointer: Spot,
    button: Option<Press>,
    /// In the order of their numbers, so that the line between two of them
    /// has a direction that does not flip.
    fingers: BTreeMap<u64, Spot>,
    /// What the first finger is doing; `None` once there was a second.
    finger: Option<Press>,
    /// The first of these fingers landed on the interface.
    on_ui: bool,
    pair: Option<Pair>,
}

impl Hand {
    /// Where the mouse is.
    pub fn pointer(&self) -> Spot {
        self.pointer
    }

    /// The left button went down or up where the pointer is. `consumed`: the
    /// interface has dealt with it.
    pub fn button(&mut self, down: bool, consumed: bool, scale: f32, chart: &mut impl Chart) {
        let held = self.button.take();
        if let Some(mut press) = held {
            if down || consumed {
                press.drop(chart);
            } else {
                press.released(self.pointer, CLICK_SLOP * scale, chart);
            }
        }
        if down && !consumed {
            self.button = Some(Press::at(self.pointer, chart));
        }
    }

    pub fn mouse_moved(&mut self, to: Spot, consumed: bool, scale: f32, chart: &mut impl Chart) {
        let from = std::mem::replace(&mut self.pointer, to);
        if let (Some(press), false) = (&mut self.button, consumed) {
            press.moved(from, to, CLICK_SLOP * scale, 0.0, chart);
        }
    }

    pub fn touch(&mut self, id: u64, phase: TouchPhase, at: Spot, consumed: bool, scale: f32, chart: &mut impl Chart) {
        match phase {
            TouchPhase::Started if consumed => {}
            TouchPhase::Started => {
                self.fingers.insert(id, at);
                if self.fingers.len() == 1 {
                    let press = Press::at(at, chart);
                    self.on_ui = press.on_ui;
                    self.finger = Some(press);
                } else if let Some(mut press) = self.finger.take() {
                    // A second finger makes it a pinch: a waypoint in hand
                    // is put down where it is.
                    press.drop(chart);
                }
                self.pair = self.pair_now(Some(0.0));
            }
            TouchPhase::Moved => {
                let Some(finger) = self.fingers.get_mut(&id) else { return };
                let from = std::mem::replace(finger, at);
                if self.on_ui || consumed {
                    return;
                }
                if let Some(press) = &mut self.finger {
                    press.moved(from, at, TOUCH_SLOP * scale, TOUCH_LIFT * scale, chart);
                } else if self.fingers.len() == 1 {
                    // The finger left by a pinch goes on moving the chart.
                    chart.drag(at.0 - from.0, at.1 - from.1);
                } else {
                    self.pinch(chart);
                }
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                if self.fingers.remove(&id).is_none() {
                    return;
                }
                if let Some(mut press) = self.finger.take() {
                    if consumed || phase == TouchPhase::Cancelled {
                        press.drop(chart);
                    } else {
                        press.released(at, TOUCH_SLOP * scale, chart);
                    }
                }
                self.pair = self.pair_now(Some(0.0));
            }
        }
    }

    /// The screen is being taken away: no more is heard of these fingers.
    pub fn lost(&mut self, chart: &mut impl Chart) {
        for press in [self.button.take(), self.finger.take()].iter_mut().flatten() {
            press.drop(chart);
        }
        self.fingers.clear();
        self.pair = None;
    }

    fn pair_now(&self, pending: Option<f32>) -> Option<Pair> {
        let mut spots = self.fingers.values();
        let (Some(&a), Some(&b), None) = (spots.next(), spots.next(), spots.next()) else { return None };
        Some(Pair {
            middle: ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0),
            distance: apart(a, b),
            angle: (b.1 - a.1).atan2(b.0 - a.0),
            pending,
        })
    }

    /// Two fingers scale the chart, move it and turn it, so that what was
    /// under them stays under them.
    fn pinch(&mut self, chart: &mut impl Chart) {
        let Some(before) = self.pair else { return };
        let Some(mut now) = self.pair_now(before.pending) else { return };
        let held = chart.held_at();
        let about = held.unwrap_or(now.middle);
        if held.is_none() {
            chart.pan(now.middle.0 - before.middle.0, now.middle.1 - before.middle.1);
        }
        // Fingers on top of one another say nothing about scale.
        if before.distance > 10.0 && now.distance > 10.0 {
            chart.zoom(now.distance / before.distance, about.0, about.1);
        }
        let pi = std::f32::consts::PI;
        let mut turn = (now.angle - before.angle + pi).rem_euclid(2.0 * pi) - pi;
        if let Some(sum) = now.pending {
            turn += sum;
            now.pending = (turn.abs() < TWIST_SLOP_DEG.to_radians()).then_some(turn);
        }
        if now.pending.is_none() {
            chart.twist(turn as f64, about.0, about.1);
        }
        self.pair = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::Camera;
    use glam::DVec2;

    /// A chart 1000 pixels square with a window over its left 200, and a
    /// waypoint at 600, 600.
    struct Paper {
        camera: Camera,
        following: bool,
        taps: Vec<Spot>,
        carried: Vec<Spot>,
        in_hand: bool,
        moves: usize,
    }

    impl Paper {
        fn new() -> Self {
            Self {
                camera: Camera::new(1_000_000.0, 7_000_000.0, 10.0, 1000.0, 1000.0),
                following: false,
                taps: Vec::new(),
                carried: Vec::new(),
                in_hand: false,
                moves: 0,
            }
        }
    }

    impl Chart for Paper {
        fn covered(&self, x: f32, _: f32) -> bool {
            x < 200.0
        }
        fn grab(&mut self, x: f32, y: f32) -> bool {
            assert!(!self.in_hand, "took hold twice");
            self.in_hand = apart((x, y), (600.0, 600.0)) < 20.0;
            self.in_hand
        }
        fn carry(&mut self, x: f32, y: f32) {
            assert!(self.in_hand);
            self.carried.push((x, y));
        }
        fn let_go(&mut self) {
            assert!(std::mem::take(&mut self.in_hand), "let go of nothing");
        }
        fn tap(&mut self, x: f32, y: f32) {
            assert!(!self.in_hand);
            self.taps.push((x, y));
        }
        fn drag(&mut self, dx: f32, dy: f32) {
            self.following = false;
            self.pan(dx, dy);
        }
        fn pan(&mut self, dx: f32, dy: f32) {
            self.moves += 1;
            self.camera.pan(dx, dy);
        }
        fn zoom(&mut self, factor: f32, x: f32, y: f32) {
            assert!(factor.is_finite() && factor > 0.0);
            self.moves += 1;
            self.camera.zoom_at(factor, x, y);
        }
        fn twist(&mut self, angle: f64, x: f32, y: f32) {
            self.moves += 1;
            self.camera.rotate_at(angle, x, y);
        }
        fn held_at(&self) -> Option<Spot> {
            self.following.then_some((500.0, 500.0))
        }
    }

    use TouchPhase::{Cancelled, Ended, Moved, Started};

    fn play(paper: &mut Paper, hand: &mut Hand, events: &[(u64, TouchPhase, f32, f32)]) {
        for &(id, phase, x, y) in events {
            hand.touch(id, phase, (x, y), false, 1.0, paper);
        }
    }

    fn pixels_off(paper: &Paper, world: DVec2, x: f32, y: f32) -> f64 {
        (paper.camera.screen_to_world(x, y) - world).length() / paper.camera.zoom as f64
    }

    #[test]
    fn a_tap_a_drag_and_a_drag_that_comes_back() {
        let (mut paper, mut hand) = (Paper::new(), Hand::default());
        play(&mut paper, &mut hand, &[(1, Started, 400.0, 400.0), (1, Moved, 404.0, 403.0), (1, Ended, 404.0, 403.0)]);
        assert_eq!((paper.taps.len(), paper.moves), (1, 0));
        let there = paper.camera.screen_to_world(400.0, 400.0);
        play(&mut paper, &mut hand, &[(1, Started, 400.0, 400.0), (1, Moved, 520.0, 300.0)]);
        assert!(pixels_off(&paper, there, 520.0, 300.0) < 0.1, "the chart goes with the finger");
        play(&mut paper, &mut hand, &[(1, Moved, 400.0, 400.0), (1, Ended, 400.0, 400.0)]);
        assert_eq!(paper.taps.len(), 1, "it was a drag");
    }

    /// The same with the mouse, which is steadier.
    #[test]
    fn a_click_and_a_drag_with_the_mouse() {
        let (mut paper, mut hand) = (Paper::new(), Hand::default());
        let p = &mut paper;
        hand.mouse_moved((400.0, 400.0), false, 1.0, p);
        hand.button(true, false, 1.0, p);
        hand.mouse_moved((403.0, 400.0), false, 1.0, p);
        hand.button(false, false, 1.0, p);
        assert_eq!((p.taps.len(), p.moves), (1, 0));
        hand.mouse_moved((460.0, 400.0), false, 1.0, p);
        assert_eq!(p.moves, 0, "no button is down");
        hand.button(true, false, 1.0, p);
        hand.mouse_moved((480.0, 400.0), false, 1.0, p);
        // Let go over a window that has come up meanwhile.
        hand.button(false, true, 1.0, p);
        hand.mouse_moved((700.0, 400.0), false, 1.0, p);
        assert_eq!((p.taps.len(), p.moves), (1, 1));
        // From a window out over the chart is the window's.
        hand.mouse_moved((100.0, 100.0), false, 1.0, p);
        hand.button(true, false, 1.0, p);
        hand.mouse_moved((700.0, 400.0), false, 1.0, p);
        hand.button(false, false, 1.0, p);
        assert_eq!((p.taps.len(), p.moves), (1, 1));
    }

    #[test]
    fn a_pinch_keeps_what_is_under_the_fingers_under_them() {
        let (mut paper, mut hand) = (Paper::new(), Hand::default());
        play(&mut paper, &mut hand, &[(1, Started, 400.0, 500.0), (2, Started, 600.0, 500.0)]);
        let (a, b) = (paper.camera.screen_to_world(400.0, 500.0), paper.camera.screen_to_world(600.0, 500.0));
        // Apart, across the screen, and a quarter turn round.
        for i in 1..=90 {
            let (t, r) = ((i as f32).to_radians(), 100.0 + i as f32);
            let middle = (500.0 + i as f32, 500.0 - i as f32);
            let (dx, dy) = (r * t.cos(), r * t.sin());
            play(&mut paper, &mut hand, &[
                (1, Moved, middle.0 - dx, middle.1 - dy),
                (2, Moved, middle.0 + dx, middle.1 + dy),
            ]);
        }
        assert!(pixels_off(&paper, a, 590.0, 220.0) < 1.0, "{}", pixels_off(&paper, a, 590.0, 220.0));
        assert!(pixels_off(&paper, b, 590.0, 600.0) < 1.0);
        // One finger up: the other goes on, without a jump, and is no tap.
        play(&mut paper, &mut hand, &[(1, Ended, 590.0, 220.0), (2, Moved, 650.0, 650.0)]);
        assert!(pixels_off(&paper, b, 650.0, 650.0) < 1.0);
        play(&mut paper, &mut hand, &[(2, Ended, 650.0, 650.0)]);
        assert!(paper.taps.is_empty());
    }

    /// Zooming with two fingers does not turn the chart a few degrees.
    #[test]
    fn a_pinch_that_is_a_little_crooked_leaves_the_chart_straight() {
        let (mut paper, mut hand) = (Paper::new(), Hand::default());
        play(&mut paper, &mut hand, &[
            (1, Started, 400.0, 500.0),
            (2, Started, 600.0, 500.0),
            (2, Moved, 700.0, 540.0),
            (1, Moved, 300.0, 470.0),
        ]);
        assert_eq!(paper.camera.rotation, 0.0);
        assert!(paper.camera.zoom < 6.0);
    }

    #[test]
    fn a_waypoint_is_carried_above_the_finger_and_always_put_down() {
        for end in [(1, Ended, 700.0, 700.0), (1, Cancelled, 700.0, 700.0), (2, Started, 300.0, 300.0)] {
            let (mut paper, mut hand) = (Paper::new(), Hand::default());
            play(&mut paper, &mut hand, &[(1, Started, 605.0, 605.0), (1, Moved, 700.0, 700.0), end]);
            assert_eq!(paper.carried, [(700.0, 700.0 - TOUCH_LIFT)]);
            assert!(!paper.in_hand && paper.moves == 0 && paper.taps.is_empty());
        }
        // The interface takes the finger's end, or the screen goes away.
        let (mut paper, mut hand) = (Paper::new(), Hand::default());
        play(&mut paper, &mut hand, &[(1, Started, 605.0, 605.0), (1, Moved, 700.0, 700.0)]);
        hand.touch(1, Ended, (100.0, 700.0), true, 1.0, &mut paper);
        assert!(!paper.in_hand);
        play(&mut paper, &mut hand, &[(1, Started, 605.0, 605.0)]);
        hand.lost(&mut paper);
        assert!(!paper.in_hand);
        // The next finger is the first again, not half of a pinch.
        play(&mut paper, &mut hand, &[(7, Started, 400.0, 400.0), (7, Ended, 400.0, 400.0)]);
        assert_eq!(paper.taps.len(), 1);
    }

    /// Ten thousand hands doing anything: fingers that come and go in any
    /// order, over windows, cut off by the system or the interface.
    #[test]
    fn whatever_the_fingers_did_the_next_tap_is_a_tap() {
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut random = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let (mut paper, mut hand) = (Paper::new(), Hand::default());
        for round in 0..10_000 {
            let mut down: Vec<u64> = Vec::new();
            let mut only_ui = true;
            let before = (paper.moves, paper.taps.len());
            paper.following = random(4) == 0;
            for _ in 0..random(30) {
                let at = (random(1000) as f32, random(1000) as f32);
                match random(5) {
                    0 | 1 if down.len() < 5 => {
                        let id = random(1000);
                        if !down.contains(&id) {
                            only_ui &= !down.is_empty() || paper.covered(at.0, at.1);
                            down.push(id);
                            hand.touch(id, Started, at, false, 1.0, &mut paper);
                        }
                    }
                    2 if !down.is_empty() => {
                        let id = down.swap_remove(random(down.len() as u64) as usize);
                        let phase = if random(3) == 0 { Cancelled } else { Ended };
                        hand.touch(id, phase, at, random(3) == 0, 1.0, &mut paper);
                    }
                    _ if !down.is_empty() => {
                        let id = down[random(down.len() as u64) as usize];
                        hand.touch(id, Moved, at, random(8) == 0, 1.0, &mut paper);
                    }
                    _ => {}
                }
            }
            for id in down {
                hand.touch(id, Ended, (0.0, 0.0), random(2) == 0, 1.0, &mut paper);
            }
            if only_ui {
                assert_eq!((paper.moves, paper.taps.len()), before, "round {round}: a window's fingers moved the chart");
            }
            assert!(!paper.in_hand, "round {round}");
            let c = &paper.camera;
            assert!(c.position.is_finite() && c.zoom.is_finite() && c.zoom > 0.0 && c.rotation.is_finite(), "{round}");
            let (moves, taps) = (paper.moves, paper.taps.len());
            play(&mut paper, &mut hand, &[(1, Started, 400.0, 400.0), (1, Ended, 400.0, 400.0)]);
            assert_eq!((paper.moves, paper.taps.len()), (moves, taps + 1), "round {round}");
        }
    }
}
