//! The boat window: who she is, what she needs, and where her polar
//! comes from.
//!
//! The specs are not decoration. Draft and air draft become the routers'
//! safety envelope — what water is deep enough, what bridge is high
//! enough — and the polar found here is the speed model every sailing
//! plan stands on. One window, because on a boat these are one subject.

use crate::render::ui::ShowWindow as _;
use egui::{Context, RichText, ScrollArea, Window};

use super::ui::{BoatView, UiAction, WeatherView};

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
        .default_size([520.0, 420.0])
        .default_pos([120.0, 60.0])
        // Inside the space the menu bar and instrument strip leave: a window
        // over the menu bar hides the very button that closes it.
        .constrain_to(ctx.available_rect())
        .show_fitted(ctx, |ui| {
            let mut edited = false;
            ui.horizontal(|ui| {
                ui.label(RichText::new("Name:").weak());
                edited |= ui
                    .add(egui::TextEdit::singleline(&mut boat.name).desired_width(140.0))
                    .lost_focus();
                ui.label(RichText::new("Type:").weak());
                edited |= ui
                    .add(
                        egui::TextEdit::singleline(&mut boat.boat_type)
                            .hint_text("e.g. X-99")
                            .desired_width(140.0),
                    )
                    .lost_focus();
            });
            ui.horizontal(|ui| {
                // Stored in metres, shown in the depth unit the instruments
                // use — a boat whose sounder reads feet has her draft in feet.
                let k = depth_unit.from_metres(1.0);
                let suffix = format!(" {}", depth_unit.label());
                let mut field = |ui: &mut egui::Ui, label: &str, v: &mut f64, max: f64| {
                    ui.label(RichText::new(label).weak());
                    let mut shown = *v * k;
                    if crate::render::ui::stepper(ui, &mut shown, 0.1, 0.0..=max * k, 2, suffix.as_str()) {
                        *v = shown / k;
                        edited = true;
                    }
                };
                field(ui, "LOA", &mut boat.loa_m, 60.0);
                field(ui, "beam", &mut boat.beam_m, 15.0);
                field(ui, "draft", &mut boat.draft_m, 6.0);
                field(ui, "air draft", &mut boat.air_draft_m, 60.0);
            });
            ui.horizontal(|ui| {
                ui.label(RichText::new("engine").weak());
                edited |= crate::render::ui::stepper(ui, &mut boat.motor_kt, 0.5, 0.0..=30.0, 1, " kn");
                ui.label(
                    RichText::new("Zero: used only in a calm or narrow water, at 4 kn.").weak(),
                );
            });
            ui.horizontal(|ui| {
                ui.label(RichText::new("polar").weak());
                let mut share = |ui: &mut egui::Ui, v: &mut f64, when: &str| {
                    edited |= crate::render::ui::stepper(ui, v, 5.0, 50.0..=100.0, 0, "%");
                    ui.label(RichText::new(when).weak());
                };
                share(ui, &mut boat.polar_day_pct, "by day");
                share(ui, &mut boat.polar_night_pct, "by night");
                ui.label(RichText::new("Polars are for a racing crew: 100% is as good as it gets.").weak());
            });
            ui.horizontal(|ui| {
                ui.label(RichText::new("weather").weak());
                for c in crate::nav::Comfort::ALL {
                    edited |= ui.selectable_value(&mut boat.comfort, c, c.label()).changed();
                }
                let l = boat.comfort.limits(boat.loa_m);
                ui.label(
                    RichText::new(format!(
                        "Up to {:.0} kn, gusts {:.0} kn, waves {:.1} m, {:.0} kn against a 2 kn current",
                        l.wind_kt, l.gust_kt, l.wave_m, l.opposed / 2.0
                    ))
                    .weak(),
                );
            });
            if edited {
                // A boat's numbers are worth remembering the moment they are
                // typed; nobody re-enters their draft twice happily.
                actions.push(UiAction::SettingsChanged);
            }
            ui.label(
                RichText::new(
                    "Routes keep to the depth, bridges and weather set here. \
                     Anything left at zero is estimated from the boat's length.",
                )
                .small()
                .weak(),
            );

            ui.separator();
            ui.label(RichText::new("Find the polar (ORC certificates)").strong());
            ui.horizontal(|ui| {
                let search_edit = ui.add(
                    egui::TextEdit::singleline(&mut boat.search)
                        .hint_text("class or boat name, e.g. Luffe 40")
                        .desired_width(200.0),
                );
                egui::ComboBox::from_id_salt("orc-country")
                    .selected_text(if boat.country.is_empty() { "ALL" } else { &boat.country })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut boat.country, "ALL".to_string(), "ALL");
                        for c in crate::nav::orc::COUNTRIES {
                            ui.selectable_value(&mut boat.country, c.to_string(), *c);
                        }
                    });
                let entered = search_edit.lost_focus()
                    && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (ui.button("Search").clicked() || entered) && !boat.busy {
                    actions.push(UiAction::BoatSearch {
                        query: boat.search.clone(),
                        country: boat.country.clone(),
                    });
                }
            });
            if boat.busy {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new(&boat.status).small());
                });
            } else if !boat.status.is_empty() {
                ui.label(RichText::new(&boat.status).small());
            }

            if !boat.results.is_empty() {
                ui.add_space(4.0);
                ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                    for (i, hit) in boat.results.iter().enumerate() {
                        ui.horizontal(|ui| {
                            if ui.button("Use").clicked() {
                                actions.push(UiAction::BoatUsePolar { index: i });
                            }
                            ui.label(RichText::new(&hit.class).strong());
                            let mut detail = format!(
                                "{:.1} m, draft {:.2} m",
                                hit.loa_m, hit.draft_m
                            );
                            if !hit.name.is_empty() {
                                detail = format!("\"{}\" — {detail}", hit.name);
                            }
                            if !hit.year.is_empty() && hit.year != "0" {
                                detail.push_str(&format!(", {}", hit.year));
                            }
                            ui.label(RichText::new(detail).weak().small());
                        });
                    }
                });
            }

            ui.add_space(4.0);
            let polar_label = if weather.polar_path.trim().is_empty() {
                "Polar in use: built-in ~10 m cruiser".to_string()
            } else {
                format!("Polar in use: {}", weather.polar_path)
            };
            ui.label(RichText::new(polar_label).small().weak());
        });
    boat.open = open;
}
