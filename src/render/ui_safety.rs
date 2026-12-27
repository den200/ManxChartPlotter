//! Safety: the first-start notice, alarms, man overboard, the anchor watch
//! and the track.
//!
//! Everything here is drawn over the chart or in its own window; the
//! renderer, which owns the camera and the boat, hands over positions already
//! projected and alarms already decided (see `Core::update_watch`).

use crate::render::ui::ShowWindow as _;
use crate::geo::LatLon;
use crate::render::chart_view::ChartView;
use egui::{Align2, Color32, Context, FontId, Pos2, RichText, Stroke, Vec2};

use super::ui::UiAction;

/// Which version of the notice was last accepted. Raise it when the notice
/// says something new, and everyone sees it again.
pub const NOTICE_VERSION: u32 = 1;

/// The MOB red: the palette's danger colour, so it is the loudest thing on
/// screen by day and still the loudest — without glaring — at night.
fn mob_red() -> Color32 {
    crate::render::theme::current().red
}

/// The safety settings, and the window's own state.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct SafetyView {
    /// [`NOTICE_VERSION`] once the notice has been read and accepted.
    pub notice_accepted: u32,
    /// Alarms make a sound. Off is for the dock, not for a passage.
    pub sound: bool,
    pub depth_alarm: bool,
    /// Depth under the boat, as the sounder reports it (below the keel if
    /// the boat sends that, else below the transducer).
    pub depth_alarm_m: f32,
    pub anchor_radius_m: f32,

    #[serde(skip)]
    pub open: bool,
    /// The Anchor window is open.
    #[serde(skip)]
    pub anchor_open: bool,
    #[serde(skip)]
    pub guide_open: bool,
    /// The notice, shown again from the Safety window.
    #[serde(skip)]
    pub notice_open: bool,
}

impl Default for SafetyView {
    fn default() -> Self {
        Self {
            notice_accepted: 0,
            sound: true,
            depth_alarm: false,
            depth_alarm_m: 2.0,
            anchor_radius_m: 40.0,
            open: false,
            anchor_open: false,
            guide_open: false,
            notice_open: false,
        }
    }
}

/// One raised alarm, for the banner.
#[derive(Debug, Clone)]
pub struct AlarmLine {
    pub title: &'static str,
    pub message: String,
    pub acknowledged: bool,
}

/// The man overboard mark.
#[derive(Debug, Clone)]
pub struct MobView {
    /// `None` when marked without a fix.
    pub at: Option<LatLon>,
    pub bearing_deg: Option<f64>,
    pub distance_m: Option<f64>,
    /// Nothing when the clock cannot say: after a restart, still set earlier
    /// than the mark.
    pub elapsed_s: Option<u64>,
    /// The boat, while its fix is live.
    pub own: Option<LatLon>,
}

/// The anchor watch.
#[derive(Debug, Clone)]
pub struct AnchorView {
    pub at: LatLon,
    pub radius_m: f32,
    pub distance_m: Option<f64>,
}

/// The one-time notice. Nothing else can be used until it is accepted.
pub fn notice(ctx: &Context, safety: &mut SafetyView, actions: &mut Vec<UiAction>) {
    // Automated captures (MANX_SHOT) are not a first start; one can ask
    // to see the notice with MANX_SHOW_NOTICE=1.
    let capture = std::env::var_os("MANX_SHOT").is_some()
        && std::env::var_os("MANX_SHOW_NOTICE").is_none();
    let first = safety.notice_accepted < NOTICE_VERSION && !capture;
    if !first && !safety.notice_open {
        return;
    }
    if first {
        // Dim and block the chart behind it.
        let screen = ctx.screen_rect();
        egui::Area::new(egui::Id::new("notice-shade"))
            .fixed_pos(screen.min)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(screen.size(), egui::Sense::click_and_drag());
                ui.painter().rect_filled(rect, 0.0, Color32::from_black_alpha(160));
            });
    }
    let mut open = true;
    // The words scroll where there is no room for them; the button is under
    // them and always in sight.
    let words_room = (ctx.available_rect().height() - if first { 150.0 } else { 90.0 }).max(60.0);
    let mut window = egui::Window::new("Manx beta — not for navigation")
        .collapsible(false)
        .resizable(false)
        .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
        .order(egui::Order::Foreground)
        .max_width(460.0);
    if !first {
        window = window.open(&mut open);
    }
    let shown = window.show_fitted(ctx, |ui| {
        egui::ScrollArea::vertical().max_height(words_room).show(ui, |ui| {
            ui.label(
                "Manx is beta software. It is not a certified navigation system (it is not \
                 an ECDIS) and must not be your only means of navigation.",
            );
            ui.add_space(6.0);
            for line in [
                "Charts can be out of date or wrong. Positions, depths, AIS targets and alarms \
                 can be missing, late or wrong.",
                "Automatic routes are suggestions. Check every leg against the chart, the \
                 pilot book and what you can see.",
                "Keep a proper lookout at all times, and carry the charts and publications \
                 your boat is required to carry.",
                crate::shop::eula::NOT_OFFICIAL,
            ] {
                point(ui, "•", line);
            }
            ui.add_space(6.0);
            ui.label(RichText::new("You use Manx at your own risk.").strong());
            if !first {
                // o-charts' conditions: the agreement can be had at any moment.
                ui.add_space(6.0);
                if ui.button("o-charts licence agreement (EULA)").clicked() {
                    actions.push(UiAction::EulaRead);
                }
            }
        });
        if first {
            ui.add_space(6.0);
            ui.vertical_centered(|ui| {
                if ui.add(crate::render::ui::main_button("I understand")).clicked() {
                    safety.notice_accepted = NOTICE_VERSION;
                    actions.push(UiAction::SafetyChanged);
                }
            });
        }
    });
    // A tap on the shade brings the shade to the front: the notice goes
    // back over it, or its button would be out of reach for good.
    if let (true, Some(shown)) = (first, shown) {
        ctx.move_to_top(shown.response.layer_id);
    }
    if !open {
        safety.notice_open = false;
    }
}

/// The alarms the banner has room for, and how many it leaves out: a man
/// overboard always, then what is ringing, then what was silenced.
fn banner_rows(alarms: &[AlarmLine]) -> (Vec<&AlarmLine>, usize) {
    const ROOM: usize = 4;
    let mob = crate::nav::alarms::AlarmKey::ManOverboard.title();
    let mut rows: Vec<_> = alarms.iter().collect();
    rows.sort_by_key(|a| (a.title != mob, a.acknowledged));
    let more = rows.len().saturating_sub(ROOM);
    rows.truncate(ROOM);
    (rows, more)
}

const NO_SOUND: &str = "NO SOUND: this device could not play the alarm";

/// The alarm banner, top centre of the chart: everything raised, the
/// ringing ones red, with the one button that silences them.
pub fn banner(ctx: &Context, alarms: &[AlarmLine], sound_fails: bool, actions: &mut Vec<UiAction>) {
    if alarms.is_empty() {
        return;
    }
    let area = ctx.available_rect();
    let ringing = alarms.iter().any(|a| !a.acknowledged);
    let (rows, more) = banner_rows(alarms);
    let shown = egui::Area::new(egui::Id::new("alarm-banner"))
        .fixed_pos(egui::pos2(area.center().x, area.top() + 8.0))
        .pivot(Align2::CENTER_TOP)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            let theme = crate::render::theme::current();
            let fill = if ringing { theme.red } else { theme.amber };
            egui::Frame::popup(ui.style()).fill(fill).show(ui, |ui| {
                ui.set_max_width(area.width().min(560.0) - 24.0);
                // The button first, so that no number of alarms can push it
                // off the bottom of the screen. On the first alarm's row, for
                // a low screen has the way back to the MOB to show as well.
                for (i, a) in rows.iter().enumerate() {
                    ui.horizontal_wrapped(|ui| {
                        if i == 0
                            && ringing
                            && ui
                                .button(RichText::new("  Silence  ").strong())
                                .on_hover_text("Stop the sound. The alarm stays here until it clears.")
                                .clicked()
                        {
                            actions.push(UiAction::AlarmsSilence);
                        }
                        ui.label(RichText::new(a.title).strong().color(theme.on_signal));
                        ui.label(RichText::new(&a.message).color(theme.on_signal));
                    });
                }
                if more > 0 {
                    ui.label(RichText::new(format!("+{more} more")).color(theme.on_signal));
                }
                if ringing && sound_fails {
                    ui.label(RichText::new(NO_SOUND).strong().color(theme.on_signal));
                }
            });
        });
    // Whatever was touched last: a window raised over it hides the alarm.
    ctx.move_to_top(shown.response.layer_id);
}

/// The MOB button: bottom left of the chart, red, always there. One tap
/// marks — a confirmation costs seconds nobody has. Marking anew, which
/// gives up the first place, and clearing ask twice.
///
/// `floor` is the rectangle the menu bar and the instruments leave, and the
/// button sits in its corner whatever else is open: over the weather sheet
/// and the guidance strip, which keep that corner clear, not above them.
/// It used to ride on top of whichever panel was showing, so it was in one
/// of three places depending on what the crew had last looked at.
pub fn mob_button(ctx: &Context, floor: egui::Rect, active: bool, actions: &mut Vec<UiAction>) {
    egui::Area::new(egui::Id::new("mob-button"))
        .fixed_pos(egui::pos2(floor.left() + 10.0, floor.bottom() - 10.0))
        .pivot(Align2::LEFT_BOTTOM)
        // Over the panels, and over any window dragged into its corner.
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            mob_face(ui, Vec2::new(72.0, 56.0), active, actions);
        });
}

/// The button itself: on the chart, or in a phone's bottom row.
pub fn mob_face(ui: &mut egui::Ui, size: Vec2, active: bool, actions: &mut Vec<UiAction>) {
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let theme = crate::render::theme::current();
    let fill = if response.hovered() { theme.red.gamma_multiply(0.85) } else { theme.red };
    ui.painter().rect(rect, 8.0, fill, Stroke::new(2.0_f32, theme.on_signal));
    let again = crate::render::ui::AskTwice::new("mob-again");
    let (words, size) = if active && again.armed(ui.ctx()) { ("Mark\nagain?", 15.0) } else { ("MOB", 20.0) };
    let words = ui.painter().layout(words.into(), FontId::proportional(size), theme.on_signal, rect.width());
    ui.painter().galley(rect.center() - words.size() / 2.0, words, theme.on_signal);
    let response = response.on_hover_text(if active {
        "Man overboard is marked — tap twice to mark again at the boat's position now"
    } else {
        "Man overboard: mark this position, sound the alarm, and show the way back"
    });
    if response.clicked() && (!active || again.tapped(ui.ctx())) {
        actions.push(UiAction::MobMark);
    }
}

/// The man overboard panel: time since, the way back, and the guide.
pub fn mob_panel(
    ctx: &Context,
    area: egui::Rect,
    mob: &MobView,
    safety: &mut SafetyView,
    actions: &mut Vec<UiAction>,
) {
    // Above the button, and above whatever has risen at the bottom since.
    let over_button = area.bottom() - if crate::render::ui::phone(ctx) { 10.0 } else { 76.0 };
    let bottom = over_button.min(ctx.available_rect().bottom() - 10.0);
    egui::Area::new(egui::Id::new("mob-panel"))
        .fixed_pos(egui::pos2(area.left() + 10.0, bottom))
        .pivot(Align2::LEFT_BOTTOM)
        .order(egui::Order::Middle)
        .show(ctx, |ui| {
            // All in one row on a low wide screen, where height is scarce.
            let row = area.height() < 480.0 && area.width() > 760.0;
            let frame = egui::Frame::popup(ui.style()).stroke(Stroke::new(2.0_f32, mob_red()));
            let body = |ui: &mut egui::Ui| {
                ui.set_max_width(area.width() - 40.0);
                let since = mob.elapsed_s.map_or(String::new(), |t| format!("  {:02}:{:02}", t / 60, t % 60));
                ui.label(
                    RichText::new(format!("MAN OVERBOARD{since}"))
                        .strong()
                        .size(22.0)
                        .color(mob_red()),
                );
                match (mob.bearing_deg, mob.distance_m) {
                    (Some(b), Some(d)) => {
                        let dist = if d < 0.1 * 1852.0 {
                            format!("{d:.0} m")
                        } else {
                            format!("{:.2} NM", d / 1852.0)
                        };
                        ui.label(
                            RichText::new(format!(
                                "BRG {}   DST {dist}",
                                crate::geo::format_bearing(b)
                            ))
                            .strong()
                            .size(22.0),
                        );
                    }
                    _ if mob.at.is_none() => {
                        ui.label("No position. Steer by the spotter.");
                    }
                    _ => {
                        ui.label("No position. Steer by the spotter.");
                    }
                }
                ui.horizontal(|ui| {
                    if ui.button("Recovery guide").clicked() {
                        safety.guide_open = true;
                    }
                    let ask = crate::render::ui::AskTwice::new("mob-clear");
                    let clear = if ask.armed(ctx) { "Tap again to clear" } else { "Clear MOB" };
                    if ui.button(clear).clicked() && ask.tapped(ctx) {
                        actions.push(UiAction::MobClear);
                    }
                });
            };
            frame.show(ui, |ui| if row { ui.horizontal_wrapped(body) } else { ui.vertical(body) });
        });
}

/// On the chart: today's track, a logbook day's track and notes, the
/// anchor circle, the MOB mark and the line back to it. Under the
/// interface, over the chart.
pub fn draw_on_chart(
    ctx: &Context,
    chart: &ChartView,
    track: &[Vec<LatLon>],
    log_track: &[Vec<LatLon>],
    log_notes: &[(LatLon, String)],
    anchor: Option<&AnchorView>,
    mob: Option<&MobView>,
) {
    let painter = ctx.layer_painter(egui::LayerId::background());
    let theme = crate::render::theme::current();
    let log_colour = theme.magenta;
    for piece in log_track.iter().filter(|p| p.len() >= 2) {
        for pts in chart.line(piece) {
            painter.add(egui::Shape::line(pts, Stroke::new(2.5_f32, log_colour)));
        }
    }
    for (p, text) in log_notes {
        let at = chart.at(*p);
        painter.circle(at, 5.0, log_colour, Stroke::new(1.5_f32, theme.on_signal));
        let short: String = text.chars().take(28).collect();
        let short = if short.len() < text.len() { format!("{short}…") } else { short };
        painter.text(at + Vec2::new(8.0, 0.0), Align2::LEFT_CENTER, short, FontId::proportional(12.0), log_colour);
    }
    for piece in track.iter().filter(|p| p.len() >= 2) {
        for pts in chart.line(piece) {
            painter.add(egui::Shape::line(pts, Stroke::new(2.0_f32, theme.dim(Color32::from_rgb(200, 70, 0)))));
        }
    }
    if let Some(a) = anchor {
        let c = chart.at(a.at);
        let outside = a.distance_m.is_some_and(|d| d > a.radius_m as f64);
        let colour = if outside { mob_red() } else { theme.blue };
        painter.circle_stroke(c, chart.points(a.radius_m as f64, a.at.lat).max(6.0), Stroke::new(2.0_f32, colour));
        painter.circle_filled(c, 4.0, colour);
        painter.text(c + Vec2::new(0.0, 7.0), Align2::CENTER_TOP, "anchor", FontId::proportional(11.0), colour);
    }
    if let Some(m) = mob {
        if let Some(at) = m.at.map(|p| chart.at(p)) {
            if let Some([from, at]) = m.own.zip(m.at).and_then(|(own, mark)| chart.leg(own, mark)) {
                let screen = ctx.screen_rect();
                if let Some(part) = super::ui_routes::dashes_on_screen(screen, from, at, 16.0) {
                    let stroke = Stroke::new(2.5_f32, mob_red());
                    painter.add(egui::Shape::dashed_line(&part, stroke, 10.0, 6.0));
                }
            }
            painter.circle(at, 11.0, mob_red(), Stroke::new(2.0_f32, theme.on_signal));
            let r = 6.0;
            let white = Stroke::new(2.5_f32, theme.on_signal);
            painter.line_segment([at + Vec2::new(-r, -r), at + Vec2::new(r, r)], white);
            painter.line_segment([at + Vec2::new(-r, r), at + Vec2::new(r, -r)], white);
            painter.text(
                at + Vec2::new(0.0, 16.0),
                Align2::CENTER_TOP,
                "MOB",
                FontId::proportional(13.0),
                mob_red(),
            );
        }
    }
}

/// What the Safety window needs to show about the boat right now.
pub struct WatchState<'a> {
    pub anchor: Option<&'a AnchorView>,
    pub has_fix: bool,
    pub depth: Option<crate::nav::alarms::Depth>,
    pub sound_fails: bool,
}

/// The Safety window: alarms, anchor watch, the guide, the notice.
pub fn window(
    ctx: &Context,
    safety: &mut SafetyView,
    instruments: &mut crate::render::ui::InstrumentView,
    watch: &WatchState<'_>,
    actions: &mut Vec<UiAction>,
) {
    let before = safety.clone();
    // Limits and readings in the unit the instruments show.
    let depth = instruments.units.depth;
    let cpa_before = (instruments.cpa_alarm_nm, instruments.tcpa_alarm_min);
    let mut open = safety.open;
    egui::Window::new("Alarms")
        .open(&mut open)
        .collapsible(false)
        .default_width(340.0)
        .show_fitted(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui.button(RichText::new("Man overboard — recovery guide").strong()).clicked() {
                    safety.guide_open = true;
                }
            });
            ui.separator();

            ui.label(RichText::new("Alarms").strong());
            ui.horizontal(|ui| {
                ui.checkbox(&mut safety.sound, "Alarms make a sound");
                if ui.button("Test").clicked() {
                    actions.push(UiAction::SoundTest);
                }
            });
            no_sound(ui, watch);
            background_note(ui);
            ui.horizontal_wrapped(|ui| {
                ui.label("Collision: closer than");
                crate::render::ui::stepper_f32(ui, &mut instruments.cpa_alarm_nm, 0.05, 0.05..=5.0, 2, " NM");
                ui.label("within");
                crate::render::ui::stepper_f32(ui, &mut instruments.tcpa_alarm_min, 1.0, 1.0..=60.0, 0, " min");
            });
            ui.horizontal(|ui| {
                ui.checkbox(&mut safety.depth_alarm, "Shallow: less than");
                let mut shown = depth.from_metres(safety.depth_alarm_m as f64);
                let most = depth.from_metres(50.0);
                if crate::render::ui::stepper(ui, &mut shown, 0.5, 0.5..=most, 1, &format!(" {}", depth.label())) {
                    safety.depth_alarm_m = (shown / depth.from_metres(1.0)) as f32;
                }
            });
            ui.label(
                RichText::new(match watch.depth {
                    Some(d) if d.below_keel => format!("Sounder now: {} under the keel", depth.text(d.metres)),
                    Some(d) => format!("Sounder now: {} under the sounder itself; the keel may be deeper", depth.text(d.metres)),
                    None => "No depth from the boat — the shallow alarm needs a sounder on Signal K".into(),
                })
                .weak(),
            );
            ui.separator();

            if ui.link("About Manx beta — not for navigation").clicked() {
                safety.notice_open = true;
            }
        });
    safety.open = open;
    if *safety != before || (instruments.cpa_alarm_nm, instruments.tcpa_alarm_min) != cpa_before {
        actions.push(UiAction::SafetyChanged);
    }
}

/// Android closes what is not on its screen when it likes, without a word.
fn background_note(ui: &mut egui::Ui) {
    if cfg!(target_os = "android") {
        ui.label("Keep Manx on the screen: Android may stop it in the background, and its alarms with it.");
    }
}

/// Found out now, not when it should have rung.
fn no_sound(ui: &mut egui::Ui, watch: &WatchState<'_>) {
    if watch.sound_fails {
        ui.label(RichText::new(NO_SOUND).strong().color(mob_red()));
    }
}

/// Circles worth offering for an anchor watch, metres: scope plus swinging
/// room for a small boat in ordinary depths. Picked with a tap — dragging a
/// number to its value is not something a wet finger does.
const ANCHOR_CIRCLES: [f32; 7] = [20.0, 30.0, 40.0, 50.0, 60.0, 80.0, 100.0];

/// The Anchor window: drop, watch, weigh. On its own button in the bar,
/// because it is used every night at anchor and was three levels into
/// Safety.
pub fn anchor_window(
    ctx: &Context,
    safety: &mut SafetyView,
    watch: &WatchState<'_>,
    actions: &mut Vec<UiAction>,
) {
    let before = safety.clone();
    let mut open = safety.anchor_open;
    egui::Window::new("Anchor")
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .default_width(340.0)
        .show_fitted(ctx, |ui| match watch.anchor {
            Some(a) => {
                ui.label(match a.distance_m {
                    Some(d) => format!("Watching: {d:.0} m from the anchor, circle {:.0} m", a.radius_m),
                    None => format!("Watching a {:.0} m circle — no position fix", a.radius_m),
                });
                // Where "Anchor here" was a moment ago.
                let ask = crate::render::ui::AskTwice::new("anchor-up");
                let up = if ask.armed(ctx) { "Tap again to stop watching" } else { "Anchor is up — stop watching" };
                if ui.button(up).clicked() && ask.tapped(ctx) {
                    actions.push(UiAction::AnchorUp);
                }
                no_sound(ui, watch);
                background_note(ui);
            }
            None => {
                ui.label("Watch a circle round where the boat is now, and ring if she leaves it.");
                ui.label(RichText::new("Circle — allow for the scope of the chain").weak());
                ui.horizontal_wrapped(|ui| {
                    for r in ANCHOR_CIRCLES {
                        ui.selectable_value(&mut safety.anchor_radius_m, r, format!("{r:.0} m"));
                    }
                    // A radius set before the list existed is still shown.
                    if !ANCHOR_CIRCLES.contains(&safety.anchor_radius_m) {
                        let _ = ui.selectable_label(true, format!("{:.0} m", safety.anchor_radius_m));
                    }
                });
                // In a row, or its words stand at the left of it.
                let drop = ui.horizontal(|ui| ui.add_enabled(watch.has_fix, crate::render::ui::main_button("Anchor here"))).inner;
                if drop.clicked() {
                    actions.push(UiAction::AnchorDrop);
                }
                if !watch.has_fix {
                    ui.label(RichText::new("Needs a position fix from the boat.").weak());
                }
                background_note(ui);
            }
        });
    safety.anchor_open = open;
    if *safety != before {
        actions.push(UiAction::SafetyChanged);
    }
}

/// The recovery guide: what to do in the first seconds, three ways back to
/// the person, and getting them aboard.
pub fn guide(ctx: &Context, safety: &mut SafetyView) {
    if !safety.guide_open {
        return;
    }
    let mut open = true;
    egui::Window::new("Man overboard — recovery")
        .open(&mut open)
        .default_width(560.0)
        .default_height(560.0)
        .show_fitted(ctx, |ui| {
            let mut scroll = egui::ScrollArea::vertical();
            // MANX_GUIDE_SCROLL=<points> opens it scrolled, for captures.
            if let Some(y) = std::env::var("MANX_GUIDE_SCROLL").ok().and_then(|v| v.parse().ok()) {
                scroll = scroll.vertical_scroll_offset(y);
            }
            scroll.show(ui, |ui| {
                heading(ui, "At once");
                steps(ui, &[
                    "Shout \"Man overboard!\" and throw the lifebuoy, danbuoy or Lifesling towards the person. At 6 knots the gap grows by 3 m every second.",
                    "Name one spotter. Their only job: point at the person, and never look away.",
                    "Press MOB (here, and on the VHF if it has one). The bearing and distance are your way back if the spotter loses sight.",
                    "Send a Mayday on VHF channel 16, or press the red DSC Distress button — at once if you are short-handed, in cold water, at night or in heavy weather. It can be cancelled.",
                    "Before starting the engine, check that no sheet or line is over the side.",
                ]);

                heading(ui, "Quick-stop — under sail, best short-handed");
                method(ui, Diagram::QuickStop, &[
                    "Head up into the wind at once and tack, leaving the headsail sheeted: it backs and slows the boat.",
                    "Keep turning, away from the wind, until it is on or aft of the beam. Sail two or three boat lengths.",
                    "Furl or drop the headsail if you can.",
                    "Gybe.",
                    "Come back on a close reach, easing the mainsheet to slow down, and stop alongside the person.",
                ]);

                heading(ui, "Reach–tack–reach (figure of eight) — under sail");
                method(ui, Diagram::FigureEight, &[
                    "Bear away onto a beam reach and sail away six to ten boat lengths — no further than the spotter can keep pointing.",
                    "Tack. Do not gybe.",
                    "Bear away onto a broad reach, heading back to pass a little downwind of the person.",
                    "Three or four boat lengths downwind, head up onto a close reach towards them. If the sails still draw with the sheets fully eased, you are too far off the wind: bear away and come again.",
                    "Stop alongside with the sails flapping, the person level with the shrouds — never at the stern.",
                ]);

                heading(ui, "Under engine — and the Williamson turn");
                method(ui, Diagram::Williamson, &[
                    "Sails down or furled and every line on board first.",
                    "Approach into the wind or current, so the boat stops easily.",
                    "Engine in neutral before the person is near the stern: a turning propeller is the worst danger in a recovery.",
                    "Williamson turn (at night, or when the person is out of sight): helm hard over; when the heading has changed 60°, helm hard over the other way; come round onto the reciprocal of your original course. It brings the boat back down her own track.",
                ]);

                heading(ui, "Getting them aboard");
                steps(ui, &[
                    "Get a line on them first — Lifesling, throwing line or heaving line. Once they are attached they cannot be lost.",
                    "Lift with a halyard on a winch, clipped to their harness or the Lifesling; or the boarding ladder if they can climb.",
                    "Parbuckle: roll them up the side in a small sail or a net, lines from the deck under and back to a winch.",
                    "After a long time in cold water, lift them horizontally if you can, and treat for hypothermia. Get medical advice by radio.",
                ]);

                ui.add_space(8.0);
                ui.label(
                    RichText::new(
                        "Practise both sailing methods with your crew in calm water, with a fender and a bucket as the person. \
                         Your own training (RYA, US Sailing, your national federation) comes before this summary.",
                    )
                    .weak()
                    .italics(),
                );
            });
        });
    if !open {
        safety.guide_open = false;
    }
}

fn heading(ui: &mut egui::Ui, text: &str) {
    ui.add_space(10.0);
    ui.label(RichText::new(text).strong().size(16.0));
    ui.add_space(2.0);
}

fn steps(ui: &mut egui::Ui, lines: &[&str]) {
    for (i, line) in lines.iter().enumerate() {
        point(ui, &format!("{}.", i + 1), line);
    }
}

/// A line of a list: its mark, and the words beside it however many rows
/// they take.
fn point(ui: &mut egui::Ui, mark: &str, line: &str) {
    ui.horizontal_top(|ui| {
        // A row of words is as high as the words, not as a button.
        ui.spacing_mut().interact_size.y = 0.0;
        ui.label(RichText::new(mark).strong());
        ui.add(egui::Label::new(line).wrap());
    });
}

/// Steps beside their course diagram; the diagram goes above on a narrow
/// window.
fn method(ui: &mut egui::Ui, diagram: Diagram, lines: &[&str]) {
    const DIAGRAM: Vec2 = Vec2::new(170.0, 150.0);
    if ui.available_width() > 420.0 {
        ui.horizontal_top(|ui| {
            draw_diagram(ui, diagram, DIAGRAM);
            ui.vertical(|ui| steps(ui, lines));
        });
    } else {
        draw_diagram(ui, diagram, DIAGRAM);
        steps(ui, lines);
    }
}

#[derive(Clone, Copy)]
enum Diagram {
    QuickStop,
    FigureEight,
    Williamson,
}

/// A course pattern, seen from above: the wind from the top (except the
/// Williamson turn, which does not depend on it), the person as a red dot,
/// the boat's track as a line with an arrowhead, and the manoeuvres named
/// where they happen.
fn draw_diagram(ui: &mut egui::Ui, diagram: Diagram, size: Vec2) {
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let painter = ui.painter_at(rect);
    let visuals = ui.visuals();
    painter.rect_filled(rect, 6.0, visuals.extreme_bg_color);
    let ink = visuals.text_color();
    let track = crate::render::theme::current().blue;
    let at = |x: f32, y: f32| rect.min + Vec2::new(x * rect.width(), y * rect.height());

    // (the path, the person, labels, wind)
    let (path, person, labels, wind): (Vec<[f32; 2]>, [f32; 2], Vec<(&str, [f32; 2])>, bool) = match diagram {
        Diagram::QuickStop => (
            vec![
                [0.12, 0.60], [0.40, 0.60], [0.58, 0.54], [0.66, 0.40], [0.60, 0.28],
                [0.46, 0.30], [0.34, 0.44], [0.30, 0.62], [0.36, 0.80], [0.52, 0.86],
                [0.64, 0.80], [0.62, 0.70], [0.50, 0.64],
            ],
            [0.44, 0.60],
            vec![("tack", [0.70, 0.30]), ("gybe", [0.68, 0.88])],
            true,
        ),
        Diagram::FigureEight => (
            vec![
                [0.06, 0.52], [0.24, 0.52], [0.50, 0.52], [0.76, 0.52], [0.88, 0.44],
                [0.86, 0.33], [0.76, 0.34], [0.60, 0.50], [0.44, 0.66], [0.30, 0.72],
                [0.22, 0.66], [0.22, 0.57],
            ],
            [0.24, 0.52],
            vec![("tack", [0.84, 0.25]), ("close reach", [0.30, 0.82])],
            true,
        ),
        Diagram::Williamson => (
            vec![
                [0.46, 0.95], [0.46, 0.75], [0.46, 0.58], [0.52, 0.44], [0.62, 0.34],
                [0.62, 0.22], [0.52, 0.14], [0.42, 0.18], [0.42, 0.32], [0.46, 0.46],
                [0.46, 0.62],
            ],
            [0.46, 0.75],
            vec![("60°", [0.70, 0.44]), ("hard over", [0.34, 0.08])],
            false,
        ),
    };

    if wind {
        let (a, b) = (at(0.10, 0.06), at(0.10, 0.22));
        painter.arrow(a, b - a, Stroke::new(2.0_f32, ink));
        painter.text(at(0.15, 0.08), Align2::LEFT_TOP, "wind", FontId::proportional(11.0), ink);
    }
    // A smooth line through the points (Catmull-Rom), then its arrowhead.
    let pts: Vec<Pos2> = path.iter().map(|p| at(p[0], p[1])).collect();
    let mut curve = Vec::new();
    for i in 0..pts.len() - 1 {
        let p0 = pts[i.saturating_sub(1)];
        let (p1, p2) = (pts[i], pts[i + 1]);
        let p3 = pts[(i + 2).min(pts.len() - 1)];
        for s in 0..8 {
            let t = s as f32 / 8.0;
            let (t2, t3) = (t * t, t * t * t);
            let v = (p1.to_vec2() * 2.0
                + (p2 - p0) * t
                + (p0.to_vec2() * 2.0 - p1.to_vec2() * 5.0 + p2.to_vec2() * 4.0 - p3.to_vec2()) * t2
                + (p1.to_vec2() * 3.0 - p0.to_vec2() - p2.to_vec2() * 3.0 + p3.to_vec2()) * t3)
                * 0.5;
            curve.push(v.to_pos2());
        }
    }
    curve.push(*pts.last().unwrap());
    painter.add(egui::Shape::line(curve.clone(), Stroke::new(2.0_f32, track)));
    let n = curve.len();
    let dir = (curve[n - 1] - curve[n - 3]).normalized();
    painter.arrow(curve[n - 1] - dir * 8.0, dir * 8.0, Stroke::new(2.0_f32, track));

    painter.circle(at(person[0], person[1]), 5.0, mob_red(), Stroke::new(1.0_f32, crate::render::theme::current().on_signal));
    for (text, p) in labels {
        painter.text(at(p[0], p[1]), Align2::CENTER_CENTER, text, FontId::proportional(11.0), ink);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A crowded strait raises a dozen collision alarms. The man overboard
    /// and the ships still ringing are the ones that must be on screen.
    #[test]
    fn a_crowded_banner_keeps_what_matters() {
        let line = |title, acknowledged| AlarmLine { title, message: String::new(), acknowledged };
        let mut alarms = vec![line("COLLISION RISK", true); 6];
        alarms.push(line("MAN OVERBOARD", true));
        alarms.push(line("SHALLOW", false));
        let (rows, more) = banner_rows(&alarms);
        assert_eq!((rows[0].title, rows[1].title), ("MAN OVERBOARD", "SHALLOW"));
        assert_eq!((rows.len(), more), (4, 4));
    }
}
