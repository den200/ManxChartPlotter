//! Manx without a screen: the boat, the routes, the weather, the alarms,
//! the charts on disk and what the windows hold. Nothing here draws or knows
//! of a camera. A screen says what it is looking at ([`Eye`]), sends what was
//! asked in its windows ([`Core::act`]) and shows what it finds here.
//! See `doc/ios-companion.md`.

mod boat;
mod charts;
#[cfg(test)]
mod drive;
mod plans;
mod routes;
pub(crate) mod settings;

use std::sync::Arc;
use std::time::Instant;

use crate::cache::CachedDecryptor;
use crate::decrypt::KeyStore;
use crate::render::ui::UiAction;
use crate::senc::ChartCatalog;
use charts::{ChartLoad, FreeEvent};
use plans::{JobGuard, ReadyPlan, RouteNetEvent};
use routes::{resolve_waypoint, unique_route_name, RouteDrag, RouteSnapshot};
use settings::SETTINGS_UNREADABLE;

pub struct Core {
    /// A chart folder loading on a worker thread.
    pub(crate) chart_load: Option<ChartLoad>,
    /// Charts changed on disk while a folder was loading: the folder to load
    /// after it, and whether to keep the view.
    pub(crate) reload_wanted: Option<(std::path::PathBuf, bool)>,
    /// A chart folder waiting for its o-charts licence agreement to be
    /// accepted, and whether opening it keeps the view.
    pub(crate) eula_waiting: Option<(std::path::PathBuf, bool)>,
    /// Answers from the free-chart (NOAA) workers.
    pub(crate) free_rx: std::sync::mpsc::Receiver<FreeEvent>,
    pub(crate) free_tx: std::sync::mpsc::Sender<FreeEvent>,
    /// Set to stop the NOAA download in progress.
    pub(crate) free_cancel: Arc<std::sync::atomic::AtomicBool>,
    /// A download worker is running — true until it has let go of its
    /// files, which after a Cancel can be a while after the row went back.
    pub(crate) free_installing: Arc<std::sync::atomic::AtomicBool>,
    /// NOAA workers still running.
    pub(crate) free_jobs: usize,
    /// What the windows show and what has been typed into them.
    pub(crate) views: crate::render::ui::Views,
    /// The chart shop, on its own thread. Created on first use, because most
    /// sessions never open it.
    pub(crate) shop: Option<crate::shop::service::ShopService>,
    /// "Remember me" was ticked for the sign-in under way.
    pub(crate) shop_remember: bool,
    /// A remembered o-charts session has been tried this run.
    pub(crate) shop_resume_tried: bool,
    /// The Signal K stream, on its own thread. Also created on first use — a
    /// chart table with no boat around it should not open a socket.
    pub(crate) signalk: Option<crate::signalk::SignalKService>,
    /// What every boat is doing, as last heard — ours and the AIS traffic.
    pub(crate) fleet: crate::signalk::Fleet,
    /// The user's waypoints and routes, loaded on first use.
    pub(crate) route_store: Option<crate::nav::RouteStore>,
    /// Active-route following state, when a route is activated.
    pub(crate) route_follow: Option<crate::nav::Following>,
    pub(crate) steady: crate::nav::Steady,
    /// Results coming back from route network jobs (Signal K PUT/GET).
    pub(crate) route_net_rx: Option<std::sync::mpsc::Receiver<RouteNetEvent>>,
    pub(crate) route_net_tx: Option<std::sync::mpsc::Sender<RouteNetEvent>>,
    /// Where chart sets live — the directory Manx was pointed at, which is
    /// also where a downloaded set is unpacked so it sits beside the others.
    pub(crate) chart_root: Option<std::path::PathBuf>,
    /// The MANX_PLAN capture hook has run (it must fire exactly once).
    pub(crate) env_plan_fired: bool,
    /// The address the user configured, while `MANX_SIGNALK` overrides it
    /// for this run. Written back on save so a test address cannot become
    /// the boat's.
    pub(crate) signalk_override_saved: Option<String>,
    /// The wind field the overlay draws, when one is loaded.
    pub(crate) wind_forecast: Option<crate::nav::grib::GribForecast>,
    /// The surface current the overlay draws, likewise. Fetched separately
    /// from the wind — it is a different service and a much smaller answer,
    /// and waiting for the GRIB to arrive before showing the tide's set would
    /// be the tail wagging the dog.
    pub(crate) current_forecast: Option<crate::nav::currents::CurrentForecast>,
    /// Worker threads reporting to the route-network channel that have not
    /// yet ended. The event loop keeps polling while any are outstanding —
    /// nothing else would wake it to collect their results.
    pub(crate) route_net_jobs: usize,
    /// The plans behind the card's departures.
    pub(crate) ready_plans: Vec<ReadyPlan>,
    /// A followed route is being held against the newest forecast, and when
    /// that was last done.
    pub(crate) replanning: bool,
    /// The route was changed while it was: the answer is of no use.
    pub(crate) replan_outdated: bool,
    /// The crew wait for its answer.
    pub(crate) replan_asked: bool,
    pub(crate) replanned_at: Option<chrono::DateTime<chrono::Utc>>,
    /// The names on the charts, once the search has been opened, and the
    /// flag that stops their being read.
    pub(crate) place_names: crate::nav::places::PlaceNames,
    /// Charts of this folder that could not be read.
    pub(crate) unread: std::collections::BTreeSet<String>,
    pub(crate) place_stop: Arc<std::sync::atomic::AtomicBool>,
    /// The last place planned to by name, and the position it stands for.
    pub(crate) named_place: Option<(String, String)>,
    pub(crate) route_undo: Vec<RouteSnapshot>,
    /// The waypoint under the finger, while one is being dragged.
    pub(crate) route_drag: Option<RouteDrag>,
    /// A place the next point forecast was asked for by name ("Weather
    /// here" on a tap), instead of the middle of the screen. Taken once.
    pub(crate) weather_at: Option<crate::geo::LatLon>,
    /// Which point forecast was asked for last.
    pub(crate) point_asked: u64,
    /// A current field is on its way.
    pub(crate) current_busy: bool,
    /// What the screen now giving the orders is looking at.
    pub(crate) eye: Eye,
    /// Asked of the screen: show all of this.
    pub(crate) look: Option<Vec<crate::geo::LatLon>>,
    /// Charts just opened, for the screen to draw.
    pub(crate) opened: Option<OpenedCharts>,
    /// The settings were read, so they may be saved. Without an interface
    /// they are not, and nothing may be written over what is on disk.
    pub(crate) settings_loaded: bool,
    /// Chart catalog (metadata only) - None for single chart mode
    pub(crate) catalog: Option<Arc<ChartCatalog>>,
    /// Key store for chart decryption (Arc for sharing)
    pub(crate) keys: Option<Arc<KeyStore>>,
    /// Raised alarms and when they last sounded.
    pub(crate) alarms: crate::nav::alarms::Alarms,
    /// The man overboard mark and the anchor watch, as kept on disk.
    pub(crate) watch: crate::nav::watch::Watch,
    /// When MOB was pressed ([`crate::clock::since_boot`]), if in this run.
    pub(crate) mob_pressed: Option<std::time::Duration>,
    /// When a watch from before a restart was taken up again.
    pub(crate) watch_restored: Option<Instant>,
    /// The logbook recorder; today's samples are its track.
    pub(crate) logbook: crate::nav::logbook::Recorder,
    /// The logbook window's rows, read from disk when it opens or changes.
    pub(crate) log_state: crate::render::ui_logbook::LogbookState,
    /// The open day's samples, for its track on the chart.
    pub(crate) log_samples: Vec<crate::nav::logbook::Sample>,
    /// The rows need reading again.
    pub(crate) log_dirty: bool,
    /// Something the windows or the chart show has changed.
    pub(crate) needs_redraw: bool,
}

impl Core {
    pub fn new() -> Self {
        let (free_tx, free_rx) = std::sync::mpsc::channel();
        Self {
            free_tx,
            free_rx,
            chart_load: None,
            reload_wanted: None,
            eula_waiting: None,
            free_cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            free_installing: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            free_jobs: 0,
            views: Default::default(),
            shop: None,
            shop_remember: false,
            shop_resume_tried: false,
            signalk: None,
            fleet: Default::default(),
            route_store: None,
            route_follow: None,
            steady: Default::default(),
            route_net_rx: None,
            route_net_tx: None,
            chart_root: None,
            env_plan_fired: false,
            signalk_override_saved: None,
            wind_forecast: None,
            current_forecast: None,
            route_net_jobs: 0,
            ready_plans: Vec::new(),
            replanning: false,
            replan_outdated: false,
            replan_asked: false,
            replanned_at: None,
            place_names: Default::default(),
            unread: Default::default(),
            place_stop: Default::default(),
            named_place: None,
            route_undo: Vec::new(),
            route_drag: None,
            weather_at: None,
            point_asked: 0,
            current_busy: false,
            eye: Eye::default(),
            look: None,
            opened: None,
            settings_loaded: false,
            catalog: None,
            keys: None,
            alarms: Default::default(),
            watch: Default::default(),
            mob_pressed: None,
            watch_restored: None,
            logbook: crate::nav::logbook::Recorder::new(crate::nav::logbook::dir()),
            log_state: Default::default(),
            log_samples: Vec::new(),
            log_dirty: true,
            needs_redraw: true,
        }
    }

    /// `MANX_PLAN="from;to[;motor]"` types the passage planner's fields
    /// and presses the button, so the whole flow can be captured without a
    /// keyboard. An empty `from` means the boat. Called from both init_ui
    /// and set_chart_root because the plan needs the pair of them and their
    /// order is an accident of startup; fires once.
    pub(crate) fn maybe_env_plan(&mut self) {
        if self.env_plan_fired || !self.settings_loaded || self.chart_root.is_none() {
            return;
        }
        self.env_plan_fired = true;

        // `MANX_WIND=1` opens the weather sheet and fetches for what is on
        // screen. Like the plan hook it has to wait for a view: at init_ui the
        // camera is still looking at 0°N 0°E, and the fetch would ask for the
        // wind over the Gulf of Guinea.
        // `MANX_WIND=fill` draws the barbs and the colour wash over the
        // chart with the sheet shut, which is how the layer itself is seen.
        if let Ok(mode) = std::env::var("MANX_WIND") {
            let fill = mode == "fill";
            self.views.wind.show = true;
            self.views.wind.fill = fill;
            self.views.sheet.show = !fill;
            self.spawn_wind_fetch();
            if !fill {
                self.spawn_point_fetch();
            }
        }

        let Ok(spec) = std::env::var("MANX_PLAN") else { return };
        let parts: Vec<String> = spec.split(';').map(str::to_string).collect();
        if parts.len() >= 2 {
            let sail = parts.get(2).map(|m| m != "motor").unwrap_or(true);
            self.views.plan.from = parts[0].clone();
            self.views.plan.to = parts[1].clone();
            self.plan_passage(&parts[0], &parts[1], sail);
        } else {
            log::warn!("MANX_PLAN must be 'from;to[;motor]'; ignoring '{spec}'");
        }
    }

    /// Take in what the boat, the network and the workers have to say.
    /// Whether the boat said anything.
    pub(crate) fn poll(&mut self) -> bool {
        self.poll_shop();
        self.poll_free_charts();
        self.poll_chart_load();
        let heard = self.poll_signalk();
        self.update_route_following();
        self.drain_route_net();
        self.keep_followed();
        self.update_watch();
        heard
    }

    /// Something the crew must know, over the chart until they answer it.
    /// Said again it is brought up to date; it never takes another's place.
    pub(crate) fn trouble(&mut self, what: &str, why: &dyn std::fmt::Display) {
        self.trouble_over(what);
        let text = &mut self.views.charts.trouble;
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&format!("{what}: {why}").replace('\n', " "));
        self.needs_redraw = true;
    }

    pub(crate) fn trouble_over(&mut self, what: &str) {
        let text = &mut self.views.charts.trouble;
        *text = text.lines().filter(|l| !l.starts_with(what)).collect::<Vec<_>>().join("\n");
    }

    /// Do what was asked in a window, on whichever screen.
    pub fn act(&mut self, action: UiAction) {
        match action {
            // The screen that sent these has done what there was to do.
            UiAction::DismissPick | UiAction::Zoom { .. } | UiAction::PlaceShow { .. } => {}
            UiAction::ShopSignIn {
                email,
                password,
                remember,
            } => {
                self.shop_remember = remember;
                // Unticked is a choice too: forget any session kept before.
                if !remember {
                    Self::forget_shop_session();
                }
                self.shop_sign_in(email, password);
            }
            UiAction::ShopRefresh => {
                self.shop_send(crate::shop::service::Request::Refresh);
            }
            UiAction::ShopSignOut => {
                Self::forget_shop_session();
                self.shop_send(crate::shop::service::Request::SignOut);
            }
            UiAction::ShopRegister { system_name } => {
                match Self::machine_fingerprint() {
                    Some(fingerprint) => self.shop_send(
                        crate::shop::service::Request::Register {
                            system_name,
                            fingerprint,
                        },
                    ),
                    None => {
                        self.views.shop.status = "No chart licence on this machine, so it \
                                          cannot be registered."
                            .into();
                    }
                }
            }
            UiAction::ShopDownload { chart_id } => {
                let installed = self.views.shop.installed.get(&chart_id).copied();
                let root = self.chart_root.clone().unwrap_or_else(|| "charts".into());
                self.views.shop.pending = None;
                self.shop_send(crate::shop::service::Request::Download {
                    chart_id,
                    installed,
                    root,
                });
            }
            UiAction::ShopConfirmDownload { chart_id } => {
                self.prepare_download(&chart_id);
            }
            UiAction::ShopCancelDownload => {
                self.views.shop.pending = None;
            }
            UiAction::SignalKConnect { url } => {
                let stream = crate::signalk::service::normalise_url(&url);
                if stream.is_empty() {
                    self.views.instruments.status = "Enter the address of your Signal K server"
                        .into();
                } else {
                    log::info!("signalk: connecting to {stream}");
                    // Another server may be another boat.
                    self.fleet.clear();
                    self.signalk
                        .get_or_insert_with(crate::signalk::SignalKService::new)
                        .connect(stream);
                    self.views.instruments.active = true;
                    self.save_settings();
                }
                self.needs_redraw = true;
            }
            UiAction::SignalKDisconnect => {
                if let Some(ref sk) = self.signalk {
                    sk.disconnect();
                }
                // Drop the readings with the connection. Keeping them would
                // leave a bar of numbers that look live and are not.
                self.fleet.clear();
                self.views.instruments.connected = false;
                self.views.instruments.active = false;
                self.views.instruments.status = "Not connected".into();
                self.views.instruments.available.clear();
                self.needs_redraw = true;
            }
            UiAction::FreeChartsRefresh => self.free_refresh(),
            UiAction::FreeChartsDownload { code } => self.free_download(code),
            UiAction::FreeChartsCancel => {
                self.free_cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                // The worker may be waiting on the network for up to a
                // minute before it sees the flag; the window need not.
                self.views.free.active = None;
                self.views.free.status = "Download cancelled.".into();
            }
            UiAction::FreeChartsRemove { code } => self.free_remove(&code),
            UiAction::RoutesOpen => {
                self.ensure_route_store();
                self.refresh_route_rows();
                // A route being drawn goes on being drawn: Done ends that.
                self.views.routes.open = !self.views.routes.open;
            }
            UiAction::RouteActivate { route_id } => {
                self.activate_route(route_id);
            }
            UiAction::RouteDeactivate => {
                self.deactivate_route();
                self.views.routes.status = "Following stopped".into();
            }
            UiAction::RouteExport { route_id } => {
                self.ensure_route_store();
                let store = self.route_store.as_ref();
                let name = store
                    .and_then(|s| s.route(route_id))
                    .map(|r| crate::export::file_name(&r.name, "gpx"))
                    .unwrap_or_else(|| "route.gpx".into());
                let status = match store.map(|s| s.route_gpx(route_id)) {
                    Some(Ok(xml)) => crate::export::save(&name, "application/gpx+xml", xml.as_bytes())
                        .unwrap_or_else(|e| e),
                    Some(Err(e)) => format!("Could not export {name}: {e}"),
                    None => "No route store".into(),
                };
                self.views.routes.status = status;
            }
            UiAction::RoutePublish { route_id } => {
                self.ensure_route_store();
                let base = crate::signalk::resources::http_base(&self.views.instruments.url);
                let job = self.route_store.as_ref().and_then(|s| {
                    s.route(route_id)
                        .map(|r| (r.clone(), s.waypoints.clone()))
                });
                match (base, job) {
                    (Some(base), Some((route, set))) => {
                        self.views.routes.net_busy = true;
                        self.views.routes.status = format!("Publishing \"{}\"…", route.name);
                        let tx = self.route_net_sender();
                        std::thread::spawn(move || {
                            let _done = JobGuard(tx.clone());
                            let client =
                                crate::signalk::resources::ResourcesClient::new(base);
                            let msg = match client.put_route(&route, &set) {
                                Ok(()) => format!("Published \"{}\" to Signal K", route.name),
                                Err(e) => format!("Signal K refused the route: {e}"),
                            };
                            let _ = tx.send(RouteNetEvent::Status(msg));
                        });
                    }
                    (None, _) => {
                        self.views.routes.status =
                            "Connect to the boat first, under More, Connection".into();
                    }
                    (_, None) => {}
                }
            }
            UiAction::WeatherRoute { route_id } => {
                self.ensure_route_store();
                let endpoints = self.route_store.as_ref().and_then(|s| {
                    let r = s.route(route_id)?;
                    let a = s.waypoints.get(*r.waypoints.first()?)?.position;
                    let b = s.waypoints.get(*r.waypoints.last()?)?.position;
                    Some((r.name.clone(), a, b))
                });
                match endpoints {
                    Some((name, a, b)) => self.spawn_wx_plan(a, b, format!("{name} (wx)"), false),
                    None => {
                        self.views.weather.status = "That route has no start and end".into();
                    }
                }
            }
            UiAction::PlanCancel => {
                // The workers notice at their next ring (or simply stay
                // quiet when they finish); the UI is free at once.
                crate::nav::isochrone::cancel_plans();
                self.views.weather.busy = false;
                self.replan_asked = false;
                self.views.weather.status = "Planning cancelled".into();
                self.needs_redraw = true;
            }
            UiAction::SettingsChanged | UiAction::DisplayChanged | UiAction::SafetyChanged => self.save_settings(),
            UiAction::AlarmsSilence => self.alarms.acknowledge(),
            UiAction::SoundTest => crate::sound::alarm(),
            UiAction::MobMark => self.mark_mob(),
            UiAction::MobClear => {
                self.watch.mob = None;
                self.alarms.set(crate::nav::alarms::AlarmKey::ManOverboard, None, Instant::now());
                self.save_watch();
                self.needs_redraw = true;
            }
            UiAction::AnchorDrop => {
                if let Some((at, true)) = self.own_fix() {
                    let radius = self.views.safety.anchor_radius_m as f64;
                    self.watch.anchor = Some(crate::nav::watch::Anchor { at, radius_m: radius });
                    self.save_watch();
                    // Heard now, or the window says that it cannot be: not
                    // found out at night.
                    if self.views.safety.sound {
                        crate::sound::alarm();
                    }
                }
            }
            UiAction::AnchorUp => {
                self.watch.anchor = None;
                self.alarms.set(crate::nav::alarms::AlarmKey::Anchor, None, Instant::now());
                self.save_watch();
            }
            UiAction::LogNoteAdd { day, text } => self.log_note(day, text),
            UiAction::LogNoteDelete(note) => {
                if let Err(e) = crate::nav::logbook::delete_note(self.logbook.dir(), &note) {
                    self.log_state.message = Some(format!("Could not delete the note: {e}"));
                }
                self.log_dirty = true;
            }
            UiAction::LogSelect { day } => {
                self.log_samples = day
                    .map(|d| {
                        if Some(d) == self.logbook.day {
                            self.logbook.today.clone()
                        } else {
                            crate::nav::logbook::read_day(self.logbook.dir(), d)
                        }
                    })
                    .unwrap_or_default();
                self.log_state.message = None;
                self.log_dirty = true;
            }
            UiAction::LogFit => self.log_fit(),
            UiAction::LogExport { day, csv } => self.log_export(day, csv),
            UiAction::LogDelete(day) => {
                if Some(day) == self.logbook.day {
                    // Today's recorder must not append to a file that
                    // is gone as if it were still whole.
                    self.logbook = crate::nav::logbook::Recorder::new(crate::nav::logbook::dir());
                }
                let gone = crate::nav::logbook::delete_day(self.logbook.dir(), day);
                self.log_samples.clear();
                self.log_state.message = Some(match gone {
                    Ok(()) => format!("Deleted {day}"),
                    Err(e) => format!("Could not delete {day}: {e}"),
                });
                self.log_dirty = true;
            }
            UiAction::ChartUpSet { mode } => {
                self.views.display.chart_up = mode;
                self.save_settings();
                self.needs_redraw = true;
            }
            UiAction::PlanTo { lat, lon, sail, name } => {
                let to = crate::geo::format_latlon(lat, lon);
                let from = self.views.plan.from.clone();
                self.named_place = name.map(|name| (to.clone(), name));
                self.views.plan.to = to.clone();
                self.plan_passage(&from, &to, sail);
            }
            UiAction::PlacesRead => self.spawn_place_names(),
            UiAction::PlaceSearch => self.search_places(),
            UiAction::RouteAddPoint { lat, lon } => {
                if self.views.routes.editing.is_none() {
                    self.create_route();
                }
                self.route_edit_append(crate::geo::LatLon::new(lat, lon));
            }
            UiAction::WeatherAt { lat, lon } => {
                self.weather_at = Some(crate::geo::LatLon::new(lat.clamp(-89.0, 89.0), lon));
                // A forecast asked for by place replaces the one
                // showing, as moving the chart and pressing Here does.
                self.views.sheet.data = None;
                self.spawn_point_fetch();
            }
            UiAction::RouteShow { route_id } => {
                self.show_route(route_id);
            }
            UiAction::PlanDismiss => {
                self.views.weather.planned = None;
                self.views.weather.cable_way = None;
                self.views.weather.departures.clear();
                self.views.weather.status.clear();
                self.ready_plans.clear();
                self.needs_redraw = true;
            }
            // The card is gone once its route is being drawn on.
            UiAction::PlanDeparture { index } if self.views.weather.planned.is_some() => self.show_plan(index),
            UiAction::PlanDeparture { .. } => {}
            UiAction::ReplanNow => self.spawn_replan(true),
            UiAction::RerouteTake => {
                let old = self.route_follow.as_ref().map(|f| f.route_id);
                let new = self.views.weather.reroute.as_ref().and_then(|r| r.route_id);
                if let Some(new) = new {
                    self.activate_route(new);
                    if let Some(old) = old {
                        self.views.routes.visible.remove(&old);
                    }
                    self.refresh_route_rows();
                    self.needs_redraw = true;
                }
                self.views.weather.reroute = None;
            }
            UiAction::RerouteKeep => self.drop_reroute(),
            UiAction::PlanUnderCable => {
                if let Some(w) = self.views.weather.cable_way.take() {
                    // Named for what it is, wherever the route is listed.
                    let name = format!("{} (UNDER CABLE)", w.name);
                    if w.sail {
                        self.spawn_wx_plan(w.from, w.to, name, true);
                    } else {
                        self.spawn_motor_plan(w.from, w.to, name, true);
                    }
                }
            }
            UiAction::FollowSet { on } => {
                self.views.instruments.follow = on;
                self.save_settings();
                self.needs_redraw = true;
            }
            UiAction::RouteCreate => {
                self.create_route();
            }
            UiAction::RouteDelete { route_id } => {
                self.ensure_route_store();
                // Following a route that is about to stop existing would
                // leave the strip guiding towards nothing.
                if self.views.routes.active == Some(route_id) {
                    self.deactivate_route();
                }
                let result = self
                    .route_store
                    .as_mut()
                    .map(|s| s.delete_route(route_id))
                    .transpose();
                match result {
                    Ok(_) => {
                        self.off_the_cards(route_id);
                        self.views.routes.status = "Route deleted".into();
                        self.views.routes.visible.remove(&route_id);
                        if self.views.routes.editing == Some(route_id) {
                            self.views.routes.editing = None;
                            self.views.routes.undo = None;
                            self.views.routes.selected = None;
                            self.route_undo.clear();
                            self.route_drag = None;
                        }
                    }
                    Err(e) => self.views.routes.status = format!("could not delete: {e}"),
                }
                self.refresh_route_rows();
                self.needs_redraw = true;
            }
            UiAction::RouteRename { route_id, name } => {
                self.edit_route(route_id, |route| {
                    route.name = name;
                    true
                });
            }
            UiAction::RouteEdit { route_id: None } => {
                self.finish_route_edit();
            }
            UiAction::RouteEdit { route_id } => {
                // Switching straight from one route to another still
                // finishes the first, so an empty one does not linger.
                if self.views.routes.editing.is_some() {
                    self.finish_route_edit();
                }
                // Which discards it if it was empty, and it may be this one.
                self.ensure_route_store();
                let route_id = route_id.filter(|id| self.route_store.as_ref().is_some_and(|s| s.route(*id).is_some()));
                self.views.routes.editing = route_id;
                self.views.routes.status = match route_id {
                    Some(_) => "tap the chart to add a waypoint".into(),
                    None => String::new(),
                };
                // Drawing happens on the chart: the window that was
                // covering it gets out of the way, and the strip
                // under the chart takes over. (List brings it back.)
                if route_id.is_some() {
                    self.views.routes.open = false;
                }
                if let Some(id) = route_id {
                    self.views.routes.visible.insert(id);
                    // Changed by hand, it is not to go with the plan.
                    self.off_the_cards(id);
                }
                self.needs_redraw = true;
            }
            UiAction::RouteWaypointDelete {
                route_id,
                index,
                waypoint,
            } => {
                let name = self
                    .route_store
                    .as_ref()
                    .and_then(|s| s.waypoints.get(waypoint))
                    .map(|w| w.name.clone())
                    .unwrap_or_default();
                let before = self.route_snapshot(route_id, &format!("Removed {name}"));
                let mut removed = false;
                self.edit_route(route_id, |route| {
                    let Some(at) = resolve_waypoint(route, index, waypoint) else {
                        return false;
                    };
                    route.waypoints.remove(at);
                    removed = true;
                    true
                });
                if removed {
                    self.push_route_undo(before);
                    self.views.routes.selected = None;
                }
            }
            UiAction::NoteSave { id, lat, lon, text } => self.save_note(id, crate::geo::LatLon::new(lat, lon), &text),
            UiAction::NoteDelete { id } => self.delete_note(id),
            UiAction::RouteWaypointUndo => {
                self.undo_route_edit();
            }
            UiAction::RouteWaypointMove {
                route_id,
                index,
                waypoint,
                delta,
            } => {
                let before = self.route_snapshot(route_id, "Reordered");
                let mut done = false;
                self.edit_route(route_id, |route| {
                    let Some(at) = resolve_waypoint(route, index, waypoint) else {
                        return false;
                    };
                    let Some(to) = at.checked_add_signed(delta as isize) else {
                        return false;
                    };
                    if to >= route.waypoints.len() {
                        return false;
                    }
                    route.waypoints.swap(at, to);
                    done = true;
                    true
                });
                if done {
                    self.push_route_undo(before);
                }
            }
            UiAction::RouteWaypointRename {
                route_id,
                index,
                waypoint,
                name,
            } => {
                self.ensure_route_store();
                let wp = self.route_store.as_ref().and_then(|s| {
                    let route = s.route(route_id)?;
                    let at = resolve_waypoint(route, index, waypoint)?;
                    let mut wp = s.waypoints.get(route.waypoints[at])?.clone();
                    wp.name = name;
                    Some(wp)
                });
                if let (Some(store), Some(wp)) = (self.route_store.as_mut(), wp) {
                    // Each route's GPX inlines its marks by value, so a
                    // mark renamed here is stale in every sibling route
                    // that shares it until they are written too. The
                    // store knows which those are.
                    if let Err(e) = store.update_waypoint(wp) {
                        self.route_not_saved(&e);
                    }
                }
                self.refresh_route_rows();
                self.needs_redraw = true;
            }
            UiAction::RouteReverse { route_id } => {
                let before = self.route_snapshot(route_id, "Reversed");
                self.edit_route(route_id, |route| {
                    route.waypoints.reverse();
                    true
                });
                self.push_route_undo(before);
            }
            UiAction::WindToggle => {
                let shown = &mut self.views.wind.show;
                *shown = !*shown;
                let showing = *shown;
                // Turning it on with nothing loaded fetches for what is
                // on screen — one click, not two.
                let empty = self.wind_forecast.is_none();
                if showing && empty {
                    self.spawn_wind_fetch();
                }
                self.needs_redraw = true;
            }
            UiAction::EulaAccept => {
                let gate = self.views.shop.eula.gate.take();
                if let Some(pending) = gate {
                    crate::shop::eula::accept(&pending.id);
                    self.save_settings();
                }
                if let Some((dir, keep_view)) = self.eula_waiting.take() {
                    self.start_chart_folder_load(dir, keep_view);
                }
            }
            UiAction::EulaDecline => {
                self.eula_waiting = None;
                self.views.shop.eula.gate = None;
                self.views.charts.status = "These charts are not open: the o-charts licence \
                     agreement was not accepted."
                    .into();
                self.needs_redraw = true;
            }
            UiAction::EulaRead => {
                let reading = match self.chart_root.as_deref() {
                    Some(dir) if crate::shop::eula::file_in(dir).is_some() => {
                        crate::shop::eula::read(dir)
                    }
                    _ => (
                        "o-charts".to_string(),
                        format!(
                            "No o-charts chart set is open. Each set carries its licence \
                             agreement, shown here once the set is open. o-charts publishes \
                             the agreement at:\n\n{}",
                            crate::shop::eula::URL
                        ),
                    ),
                };
                self.views.shop.eula.reading = Some(reading);
                self.needs_redraw = true;
            }
            UiAction::ChartFolderOpen { path } => {
                self.start_chart_folder_load(std::path::PathBuf::from(&path), false);
            }
            UiAction::ChartFolderReload => {
                if let Some(dir) = self.chart_root.clone() {
                    self.start_chart_folder_load(dir, true);
                }
            }
            UiAction::WeatherSheetToggle => {
                let sheet = &mut self.views.sheet;
                sheet.show = !sheet.show;
                let old = sheet.data.as_ref().is_none_or(|d| d.is_old(chrono::Utc::now().timestamp_millis()));
                let (showing, stale) = (sheet.show, old && !sheet.busy);
                // Opening it with nothing in it, or something old, fetches
                // for where the chart is looking — one click, not two, same
                // as the barbs have always done. The old stays until then.
                if showing && stale {
                    self.spawn_point_fetch();
                }
                self.needs_redraw = true;
            }
            UiAction::WeatherRefreshHere => {
                self.spawn_point_fetch();
                let (barbs, set) = (self.views.wind.show || self.views.wind.fill, self.views.sheet.current_field);
                if barbs {
                    self.spawn_wind_fetch();
                }
                if set {
                    self.spawn_current_fetch();
                }
            }
            UiAction::WindFillToggle => {
                let shown = &mut self.views.wind.fill;
                *shown = !*shown;
                let showing = *shown;
                // The wash and the barbs read the same field, so turning
                // it on with nothing loaded fetches once, exactly as the
                // barbs do.
                if showing && self.wind_forecast.is_none() {
                    self.spawn_wind_fetch();
                }
                self.needs_redraw = true;
            }
            UiAction::CurrentFieldToggle => {
                let shown = &mut self.views.sheet.current_field;
                *shown = !*shown;
                let showing = *shown;
                if showing && self.current_forecast.is_none() {
                    self.spawn_current_fetch();
                }
                self.needs_redraw = true;
            }
            UiAction::BoatSearch { query, country } => {
                self.spawn_orc_search(query, country);
            }
            UiAction::BoatUsePolar { index } => {
                self.adopt_orc_polar(index);
                self.save_settings();
            }
            UiAction::RoutesFetchSignalK => {
                self.ensure_route_store();
                match crate::signalk::resources::http_base(&self.views.instruments.url)
                {
                    Some(base) => {
                        self.views.routes.net_busy = true;
                        self.views.routes.status = "Fetching routes from Signal K…".into();
                        let tx = self.route_net_sender();
                        std::thread::spawn(move || {
                            let _done = JobGuard(tx.clone());
                            let client =
                                crate::signalk::resources::ResourcesClient::new(base);
                            match client.list_routes() {
                                Ok(entries) => {
                                    let routes: Vec<_> = entries
                                        .iter()
                                        .filter_map(|(id, v)| {
                                            crate::signalk::resources::resource_to_route(
                                                id, v,
                                            )
                                        })
                                        .collect();
                                    let _ = tx.send(RouteNetEvent::Fetched(routes));
                                }
                                Err(e) => {
                                    let _ = tx.send(RouteNetEvent::Status(format!(
                                        "Could not list Signal K routes: {e}"
                                    )));
                                }
                            }
                        });
                    }
                    None => {
                        self.views.routes.status =
                            "Connect to the boat first, under More, Connection".into();
                    }
                }
            }
        }
    }

    /// Back out of what the windows have open, one thing at a time.
    pub(crate) fn escape_window(&mut self) -> bool {
        if self.views.plan.picking.take().is_some() {
            self.needs_redraw = true;
            return true;
        }
        if self.views.routes.editing.is_some() {
            self.finish_route_edit();
            return true;
        }
        // Then the windows, one per press, the last-opened kind first as far
        // as a fixed order can guess it: the object-level ones before the
        // settings-level ones.
        for open in [
            &mut self.views.safety.guide_open,
            &mut self.views.display.more_open,
            &mut self.views.search.open,
            &mut self.views.safety.anchor_open,
            &mut self.views.logbook.open,
            &mut self.views.safety.open,
            &mut self.views.display.open,
            &mut self.views.boat.open,
            &mut self.views.routes.open,
            &mut self.views.instruments.open,
            &mut self.views.shop.open,
        ] {
            if *open {
                *open = false;
                self.needs_redraw = true;
                return true;
            }
        }
        false
    }

    /// Read the settings, take up the watch, and connect to the boat.
    pub fn start(&mut self) {
        self.views = Self::load_views();
        self.settings_loaded = true;
        // The notes on the chart are kept with the routes.
        self.ensure_route_store();
        // Seed the remembered folder before anything can save over it.
        // A session started on the test triangle, or on a folder named
        // once on the command line, still saves its settings when the
        // user moves an instrument — and an empty field written then
        // would quietly forget the boat's own charts.
        if let Some(dir) = Self::saved_chart_folder() {
            self.views.charts.chosen = dir.display().to_string();
        }
        if SETTINGS_UNREADABLE.load(std::sync::atomic::Ordering::Relaxed) {
            self.trouble("Some settings could not be read", &"they are back at their defaults. Check the boat's draft and the alarms.");
        }
        // Not for a capture, which shows the boat of its own run.
        if std::env::var_os("MANX_SHOT").is_none() {
            self.restore_watch();
        }
        // Charts on a stick that is not there: another folder opens, and
        // must not pass for the boat's own.
        if let Some(dir) = Self::saved_chart_folder().filter(|d| !d.is_dir()) {
            self.chart_folder_failed(&dir, "the folder is not there");
        }
        // `MANX_ROUTE_NEW="lat,lon;lat,lon;…"` builds a route by the
        // same path a tap takes, so the editor can be captured without
        // a pointer.
        if let Ok(spec) = std::env::var("MANX_ROUTE_NEW") {
            self.ensure_route_store();
            let route = crate::nav::Route::new(unique_route_name(self.route_store.as_ref()));
            let id = route.id;
            if let Some(store) = self.route_store.as_mut() {
                let _ = store.upsert_route(route);
            }
            self.views.routes.editing = Some(id);
            self.views.routes.visible.insert(id);
            for point in spec.split(';').filter(|s| !s.trim().is_empty()) {
                match crate::geo::parse_latlon(point) {
                    Some(p) => {
                        self.route_edit_append(p);
                    }
                    None => log::warn!("MANX_ROUTE_NEW: cannot read '{point}'"),
                }
            }
            self.refresh_route_rows();
        }
        // `MANX_BOAT="query[;country]"` opens the boat window and
        // fires the polar search, for captures. "1" just opens it.
        if let Ok(spec) = std::env::var("MANX_BOAT") {
            self.views.boat.open = true;
            if spec != "1" {
                let (query, country) = match spec.split_once(';') {
                    Some((q, c)) => (q.to_string(), c.to_string()),
                    None => (spec.clone(), "DEN".to_string()),
                };
                self.views.boat.search = query.clone();
                self.views.boat.country = country.clone();
                self.spawn_orc_search(query, country);
            }
        }
        // `MANX_PLAN_PICK=from|to` arms a planner pin at startup, so
        // the tap-to-fill path can be driven by MANX_PICK below.
        if let Ok(which) = std::env::var("MANX_PLAN_PICK") {
            self.views.plan.picking = match which.as_str() {
                "from" => Some(crate::render::ui::PlanPickTarget::From),
                "to" => Some(crate::render::ui::PlanPickTarget::To),
                _ => None,
            };
        }
        // `MANX_ROUTES_OPEN=1` opens the routes window at startup.
        if std::env::var("MANX_ROUTES_OPEN").is_ok_and(|v| v != "0") {
            self.ensure_route_store();
            self.refresh_route_rows();
            self.views.routes.open = true;
        }
        // `MANX_FOLLOW=1` activates the first stored route at startup,
        // so the guidance strip can be captured without a click.
        if std::env::var("MANX_FOLLOW").is_ok_and(|v| v != "0") {
            self.ensure_route_store();
            if let Some(id) = self
                .route_store
                .as_ref()
                .and_then(|s| s.routes().next())
                .map(|r| r.id)
            {
                self.activate_route(id);
            }
        }
        // `MANX_SHOP=1` opens the chart shop at startup, so it can be
        // captured without a click.
        let mut signalk_override_saved: Option<String> = None;
        // `MANX_INSTRUMENTS_OPEN=1` opens the instrument settings,
        // for the same reason.
        if std::env::var("MANX_INSTRUMENTS_OPEN").is_ok_and(|v| v != "0") {
            self.views.instruments.open = true;
        }
        if std::env::var("MANX_SHOP").is_ok_and(|v| v != "0") {
            self.views.shop.open = true;
            self.views.shop.email = std::env::var("MANX_SHOP_EMAIL").unwrap_or_default();
            // `MANX_SHOP=free` or `=folder` opens that tab.
            self.views.charts.tab = match std::env::var("MANX_SHOP").as_deref() {
                Ok("free") => crate::render::ui::ChartsTab::Free,
                Ok("folder") => crate::render::ui::ChartsTab::Folder,
                _ => crate::render::ui::ChartsTab::Shop,
            };
        }
        // `MANX_SIGNALK=<address>` overrides the saved server for
        // this run only. It used to claim it did not touch settings
        // while quietly doing exactly that: the override went into
        // the live view, and the next save — which any settings
        // change triggers — wrote it over the address the user had
        // actually configured. The real one is kept here and put
        // back at save time.
        // `MANX_LOG_OPEN=list|YYYY-MM-DD` opens the logbook on its
        // list or on a day, for captures.
        if let Ok(v) = std::env::var("MANX_LOG_OPEN") {
            self.views.logbook.open = true;
            if let Ok(day) = chrono::NaiveDate::parse_from_str(&v, "%Y-%m-%d") {
                self.views.logbook.selected = Some(day);
                self.log_samples = crate::nav::logbook::read_day(self.logbook.dir(), day);
            }
        }
        // `MANX_SAFETY=window|anchor|guide` opens the Alarms window,
        // the Anchor window or
        // the man overboard guide, for captures.
        // `MANX_GOTO=1` opens the Where to? window, for captures.
        if std::env::var("MANX_GOTO").is_ok_and(|v| v != "0") {
            self.views.search.open = true;
        }
        match std::env::var("MANX_SAFETY").as_deref() {
            Ok("anchor") => self.views.safety.anchor_open = true,
            Ok("window") => self.views.safety.open = true,
            Ok("guide") => self.views.safety.guide_open = true,
            _ => {}
        }
        if let Ok(url) = std::env::var("MANX_SIGNALK") {
            if !url.is_empty() {
                signalk_override_saved = Some(self.views.instruments.url.clone());
                self.views.instruments.url = url;
            }
        }
        self.signalk_override_saved = signalk_override_saved;
        self.maybe_env_plan();
        // Open the stream to the server this plotter was last using. A
        // chart plotter that has to be told to reconnect every time the
        // boat's power cycles is not a chart plotter.
        let url = self.views.instruments.url.clone();
        let stream = crate::signalk::service::normalise_url(&url);
        if !stream.is_empty() {
            log::info!("signalk: reconnecting to {stream}");
            self.signalk
                .get_or_insert_with(crate::signalk::SignalKService::new)
                .connect(stream);
            self.views.instruments.active = true;
        }
    }

    pub fn chart_up(&self) -> crate::render::ui::ChartUp {
        self.views.display.chart_up
    }
}

/// What a screen is looking at.
#[derive(Debug, Clone, Copy)]
pub struct Eye {
    pub centre: crate::geo::LatLon,
    pub area: crate::nav::grib::GeoBox,
}

impl Default for Eye {
    fn default() -> Self {
        let centre = crate::geo::LatLon::new(0.0, 0.0);
        Self { centre, area: crate::nav::grib::GeoBox::around(&[centre], 0.5) }
    }
}

/// A set of charts on its way from the folder to the screen.
pub struct OpenedCharts {
    pub catalog: Arc<ChartCatalog>,
    pub keys: Arc<KeyStore>,
    pub decryptor: CachedDecryptor,
    /// Of the charts themselves, without the world's basemap.
    pub extent: crate::tiles::TileBounds,
    /// The same charts read again: the view stays where it is.
    pub keep_view: bool,
}

impl Drop for Core {
    fn drop(&mut self) {
        // A better route nobody answered is not one of the crew's own.
        self.drop_reroute();
        // The logbook's last minutes.
        self.logbook.flush();
    }
}
