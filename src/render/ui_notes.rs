//! Notes on the chart, as pencilled on a paper one: a small sheet of paper
//! standing on the spot, and its words on the card of a tap.
//!
//! A note is a mark in the store's `waypoints.gpx`, so other plotters read
//! it, and marks from other plotters are notes here.

use egui::{pos2, vec2, Color32, Context, Pos2, Rect, RichText, Shape, Stroke, Vec2};
use uuid::Uuid;

use super::chart_view::ChartView;
use super::ui::UiAction;
use crate::geo::LatLon;

#[derive(Debug, Clone, PartialEq)]
pub struct NoteView {
    pub id: Uuid,
    pub at: LatLon,
    pub text: String,
}

/// A note being written.
#[derive(Debug, Clone, PartialEq)]
pub struct NoteDraft {
    pub id: Uuid,
    pub text: String,
    /// What is saved now; empty for a new note.
    pub saved: String,
    /// Why it could not be saved.
    pub error: String,
    /// Not shown yet: the field takes the keyboard once.
    fresh: bool,
}

impl NoteDraft {
    pub fn new(note: Option<&NoteView>) -> Self {
        let saved = note.map(|n| n.text.clone()).unwrap_or_default();
        Self {
            id: note.map_or_else(Uuid::new_v4, |n| n.id),
            text: saved.clone(),
            saved,
            error: String::new(),
            fresh: true,
        }
    }

    /// Words that closing the card would lose.
    pub fn unsaved(&self) -> bool {
        self.text.trim() != self.saved.trim()
    }
}

const SHEET: Vec2 = vec2(18.0, 18.0);
/// From the spot up to the sheet.
const STEM: f32 = 8.0;
/// What a finger hits.
const TOUCH: Vec2 = vec2(44.0, 44.0);

fn sheet_at(spot: Pos2) -> Rect {
    Rect::from_center_size(spot - vec2(0.0, STEM + SHEET.y / 2.0), SHEET)
}

/// The note whose sheet is under this point: the nearest, where two are.
pub fn hit(chart: &ChartView, notes: &[NoteView], point: Pos2) -> Option<Uuid> {
    let middle = |n: &NoteView| sheet_at(chart.at(n.at)).center();
    notes
        .iter()
        .filter(|n| Rect::from_center_size(middle(n), TOUCH).contains(point))
        .min_by(|a, b| middle(a).distance(point).total_cmp(&middle(b).distance(point)))
        .map(|n| n.id)
}

/// The sheets, their points on the spots they are about.
pub fn draw(ctx: &Context, chart: &ChartView, notes: &[NoteView]) {
    let painter = ctx.layer_painter(egui::LayerId::background());
    let theme = crate::render::theme::current();
    let paper = theme.dim(Color32::from_rgb(255, 232, 110));
    let pencil = Stroke::new(1.5_f32, theme.dim(Color32::from_rgb(60, 50, 20)));
    let on_screen = ctx.screen_rect().expand(40.0);
    for note in notes {
        let spot = chart.at(note.at);
        if !on_screen.contains(spot) {
            continue;
        }
        let r = sheet_at(spot);
        let x = spot.x;
        let outline = vec![
            r.left_top(),
            r.right_top(),
            r.right_bottom(),
            pos2(x + 4.0, r.bottom()),
            spot,
            pos2(x - 4.0, r.bottom()),
            r.left_bottom(),
        ];
        painter.rect_filled(r, 0.0, paper);
        painter.add(Shape::convex_polygon(vec![outline[3], spot, outline[5]], paper, Stroke::NONE));
        painter.add(Shape::closed_line(outline, pencil));
        for (line, short) in [(5.0, 0.0), (9.0, 0.0), (13.0, 5.0)] {
            let y = r.top() + line;
            painter.line_segment([pos2(r.left() + 4.0, y), pos2(r.right() - 4.0 - short, y)], pencil);
        }
    }
}

/// The words of a note on the card: all of them, however many.
pub fn words(ui: &mut egui::Ui, note: &NoteView) {
    let text = if note.text.is_empty() { "Mark without a name" } else { &note.text };
    egui::ScrollArea::vertical().id_salt("note-words").max_height(110.0).show(ui, |ui| {
        // Room for Close at the right of it.
        ui.set_max_width(ui.available_width() - 90.0);
        ui.add(egui::Label::new(RichText::new(text).strong()).wrap());
    });
}

/// The field a note is written in, on the card of the place it is about.
pub fn editor(ui: &mut egui::Ui, draft: &mut Option<NoteDraft>, at: [f64; 2], actions: &mut Vec<UiAction>) {
    let Some(d) = draft else { return };
    let [lat, lon] = at;
    egui::ScrollArea::vertical().id_salt("note-field").max_height(110.0).show(ui, |ui| {
        let field = ui.add(
            egui::TextEdit::multiline(&mut d.text)
                .hint_text("e.g. Good holding, 4 m. Noisy in west wind")
                .desired_rows(3)
                .desired_width(520.0_f32.min(ui.available_width() - 12.0)),
        );
        if std::mem::take(&mut d.fresh) {
            field.request_focus();
        }
    });
    if !d.error.is_empty() {
        ui.add(egui::Label::new(RichText::new(&d.error).color(crate::render::theme::current().red)).wrap());
    }
    let mut cancel = false;
    ui.horizontal_wrapped(|ui| {
        if ui.add_enabled(!d.text.trim().is_empty(), super::ui::main_button("Save")).clicked() {
            actions.push(UiAction::NoteSave { id: d.id, lat, lon, text: d.text.trim().to_string() });
        }
        cancel = ui.button("Cancel").clicked();
        let ask = super::ui::AskTwice::new(("note", d.id));
        let delete = if ask.armed(ui.ctx()) { "Tap again to delete" } else { "Delete note" };
        if !d.saved.is_empty() && ui.button(delete).clicked() && ask.tapped(ui.ctx()) {
            actions.push(UiAction::NoteDelete { id: d.id });
        }
    });
    if cancel {
        *draft = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two notes 40 points apart: each answers to its own sheet, which
    /// stands above the spot, and open water to neither.
    #[test]
    fn a_tap_finds_the_note_it_is_on() {
        let (x, y) = crate::render::Projection::to_mercator(56.0, 10.0);
        let chart = ChartView { camera: crate::render::camera::Camera::new(x, y, 10.0, 800.0, 600.0), ppp: 1.0 };
        let metres_to_lon = |m: f64| m / (111_320.0 * 56f64.to_radians().cos());
        let step = 40.0 * chart.metres_per_point(56.0) as f64;
        let note = |n: u128, lon| NoteView { id: Uuid::from_u128(n), at: LatLon::new(56.0, lon), text: "x".into() };
        let notes = [note(1, 10.0), note(2, 10.0 + metres_to_lon(step))];
        let spot = pos2(400.0, 300.0);
        assert_eq!(hit(&chart, &notes, spot - vec2(0.0, 17.0)), Some(Uuid::from_u128(1)));
        assert_eq!(hit(&chart, &notes, spot + vec2(38.0, -17.0)), Some(Uuid::from_u128(2)));
        assert_eq!(hit(&chart, &notes, spot), Some(Uuid::from_u128(1)), "the point itself");
        assert_eq!(hit(&chart, &notes, spot + vec2(0.0, 40.0)), None);
    }
}
