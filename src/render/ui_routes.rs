//! The routes window, and the guidance strip that appears while following.
//!
//! No chart drawing here — route rendering is a separate task by the spec's
//! own scoping. This window is management: what routes exist, activate one,
//! move them to and from Signal K. The strip is the M2 payoff: XTE with a
//! steer arrow, distance, bearing and closing speed for the active waypoint,
//! sized to be read from the helm like the instrument bar below it.

use crate::render::ui::ShowWindow as _;
use egui::{Color32, Context, RichText};
use uuid::Uuid;

use super::ui::{RoutesView, UiAction};
use crate::nav::Guidance;

/// A route for the chart overlay: its points, the active leg,
/// and whatever the plan knows.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteDisplay {
    pub name: String,
    /// This is the route being drawn: its waypoints are shown as handles
    /// big enough to take hold of, each with its name.
    pub editing: bool,
    /// The waypoint tapped last, by its place in the route.
    pub selected: Option<usize>,
    pub is_active: bool,
    /// Index of the leg currently being sailed, when this route is active;
    /// one past the last when it is done.
    pub active_leg: Option<usize>,
    /// How far that leg is sailed: the place on it beside the boat.
    pub abeam: Option<crate::geo::LatLon>,
    pub points: Vec<RoutePointDisplay>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RoutePointDisplay {
    pub at: crate::geo::LatLon,
    pub name: String,
    /// "14:32" from the weather plan, when there is one.
    pub eta: Option<String>,
    /// The arrival circle, drawn on the active waypoint.
    pub arrival_radius_m: Option<f64>,
}

/// S-52's own mariner colours, read from the DAY_BRIGHT palette:
/// planned route PLRTE, active planned route APLRT.
const PLRTE: Color32 = Color32::from_rgb(220, 64, 37);
const APLRT: Color32 = Color32::from_rgb(235, 125, 54);
/// Its grey for what matters least, CHGRD: the part already sailed.
const SAILED: Color32 = Color32::from_rgb(125, 137, 140);

/// Routes on the chart. Dashed in PLRTE as S-52 draws a planned route; the
/// active route in APLRT with its current leg solid and heavier; what is
/// already sailed, up to the boat, is grey.
/// Might this leg put ink on the screen?
///
/// Asked of the leg, not of its ends. Testing whether either end lands on the
/// screen throws away exactly the legs that matter most: a long one — the
/// weather router happily produces a fifteen-mile leg — has both ends far
/// outside the view while crossing the middle of it, and the route then
/// appeared to stop dead at the edge of the screen. Comparing the leg's own
/// bounding box against the view keeps it. The test is generous, so a
/// diagonal that misses the corner is still drawn; that costs one line and is
/// cheaper than being exact.
fn leg_may_show(screen: egui::Rect, a: egui::Pos2, b: egui::Pos2) -> bool {
    if !(a.x.is_finite() && a.y.is_finite() && b.x.is_finite() && b.y.is_finite()) {
        return false;
    }
    let lo_x = a.x.min(b.x);
    let hi_x = a.x.max(b.x);
    let lo_y = a.y.min(b.y);
    let hi_y = a.y.max(b.y);
    lo_x <= screen.right()
        && hi_x >= screen.left()
        && lo_y <= screen.bottom()
        && hi_y >= screen.top()
}

/// The part of a dashed leg on the screen, begun on a whole dash so that the
/// dashes lie where they would on the whole leg. Zoomed in on a long passage
/// the leg is millions of points long, and a dash every few of them takes
/// seconds to lay out and gigabytes to keep.
pub(super) fn dashes_on_screen(
    screen: egui::Rect,
    a: egui::Pos2,
    b: egui::Pos2,
    period: f32,
) -> Option<[egui::Pos2; 2]> {
    if !(a.is_finite() && b.is_finite()) {
        return None;
    }
    let (ax, ay) = (a.x as f64, a.y as f64);
    let (dx, dy) = (b.x as f64 - ax, b.y as f64 - ay);
    let (mut from, mut to) = (0.0f64, 1.0f64);
    for (p, d, lo, hi) in [(ax, dx, screen.left(), screen.right()), (ay, dy, screen.top(), screen.bottom())] {
        let (lo, hi) = (lo as f64 - p, hi as f64 - p);
        if d == 0.0 {
            if lo > 0.0 || hi < 0.0 {
                return None;
            }
            continue;
        }
        let (enter, leave) = if d > 0.0 { (lo / d, hi / d) } else { (hi / d, lo / d) };
        from = from.max(enter);
        to = to.min(leave);
    }
    if from >= to {
        return None;
    }
    let dash = period as f64 / dx.hypot(dy);
    from = (from / dash).floor() * dash;
    let at = |t: f64| egui::pos2((ax + dx * t) as f32, (ay + dy * t) as f32);
    Some([at(from), at(to)])
}

pub fn draw_overlay(ctx: &Context, chart: &crate::render::chart_view::ChartView, routes: &[RouteDisplay]) {
    if routes.is_empty() {
        return;
    }
    let painter = ctx.layer_painter(egui::LayerId::background());
    let screen = ctx.screen_rect().expand(2_000.0);

    for route in routes {
        // S-52's colour, brought down to the palette as the chart's own
        // PLRTE is (Night's table has it at 66,19,11).
        let colour = crate::render::theme::current().dim(if route.is_active { APLRT } else { PLRTE });
        let grey = crate::render::theme::current().dim(SAILED);
        let at: Vec<egui::Pos2> = route.points.iter().map(|p| chart.at(p.at)).collect();
        for i in 0..at.len().saturating_sub(1) {
            let Some([a, b]) = chart.leg(route.points[i].at, route.points[i + 1].at) else { continue };
            if !leg_may_show(screen, a, b) {
                continue;
            }
            let dashed = |a, b, colour| {
                if let Some(part) = dashes_on_screen(screen, a, b, 14.0) {
                    painter.add(egui::Shape::dashed_line(&part, egui::Stroke::new(2.0_f32, colour), 8.0, 6.0));
                }
            };
            if route.active_leg == Some(i) {
                let boat = route.abeam.and_then(|p| Some(chart.leg(route.points[i].at, p)?[1])).unwrap_or(a);
                dashed(a, boat, grey);
                painter.line_segment([boat, b], egui::Stroke::new(3.0_f32, colour));
            } else {
                dashed(a, b, if route.active_leg.is_some_and(|l| i < l) { grey } else { colour });
            }
        }
        for (i, (p, pos)) in route.points.iter().zip(at).enumerate() {
            if !screen.contains(pos) {
                continue;
            }
            // A leg ends at the mark after the one it is numbered by.
            let colour = if route.active_leg.is_some_and(|l| i <= l) { grey } else { colour };
            if route.editing {
                // A handle, not a dot: something to put a finger on. Filled,
                // so it reads over whatever the chart has under it.
                let paper = ctx.style().visuals.panel_fill;
                if route.selected == Some(i) {
                    painter.circle_stroke(pos, 13.0, egui::Stroke::new(2.5_f32, colour));
                }
                painter.circle(pos, 8.0, paper, egui::Stroke::new(2.5_f32, colour));
            } else {
                painter.circle(
                    pos,
                    4.0,
                    Color32::TRANSPARENT,
                    egui::Stroke::new(1.8_f32, colour),
                );
            }
            if let Some(r) = p.arrival_radius_m.map(|m| chart.points(m, p.at.lat)) {
                painter.add(egui::Shape::dashed_line(
                    &circle_points(pos, r),
                    egui::Stroke::new(1.0_f32, colour),
                    4.0,
                    4.0,
                ));
            }
            // Names right of the mark; ETAs below the name. First and last
            // points always speak; intermediates only when the route is
            // active or planned, to keep a dense wx route readable.
            let ends = i == 0 || i + 1 == route.points.len();
            if ends || route.is_active || route.editing || p.eta.is_some() {
                painter.text(
                    pos + egui::vec2(7.0, -6.0),
                    egui::Align2::LEFT_CENTER,
                    &p.name,
                    egui::FontId::proportional(11.0),
                    colour,
                );
                if let Some(eta) = &p.eta {
                    painter.text(
                        pos + egui::vec2(7.0, 7.0),
                        egui::Align2::LEFT_CENTER,
                        eta,
                        egui::FontId::proportional(10.0),
                        colour.gamma_multiply(0.85),
                    );
                }
            }
        }
    }
}

/// A polygonal circle for dashed rendering — epaint dashes lines, not arcs.
fn circle_points(centre: egui::Pos2, r: f32) -> Vec<egui::Pos2> {
    (0..=32)
        .map(|i| {
            let a = i as f32 / 32.0 * std::f32::consts::TAU;
            egui::pos2(centre.x + r * a.cos(), centre.y + r * a.sin())
        })
        .collect()
}

/// One waypoint of a route, as the editor lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteWaypointRow {
    pub id: Uuid,
    pub name: String,
    pub lat: f64,
    pub lon: f64,
    /// Distance and bearing from the previous waypoint; `None` for the first.
    pub leg: Option<(f64, f64)>,
}

/// One row of the routes table, prepared by the renderer.
#[derive(Debug, Clone, PartialEq)]
pub struct RouteRow {
    pub id: Uuid,
    pub name: String,
    pub legs: usize,
    pub distance_nm: f64,
    pub active: bool,
    pub visible: bool,
    /// "GFS run 2026-08-01 06Z · built-in cruiser" for generated routes.
    pub provenance: Option<String>,
    /// The route's waypoints in order — listed while it is being edited.
    pub waypoints: Vec<RouteWaypointRow>,
}

/// A name being edited. The text lives in egui's memory while the field has
/// focus and is handed back once, when the user leaves it or presses Enter —
/// not per keystroke, which rewrote the route file for every letter and let
/// a half-typed or empty name reach the disk. An empty name is refused and
/// the old one comes back.
fn name_field(
    ui: &mut egui::Ui,
    key: impl std::hash::Hash,
    current: &str,
    width: f32,
) -> Option<String> {
    let id = egui::Id::new(key);
    let mut text = ui
        .data(|d| d.get_temp::<String>(id))
        .unwrap_or_else(|| current.to_string());
    let edit = ui.add(crate::render::ui::text_field(&mut text).desired_width(width));
    if edit.changed() {
        ui.data_mut(|d| d.insert_temp(id, text.clone()));
    }
    if edit.lost_focus() {
        ui.data_mut(|d| d.remove::<String>(id));
        let name = text.trim();
        if !name.is_empty() && name != current {
            return Some(name.to_string());
        }
    }
    None
}

/// The waypoint list of the route being edited: rename, reorder, remove,
/// and the standing invitation to tap the chart for one more.
fn waypoint_editor(
    ui: &mut egui::Ui,
    row: &RouteRow,
    undo: Option<&String>,
    actions: &mut Vec<UiAction>,
) {
    // Del is one tap on a small button among others; the way back is one tap
    // too, rather than a question before every removal.
    if let Some(what) = undo {
        ui.horizontal(|ui| {
            ui.label(RichText::new(what).small());
            if ui.button("Undo").clicked() {
                actions.push(UiAction::RouteWaypointUndo);
            }
        });
    }
    ui.label(
        RichText::new("tap the chart to add a waypoint")
            .small()
            // APLRT itself is too pale to read as text on a white panel.
            .color(crate::render::theme::current().amber),
    );
    ui.horizontal_wrapped(|ui| {
        if ui
            .add_enabled(row.waypoints.len() > 1, egui::Button::new("Reverse"))
            .on_hover_text("Sail it the other way round")
            .clicked()
        {
            actions.push(UiAction::RouteReverse { route_id: row.id });
        }
        // Two taps, the second on a different word: a planned passage is an
        // evening's work, and "Delete route" sits right beside "Reverse".
        // The pending question lives in egui's memory, so it goes away with
        // the editor.
        let confirm_id = egui::Id::new(("confirm-delete-route", row.id));
        let asking = ui.data(|d| d.get_temp::<bool>(confirm_id)).unwrap_or(false);
        if asking {
            ui.label(RichText::new("Delete this route?").small());
            if ui
                .button(RichText::new("Delete it").color(crate::render::theme::current().red))
                .clicked()
            {
                ui.data_mut(|d| d.remove::<bool>(confirm_id));
                actions.push(UiAction::RouteDelete { route_id: row.id });
            }
            if ui.button("Keep").clicked() {
                ui.data_mut(|d| d.remove::<bool>(confirm_id));
            }
        } else if ui
            .button("Delete route")
            .on_hover_text("Remove this route. Its waypoints stay in the store.")
            .clicked()
        {
            ui.data_mut(|d| d.insert_temp(confirm_id, true));
        }
    });
    if row.waypoints.is_empty() {
        ui.label(
            RichText::new("No waypoints yet — the first tap places the start.")
                .small()
                .weak(),
        );
        return;
    }
    let last = row.waypoints.len() - 1;
    for (i, wp) in row.waypoints.iter().enumerate() {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(format!("{:>2}.", i + 1)).small().weak());
            if let Some(name) = name_field(ui, ("wp-name", wp.id), &wp.name, 110.0) {
                actions.push(UiAction::RouteWaypointRename {
                    route_id: row.id,
                    index: i,
                    waypoint: wp.id,
                    name,
                });
            }
            ui.label(
                RichText::new(crate::geo::format_latlon(wp.lat, wp.lon))
                    .small()
                    .weak(),
            );
            if let Some((nm, brg)) = wp.leg {
                ui.label(
                    RichText::new(format!("{nm:.2} NM {}", crate::geo::format_bearing(brg)))
                        .small()
                        .weak(),
                );
            }
            // Words, not arrows: egui's default font has no ↑ ↓ ✕ and draws
            // them as empty boxes. The same trap as "→" in a route name.
            if ui
                .add_enabled(i > 0, egui::Button::new("Up"))
                .on_hover_text("Earlier in the route")
                .clicked()
            {
                actions.push(UiAction::RouteWaypointMove {
                    route_id: row.id,
                    index: i,
                    waypoint: wp.id,
                    delta: -1,
                });
            }
            if ui
                .add_enabled(i < last, egui::Button::new("Dn"))
                .on_hover_text("Later in the route")
                .clicked()
            {
                actions.push(UiAction::RouteWaypointMove {
                    route_id: row.id,
                    index: i,
                    waypoint: wp.id,
                    delta: 1,
                });
            }
            if ui
                .button("Del")
                .on_hover_text("Remove this waypoint from the route")
                .clicked()
            {
                actions.push(UiAction::RouteWaypointDelete {
                    route_id: row.id,
                    index: i,
                    waypoint: wp.id,
                });
            }
        });
    }
}

pub fn window(
    ctx: &Context,
    view: &mut RoutesView,
    weather: &mut crate::render::ui::WeatherView,
    actions: &mut Vec<UiAction>,
) {
    let mut open = view.open;
    egui::Window::new("Routes")
        .open(&mut open)
        // Wide enough that a row of buttons and the editor's waypoint lines
        // fit without the labels being squeezed into wraps.
        .default_size([620.0, 380.0])
        // Inside the space the menu bar and instrument strip leave: a window
        // over the menu bar hides the very button that closes it.
        .constrain_to(ctx.available_rect())
        .collapsible(false)
        .show_fitted(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(match view.rows.len() {
                        0 => "No routes".to_string(),
                        1 => "1 route".to_string(),
                        n => format!("{n} routes"),
                    })
                        .small()
                        .weak(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui
                        .add_enabled(!view.net_busy, egui::Button::new("Get from boat"))
                        .on_hover_text(
                            "Add the routes kept on the boat's Signal K server",
                        )
                        .clicked()
                    {
                        actions.push(UiAction::RoutesFetchSignalK);
                    }
                    if ui
                        .button("New route")
                        .on_hover_text("Start an empty route and place its waypoints by tapping the chart")
                        .clicked()
                    {
                        actions.push(UiAction::RouteCreate);
                    }
                });
            });
            // Right under the buttons that cause it, not below the weather
            // settings where a publish result used to land out of sight.
            if view.net_busy || !view.status.is_empty() {
                ui.horizontal(|ui| {
                    if view.net_busy {
                        ui.spinner();
                    }
                    ui.label(RichText::new(&view.status).small());
                });
            }
            ui.separator();

            if view.rows.is_empty() {
                ui.label(
                    "No routes yet. Ask \"Where to?\" for one, or press New route and tap the \
                     chart point by point.",
                );
            }

            egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                for row in view.rows.clone() {
                    let editing = view.editing == Some(row.id);
                    // The name has a line to itself: beside five buttons
                    // there was no room to read it.
                    ui.horizontal(|ui| {
                        // Read now, not from the row: the rows are a snapshot
                        // taken when the list last changed, and a tick does not
                        // change the list. Read from the snapshot, the box
                        // never showed its own change — and a second click
                        // repeated the first instead of undoing it.
                        let mut shown = route_shown(&view.visible, row.id, row.active);
                        // The route being followed is always drawn; a box
                        // that could be clicked but never cleared read as
                        // broken, so it is shown ticked and greyed instead.
                        if ui
                            .add_enabled(!row.active, egui::Checkbox::new(&mut shown, ""))
                            .on_hover_text("Show this route on the chart")
                            .on_disabled_hover_text("The route being followed is always shown")
                            .changed()
                        {
                            if shown {
                                view.visible.insert(row.id);
                            } else {
                                view.visible.remove(&row.id);
                            }
                        }
                        if editing {
                            if let Some(name) =
                                name_field(ui, ("route-name", row.id), &row.name, (ui.available_width() - 12.0).min(300.0))
                            {
                                actions.push(UiAction::RouteRename {
                                    route_id: row.id,
                                    name,
                                });
                            }
                        } else {
                            let name = if row.active {
                                RichText::new(&row.name).strong()
                            } else {
                                RichText::new(&row.name)
                            };
                            ui.add(egui::Label::new(name).truncate());
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(format!("{} legs · {:.1} NM", row.legs, row.distance_nm)).small().weak());
                        if row.active {
                            if ui.button("Stop").clicked() {
                                actions.push(UiAction::RouteDeactivate);
                            }
                        } else if ui.button("Activate").clicked() {
                            actions.push(UiAction::RouteActivate { route_id: row.id });
                        }
                        if editing {
                            if ui.button("Done").clicked() {
                                actions.push(UiAction::RouteEdit { route_id: None });
                            }
                        } else if ui
                            .button("Edit")
                            .on_hover_text("Show the waypoints and add more by tapping the chart")
                            .clicked()
                        {
                            actions.push(UiAction::RouteEdit { route_id: Some(row.id) });
                        }
                        if ui
                            .add_enabled(!weather.busy, egui::Button::new("Re-route for weather"))
                            .on_hover_text(
                                "Plan a sailing passage between this route's ends, on \
                                 the latest forecast and the boat's polar",
                            )
                            .clicked()
                        {
                            actions.push(UiAction::WeatherRoute { route_id: row.id });
                        }
                        if ui
                            .add_enabled(!view.net_busy, egui::Button::new("Publish"))
                            .on_hover_text("Publish this route to the Signal K server")
                            .clicked()
                        {
                            actions.push(UiAction::RoutePublish { route_id: row.id });
                        }
                        if ui
                            .button("Export")
                            .on_hover_text("Save as a GPX file in Downloads, for another plotter (on Android, then share it)")
                            .clicked()
                        {
                            actions.push(UiAction::RouteExport { route_id: row.id });
                        }
                    });
                    if let Some(p) = &row.provenance {
                        ui.label(RichText::new(p).small().weak());
                    }
                    if view.editing == Some(row.id) {
                        waypoint_editor(ui, &row, view.undo.as_ref(), actions);
                    }
                    ui.separator();
                }
            });

        });
    // Closing the window does not end the drawing: the strip under the
    // chart says a route is being drawn, and its Done ends it.
    view.open = open;
}

/// The strip under the chart while a route is being drawn.
///
/// The route used to be drawn through a window that covered half the chart
/// it asked to be tapped on, and corrected through three small buttons a
/// row — Up, Dn, Del. Now the chart is the editor: tap water to add a
/// waypoint, tap a leg to put one into it, drag a waypoint to move it, tap
/// one to rename or remove it. The strip holds what is left: what the route
/// is, the way back (Undo), the list for those who want it, and the two
/// ways out — follow it, or just stop drawing.
pub fn edit_strip(ctx: &Context, view: &mut RoutesView, actions: &mut Vec<UiAction>) {
    let Some(id) = view.editing else { return };
    let Some(row) = view.rows.iter().find(|r| r.id == id).cloned() else { return };
    let selected = view.selected.and_then(|i| row.waypoints.get(i).map(|wp| (i, wp.clone())));
    egui::TopBottomPanel::bottom("route-edit-strip").show(ctx, |ui| {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.add_space(mob_corner(ui.ctx()));
            ui.vertical(|ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(&row.name).strong());
                    let n = row.waypoints.len();
                    ui.label(format!(
                        "{n} waypoint{} · {:.1} NM",
                        if n == 1 { "" } else { "s" },
                        row.distance_nm
                    ));
                    ui.label(
                        RichText::new(if n == 0 {
                            "Tap the chart to place the first waypoint."
                        } else {
                            "Tap water to add, a leg to insert, a waypoint to change it. Drag a waypoint to move it."
                        })
                        .weak(),
                    );
                });
                if let Some((index, wp)) = &selected {
                    ui.horizontal_wrapped(|ui| {
                        if let Some(name) = name_field(ui, ("strip-wp-name", wp.id), &wp.name, 150.0) {
                            actions.push(UiAction::RouteWaypointRename {
                                route_id: id,
                                index: *index,
                                waypoint: wp.id,
                                name,
                            });
                        }
                        ui.label(RichText::new(crate::geo::format_latlon(wp.lat, wp.lon)).weak());
                        if ui.button("Remove waypoint").clicked() {
                            actions.push(UiAction::RouteWaypointDelete {
                                route_id: id,
                                index: *index,
                                waypoint: wp.id,
                            });
                        }
                    });
                }
                ui.horizontal_wrapped(|ui| {
                    let undo = view.undo.clone();
                    let label = match &undo {
                        Some(what) => format!("Undo: {what}"),
                        None => "Undo".to_string(),
                    };
                    if ui.add_enabled(undo.is_some(), egui::Button::new(label)).clicked() {
                        actions.push(UiAction::RouteWaypointUndo);
                    }
                    if ui
                        .selectable_label(view.open, "List")
                        .on_hover_text("The waypoints as a list, to rename and reorder")
                        .clicked()
                    {
                        view.open = !view.open;
                    }
                    if ui
                        .add_enabled(row.waypoints.len() >= 2, egui::Button::new("Follow"))
                        .on_hover_text("Stop drawing and steer by this route")
                        .clicked()
                    {
                        actions.push(UiAction::RouteEdit { route_id: None });
                        actions.push(UiAction::RouteActivate { route_id: id });
                    }
                    if ui.button("Done").on_hover_text("Stop drawing. Esc does the same.").clicked() {
                        actions.push(UiAction::RouteEdit { route_id: None });
                    }
                });
            });
        });
        ui.add_space(4.0);
    });
}

/// Room left at the strip's left end for the MOB button, which sits in
/// that corner of the chart whether or not the strip is showing. None on a
/// phone, where the button is in the row at the bottom.
pub(crate) fn mob_corner(ctx: &Context) -> f32 {
    if crate::render::ui::phone(ctx) { 6.0 } else { 92.0 }
}

/// The strip, while a route is followed but cannot be steered yet.
pub fn waiting_strip(ctx: &Context, why: &str) {
    egui::TopBottomPanel::bottom("guidance-strip")
        .exact_height(34.0)
        .show(ctx, |ui| {
            ui.horizontal_centered(|ui| {
                ui.add_space(mob_corner(ui.ctx()));
                ui.label(RichText::new(why).weak());
            });
        });
}

/// The strip above the instrument bar while a route is active.
pub fn guidance_strip(
    ctx: &Context,
    g: &Guidance,
    can_replan: bool,
    actions: &mut Vec<UiAction>,
) {
    egui::TopBottomPanel::bottom("guidance-strip").show(ctx, |ui| {
        ui.horizontal(|ui| {
            ui.add_space(mob_corner(ui.ctx()));
            // As many rows as a phone needs: never past its edge.
            ui.horizontal_wrapped(|ui| {
                // Last, not first: there it stood where Follow had been, and a
                // second tap on Follow stopped the route.
                let stop = |ui: &mut egui::Ui, actions: &mut Vec<UiAction>| {
                    if ui.button("Stop").on_hover_text("Stop following this route").clicked() {
                        actions.push(UiAction::RouteDeactivate);
                    }
                };
                if g.finished {
                    ui.label(RichText::new("Route complete").strong());
                    stop(ui, actions);
                    return;
                }
                // "→" is not in egui's default font and draws as a box;
                // the filled triangle is.
                ui.label(RichText::new("▶").weak());
                ui.label(RichText::new(&g.to_name).strong());
                if g.arrived {
                    ui.label(RichText::new("arrived").color(crate::render::theme::current().green));
                }
                // How far, where, how long: what the helm asks. Time to go
                // from the closing speed, and only when actually closing.
                let mut ahead = format!("{:.2} NM · {}", g.dtw_nm, crate::geo::format_bearing(g.btw_deg));
                if let Some(vmg) = g.vmg_kt.filter(|v| *v > 0.2) {
                    // Rounded as the TTG tile rounds, so the two agree.
                    let (ttg, unit) = super::ui_instruments::time_to_go(g.dtw_nm / vmg);
                    ahead += &format!(" · {ttg}{unit} to go");
                }
                ui.label(ahead);
                if !crate::render::ui::phone(ui.ctx()) {
                    ui.separator();
                }
                // Off to starboard of the track, the track is to port.
                let off = g.xte_nm.abs();
                if off < 0.005 {
                    ui.label("On track");
                } else {
                    let (arrow, side) = if g.xte_nm > 0.0 { ("◀", "port") } else { ("▶", "starboard") };
                    let text = RichText::new(format!("{arrow} Steer to {side}, {off:.2} NM off track"));
                    // Whole on one row: "Steer to" and, below it, "port" is misread.
                    ui.add(egui::Label::new(if off > 0.1 { text.strong() } else { text }).extend());
                }
                if can_replan
                    && ui
                        .button("Replan")
                        .on_hover_text("Is there a better way from here in the newest forecast? Looked at every three hours by itself.")
                        .clicked()
                {
                    actions.push(UiAction::ReplanNow);
                }
                stop(ui, actions);
            });
        });
    });
}

/// What the weather router takes into account, in a sailor's words. In the
/// Where to? window, beside the two buttons it governs; it used to be at the
/// foot of the Routes list, named after its data sources.
pub fn routing_options(
    ui: &mut egui::Ui,
    weather: &mut crate::render::ui::WeatherView,
    boat_name: &str,
    actions: &mut Vec<UiAction>,
) {
    let before = (weather.hours, weather.use_waves, weather.use_currents);
    ui.label(RichText::new("Look ahead").weak());
    ui.horizontal_wrapped(|ui| {
        for (hours, label) in [(24, "1 day"), (48, "2 days"), (72, "3 days"), (120, "5 days")] {
            ui.selectable_value(&mut weather.hours, hours, label);
        }
        // A horizon set by hand before the list existed is still shown.
        if ![24, 48, 72, 120].contains(&weather.hours) {
            let _ = ui.selectable_label(true, format!("{} h", weather.hours));
        }
    });
    // A short name and, under it, what ticking the box does to the route.
    // "Allow for waves: slower in a sea, and not through one too big" was
    // one line trying to be both, and read as neither.
    let explain = |ui: &mut egui::Ui, text: String| {
        ui.indent("routing-option", |ui| {
            ui.label(RichText::new(text).small().weak());
        });
    };
    ui.checkbox(&mut weather.use_waves, "Use the wave forecast");
    explain(
        ui,
        "The route keeps out of seas too rough for the boat, and counts on less \
         speed where the waves are high. Forecast: NOAA GFS; if it is not out \
         yet, the route is planned on wind alone."
            .to_string(),
    );
    ui.checkbox(&mut weather.use_currents, "Use the current forecast");
    explain(
        ui,
        format!(
            "The route takes a fair current where there is one and counts the \
             time lost against a foul one. Forecast: {}; if it cannot be \
             fetched, the route is planned as for still water.",
            crate::nav::currents::CURRENT_SOURCE_LABEL
        ),
    );
    if before != (weather.hours, weather.use_waves, weather.use_currents) {
        actions.push(UiAction::SettingsChanged);
    }
    // Whose boat the router thinks it is planning for, by name.
    let polar = std::path::Path::new(weather.polar_path.trim())
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty());
    ui.label(
        RichText::new(match (polar, boat_name.trim()) {
            (Some(p), "") => format!("Sailing speeds: {p}"),
            (Some(p), name) => format!("Sailing speeds: {p} ({name})"),
            (None, _) => "Sailing speeds: a ten-metre cruiser. Find your boat's under Boat.".to_string(),
        })
        .weak(),
    );
    ui.label(RichText::new("Wind: the best local model for two days, then the middle of them all; checked against each").weak());
}

/// What a press on the chart hit of the route being drawn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RouteHit {
    /// This waypoint, by its place in the route.
    Waypoint(usize),
    /// The leg from this waypoint to the next.
    Leg(usize),
}

/// What of a route is under a press at `at`: the nearest waypoint within
/// `waypoint_reach`, or failing that the nearest leg within `leg_reach`.
/// All in the same units (screen pixels or points). `leg` answers where on
/// the screen a leg is drawn, if it is: on a tilted chart it can come from
/// behind the eye.
///
/// A waypoint wins over the leg it ends, however the distances compare:
/// pressing on a mark means the mark, and a leg always passes through it.
/// The reaches are a fingertip, not the few pixels the symbol is drawn at.
pub fn hit_route(
    points: &[[f32; 2]],
    leg: impl Fn(usize) -> Option<[[f32; 2]; 2]>,
    at: [f32; 2],
    waypoint_reach: f32,
    leg_reach: f32,
) -> Option<RouteHit> {
    let dist = |p: [f32; 2]| (p[0] - at[0]).hypot(p[1] - at[1]);
    let nearest = points
        .iter()
        .enumerate()
        .map(|(i, p)| (i, dist(*p)))
        .filter(|(_, d)| d.is_finite() && *d <= waypoint_reach)
        .min_by(|a, b| a.1.total_cmp(&b.1));
    if let Some((i, _)) = nearest {
        return Some(RouteHit::Waypoint(i));
    }
    (0..points.len().saturating_sub(1))
        .filter_map(|i| Some((i, leg(i)?)))
        .map(|(i, [a, b])| {
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let len2 = dx * dx + dy * dy;
            let t = if len2 > 0.0 {
                (((at[0] - a[0]) * dx + (at[1] - a[1]) * dy) / len2).clamp(0.0, 1.0)
            } else {
                0.0
            };
            (i, dist([a[0] + t * dx, a[1] + t * dy]))
        })
        .filter(|(_, d)| d.is_finite() && *d <= leg_reach)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| RouteHit::Leg(i))
}

#[cfg(test)]
mod hit_tests {
    use super::RouteHit;

    fn hit_route(points: &[[f32; 2]], at: [f32; 2], waypoint_reach: f32, leg_reach: f32) -> Option<RouteHit> {
        super::hit_route(points, |i| Some([points[i], points[i + 1]]), at, waypoint_reach, leg_reach)
    }

    /// On a tilted chart, a leg to a waypoint behind the eye is hit where it
    /// is drawn and nowhere else.
    #[test]
    fn a_leg_from_behind_the_eye_is_hit_where_it_is_drawn() {
        use crate::render::camera::{Camera, MAX_TILT};
        let mut cam = Camera::new(0.0, 0.0, 5.0, 1280.0, 800.0);
        cam.tilt = MAX_TILT;
        let route = [glam::DVec2::new(200.0, 1500.0), glam::DVec2::new(600.0, -12000.0)];
        let screen = route.map(|p| cam.world_to_screen(p.x, p.y).to_array());
        let hit = |at| super::hit_route(&screen, |i| cam.leg_to_screen(&route, i), at, 22.0, 14.0);
        let [a, b] = cam.segment_to_screen(route[0], route[1]).unwrap();
        let on_it = a + (b - a) * ((700.0 - a.y) / (b.y - a.y));
        assert_eq!(hit(on_it.to_array()), Some(RouteHit::Leg(0)));
        assert_eq!(hit([screen[0][0] - 200.0, screen[0][1] + 200.0]), None);
    }

    /// A dog-leg: (0,0) → (100,0) → (100,100).
    const ROUTE: [[f32; 2]; 3] = [[0.0, 0.0], [100.0, 0.0], [100.0, 100.0]];

    #[test]
    fn a_press_finds_the_waypoint_or_the_leg_under_it() {
        // On a mark, and within a fingertip of one.
        assert_eq!(hit_route(&ROUTE, [100.0, 0.0], 22.0, 14.0), Some(RouteHit::Waypoint(1)));
        assert_eq!(hit_route(&ROUTE, [10.0, 15.0], 22.0, 14.0), Some(RouteHit::Waypoint(0)));
        // Mid-leg, a little off the line: the leg.
        assert_eq!(hit_route(&ROUTE, [50.0, 10.0], 22.0, 14.0), Some(RouteHit::Leg(0)));
        assert_eq!(hit_route(&ROUTE, [108.0, 50.0], 22.0, 14.0), Some(RouteHit::Leg(1)));
        // Open water.
        assert_eq!(hit_route(&ROUTE, [50.0, 50.0], 22.0, 14.0), None);
        // Past the end of a leg is not on it: the leg is a segment.
        assert_eq!(hit_route(&ROUTE, [-40.0, 0.0], 22.0, 14.0), None);
    }

    /// Near the corner both legs and the mark are in reach: the mark wins,
    /// and of two marks in reach, the nearer.
    #[test]
    fn a_mark_wins_over_its_legs_and_the_nearer_mark_over_the_farther() {
        assert_eq!(hit_route(&ROUTE, [92.0, 8.0], 22.0, 14.0), Some(RouteHit::Waypoint(1)));
        let close = [[0.0, 0.0], [30.0, 0.0]];
        assert_eq!(hit_route(&close, [20.0, 0.0], 22.0, 14.0), Some(RouteHit::Waypoint(1)));
        assert_eq!(hit_route(&close, [10.0, 0.0], 22.0, 14.0), Some(RouteHit::Waypoint(0)));
    }

    #[test]
    fn a_route_with_no_legs_or_no_marks_is_never_hit_on_a_leg() {
        assert_eq!(hit_route(&[], [0.0, 0.0], 22.0, 14.0), None);
        assert_eq!(hit_route(&[[0.0, 0.0]], [50.0, 0.0], 22.0, 14.0), None);
        assert_eq!(hit_route(&[[0.0, 0.0]], [5.0, 0.0], 22.0, 14.0), Some(RouteHit::Waypoint(0)));
        // Two marks in the same place: a leg of no length divides by nothing.
        assert_eq!(hit_route(&[[0.0, 0.0], [0.0, 0.0]], [40.0, 0.0], 22.0, 14.0), None);
    }
}

/// Whether a route is drawn on the chart: ticked, or being followed (the
/// route being followed is always drawn).
fn route_shown(visible: &std::collections::HashSet<uuid::Uuid>, id: uuid::Uuid, active: bool) -> bool {
    active || visible.contains(&id)
}

#[cfg(test)]
mod shown_tests {
    /// Unticking takes effect at once and ticking again puts it back; the
    /// route being followed is shown whatever the box says.
    #[test]
    fn a_route_is_shown_when_ticked_or_followed() {
        let id = uuid::Uuid::new_v4();
        let mut visible = std::collections::HashSet::new();
        assert!(!super::route_shown(&visible, id, false));
        assert!(super::route_shown(&visible, id, true));
        visible.insert(id);
        assert!(super::route_shown(&visible, id, false));
        visible.remove(&id);
        assert!(!super::route_shown(&visible, id, false));
    }
}

#[cfg(test)]
mod overlay_tests {
    use super::*;
    use egui::{pos2, Rect};

    fn view() -> Rect {
        Rect::from_min_max(pos2(0.0, 0.0), pos2(1000.0, 700.0))
    }

    /// The bug: a leg long enough that both its ends lie outside the view was
    /// dropped, and the route stopped at the edge of the screen. A fifteen
    /// mile leg zoomed in on is exactly that leg.
    #[test]
    fn a_leg_crossing_the_view_is_drawn_even_though_neither_end_is_in_it() {
        // Straight through, left to right.
        assert!(leg_may_show(view(), pos2(-5000.0, 350.0), pos2(6000.0, 350.0)));
        // Straight through, top to bottom.
        assert!(leg_may_show(view(), pos2(500.0, -4000.0), pos2(500.0, 4000.0)));
        // Corner to corner.
        assert!(leg_may_show(
            view(),
            pos2(-3000.0, -3000.0),
            pos2(4000.0, 4000.0)
        ));
    }

    /// Legs that cannot touch the view are still skipped — the point of the
    /// test is to save work, and a route may run off the far side of the world.
    #[test]
    fn a_leg_that_cannot_touch_the_view_is_skipped() {
        assert!(!leg_may_show(view(), pos2(-900.0, 350.0), pos2(-100.0, 350.0)));
        assert!(!leg_may_show(view(), pos2(1100.0, 0.0), pos2(4000.0, 700.0)));
        assert!(!leg_may_show(view(), pos2(0.0, -900.0), pos2(1000.0, -50.0)));
        assert!(!leg_may_show(view(), pos2(0.0, 800.0), pos2(1000.0, 5000.0)));
    }

    /// Zoomed in on an ocean leg, ten million points long, only the piece on
    /// the screen is dashed: from edge to edge, on the leg, and begun a whole
    /// number of dashes from its start.
    #[test]
    fn a_long_leg_is_dashed_only_on_the_screen() {
        let (a, b) = (pos2(-6e6, 350.0), pos2(4e6, 350.0));
        let [p, q] = dashes_on_screen(view(), a, b, 14.0).expect("crosses the view");
        assert!((-15.0..=0.0).contains(&p.x) && (q.x - 1000.0).abs() < 1.0, "{p:?} {q:?}");
        assert_eq!((p.y, q.y), (350.0, 350.0));
        assert_eq!((p.x as f64 + 6e6).rem_euclid(14.0).round() as i64 % 14, 0);
        // One wholly inside is left as it is, either way about.
        let (a, b) = (pos2(900.0, 600.0), pos2(100.0, 50.0));
        assert_eq!(dashes_on_screen(view(), a, b, 14.0), Some([a, b]));
        assert_eq!(dashes_on_screen(view(), pos2(-50.0, 900.0), pos2(1100.0, 900.0), 14.0), None);
    }

    /// A leg with an end inside is always drawn, which is what the old test
    /// got right and must not be lost.
    #[test]
    fn a_leg_with_an_end_in_the_view_is_drawn() {
        assert!(leg_may_show(view(), pos2(500.0, 350.0), pos2(9000.0, 350.0)));
        assert!(leg_may_show(view(), pos2(-9000.0, 350.0), pos2(10.0, 10.0)));
    }

    /// A waypoint that failed to project must not take the draw call with it.
    #[test]
    fn a_leg_that_is_not_a_number_is_refused() {
        assert!(!leg_may_show(view(), pos2(f32::NAN, 350.0), pos2(500.0, 350.0)));
        assert!(!leg_may_show(
            view(),
            pos2(500.0, 350.0),
            pos2(500.0, f32::INFINITY)
        ));
    }
}
