//! The boat window: what the router must know of her, and the rest under
//! Advanced.
//!
//! The specs are not decoration. Draft and mast height become the routers'
//! safety envelope — what water is deep enough, what bridge is high
//! enough — and so they are asked first and alone. Everything else has a
//! default a crew can sail on, and is one tap further.

use crate::render::ui::ShowWindow as _;
use egui::{Context, RichText, ScrollArea, Window};

use super::ui::{list_row, stepper, stepper_unset, BoatView, UiAction, WeatherView};

pub fn window(
    ctx: &Context,
    boat: &mut BoatView,
    weather: &WeatherView,
    depth_unit: crate::signalk::units::DepthUnit,
    actions: &mut Vec<UiAction>,
) {
    let mut open = boat.open;
    Window::new("Boat")
        // No title-bar collapse: on a touchscreen it is an easy accidental
        // tap that leaves an empty title bar and no obvious way back.
        .collapsible(false)
        .open(&mut open)
        .default_width(400.0)
        .default_pos([120.0, 60.0])
        .show_fitted(ctx, |ui| {
            let mut edited = false;
            // Stored in metres, shown in the depth unit the instruments use:
            // a boat whose sounder reads feet has her draft in feet.
            let k = depth_unit.from_metres(1.0);
            let unit = format!(" {}", depth_unit.label());
            let length = |ui: &mut egui::Ui, label: &str, v: &mut f64, step: f64, max: f64, first: f64| {
                row(ui, label, |ui| {
                    let mut shown = *v * k;
                    let first = (first * k * 2.0).round() / 2.0;
                    let changed = stepper_unset(ui, &mut shown, step, 0.0..=max * k, 1, &unit, first);
                    if changed {
                        *v = shown / k;
                    }
                    changed
                })
            };
            edited |= row(ui, "Boat type", |ui| {
                ui.add(crate::render::ui::text_field(&mut boat.boat_type).hint_text("e.g. X-99").desired_width(190.0)).lost_focus()
            });
            edited |= length(ui, "Draft", &mut boat.draft_m, 0.1, 6.0, 1.5);
            note(ui, "Routes keep to water deep enough for it.");
            edited |= length(ui, "Mast height", &mut boat.air_draft_m, 0.5, 60.0, 15.0);
            note(ui, "From the water to the top of the mast. Routes keep clear of lower bridges and cables.");

            if boat.draft_m == 0.0 || boat.air_draft_m == 0.0 {
                note(ui, "Until it is set, it is estimated from her length.");
            }

            ui.add_space(6.0);
            egui::CollapsingHeader::new("Advanced").id_salt("boat-advanced").show_unindented(ui, |ui| {
                edited |= row(ui, "Name", |ui| {
                    ui.add(crate::render::ui::text_field(&mut boat.name).desired_width(190.0)).lost_focus()
                });
                edited |= length(ui, "Length", &mut boat.loa_m, 0.1, 60.0, 10.0);
                edited |= length(ui, "Beam", &mut boat.beam_m, 0.1, 15.0, 3.3);
                edited |= row(ui, "Engine speed", |ui| {
                    stepper_unset(ui, &mut boat.motor_kt, 0.5, 0.0..=30.0, 1, " kn", 5.0)
                });
                note(ui, "Not set: the engine is planned for in calms and narrow water only, at 4 kn.");

                ui.add_space(6.0);
                ui.label("Go out in");
                ui.horizontal_wrapped(|ui| {
                    for c in crate::nav::Comfort::ALL {
                        edited |= ui.selectable_value(&mut boat.comfort, c, c.label()).changed();
                    }
                });
                let l = boat.comfort.limits(boat.loa_m);
                note(
                    ui,
                    &format!(
                        "Wind up to {:.0} kn, gusts {:.0} kn, waves {:.1} m, and {:.0} kn of wind against a 2 kn current.",
                        l.wind_kt, l.gust_kt, l.wave_m, l.opposed / 2.0
                    ),
                );

                ui.add_space(6.0);
                ui.label("Share of her top sailing speed");
                edited |= row(ui, "By day", |ui| stepper(ui, &mut boat.polar_day_pct, 5.0, 50.0..=100.0, 0, " %"));
                edited |= row(ui, "By night", |ui| stepper(ui, &mut boat.polar_night_pct, 5.0, 50.0..=100.0, 0, " %"));
                note(ui, "100 % is a racing crew on a good day.");

                ui.add_space(6.0);
                certificates(ui, boat, weather, actions);
            });
            if edited {
                // A boat's numbers are worth remembering the moment they are
                // typed; nobody re-enters their draft twice happily.
                actions.push(UiAction::SettingsChanged);
            }
        });
    boat.open = open;
}

/// A label and its control, the controls in one column.
fn row(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui) -> bool) -> bool {
    ui.horizontal(|ui| {
        let start = ui.cursor().left();
        ui.label(label);
        ui.add_space((start + 100.0 - ui.cursor().left()).max(0.0));
        add(ui)
    })
    .inner
}

fn note(ui: &mut egui::Ui, text: &str) {
    ui.add(egui::Label::new(RichText::new(text).small().weak()).wrap());
}

/// Her sailing speeds, from a sister's racing certificate.
fn certificates(ui: &mut egui::Ui, boat: &mut BoatView, weather: &WeatherView, actions: &mut Vec<UiAction>) {
    ui.label("Sailing speeds from an ORC racing certificate");
    ui.horizontal_wrapped(|ui| {
        let field = ui.add(crate::render::ui::text_field(&mut boat.search).hint_text("Class or name, e.g. Luffe 40").desired_width(190.0));
        egui::ComboBox::from_id_salt("orc-country")
            .width(70.0)
            .selected_text(if boat.country.is_empty() || boat.country == "ALL" { "All" } else { &boat.country })
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut boat.country, "ALL".to_string(), "All");
                for c in crate::nav::orc::COUNTRIES {
                    ui.selectable_value(&mut boat.country, c.to_string(), *c);
                }
            });
        let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if (ui.add_enabled(!boat.busy, egui::Button::new("Find")).clicked() || entered) && !boat.busy {
            actions.push(UiAction::BoatSearch { query: boat.search.clone(), country: boat.country.clone() });
        }
    });
    if boat.busy {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.add(egui::Label::new(&boat.status).wrap());
        });
    } else if !boat.status.is_empty() {
        ui.add(egui::Label::new(&boat.status).wrap());
    }
    ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
        for (index, hit) in boat.results.iter().enumerate() {
            let mut about = format!("{:.1} m, draft {:.2} m", hit.loa_m, hit.draft_m);
            if !hit.name.is_empty() {
                about = format!("\"{}\", {about}", hit.name);
            }
            if !hit.year.is_empty() && hit.year != "0" {
                about.push_str(&format!(", {}", hit.year));
            }
            if list_row(ui, &hit.class, &about).clicked() {
                actions.push(UiAction::BoatUsePolar { index });
            }
        }
    });
    let polar = std::path::Path::new(weather.polar_path.trim()).file_stem().and_then(|s| s.to_str()).unwrap_or("");
    note(ui, &if polar.is_empty() { "In use: a ten-metre cruiser.".to_string() } else { format!("In use: {polar}.") });
}
