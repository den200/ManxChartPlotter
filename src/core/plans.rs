//! Passages planned and held against the weather, and the forecasts
//! fetched for the chart and the weather sheet.

use std::sync::Arc;

use super::Core;

/// What a route network job (Signal K resources) reports back.
pub(crate) enum RouteNetEvent {
    Status(String),
    Fetched(Vec<(crate::nav::Route, Vec<crate::nav::model::Waypoint>)>),
    /// A weather-routing job finished.
    /// One plan for each departure tried, and the one to show.
    WxPlanned { plans: Vec<ReadyPlan>, show: usize },
    /// A followed route was held against the newest forecast.
    Replanned {
        followed: uuid::Uuid,
        answer: Result<crate::nav::wxroute::Replanned, String>,
    },
    WxFailed(String),
    /// Sent before either of those: there is a way under a cable of unknown
    /// height, which the skipper may ask to see.
    CableWay(crate::render::ui::CableWayOffer),
    WxProgress(String),
    /// An ORC certificate search finished.
    OrcResults(Vec<crate::nav::orc::OrcHit>),
    OrcFailed(String),
    /// One more chart's names, or the last of them. `of` tells whose
    /// reading it is: the flag that stops it.
    PlacesRead {
        places: Vec<crate::nav::places::Place>,
        progress: Option<(usize, usize)>,
        of: Arc<std::sync::atomic::AtomicBool>,
    },
    PlacesFailed {
        why: String,
        /// The reading it ended.
        of: Arc<std::sync::atomic::AtomicBool>,
    },
    OrcProgress(String),
    /// A wind field for the overlay arrived.
    WindLoaded(Box<crate::nav::grib::GribForecast>),
    WindFailed(String),
    WindProgress(String),
    /// A surface-current field for the overlay arrived.
    CurrentLoaded(Box<crate::nav::currents::CurrentForecast>),
    CurrentFailed(String),
    /// The point forecast behind the weather sheet arrived.
    PointLoaded(u64, Box<crate::nav::pointfx::PointForecast>),
    PointFailed(u64, String),
    /// A worker thread has ended, however it ended. Sent by a drop guard, so
    /// it arrives even if the worker panicked — which is what keeps a busy
    /// flag from sticking on for the rest of the session.
    JobDone,
}

const LOOKING: &str = "Looking for a better way from here…";
const CANCELLED: &str = "cancelled";

/// A finished plan, not yet in the store.
pub(crate) struct ReadyPlan {
    view: crate::render::ui::DepartureView,
    route: Option<(crate::nav::Route, Vec<crate::nav::model::Waypoint>)>,
    headline: String,
    warnings: Vec<String>,
    about: String,
}

fn day_and_hour(ms: i64) -> String {
    let t = chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default();
    t.with_timezone(&chrono::Local).format("%a %H:%M").to_string()
}

/// With its day: it stands there tomorrow too.
fn wind_of(run: Option<chrono::DateTime<chrono::Utc>>) -> String {
    run.map(|r| format!("Wind of {}", day_and_hour(r.timestamp_millis()))).unwrap_or_default()
}

pub(crate) fn local_hour(t: chrono::DateTime<chrono::Utc>) -> String {
    let (t, now) = (t.with_timezone(&chrono::Local), chrono::Local::now());
    t.format(if t.date_naive() == now.date_naive() { "%H:%M" } else { "%a %H:%M" }).to_string()
}

/// The departures as the card shows them, and which to show first: the
/// earliest that can be sailed.
///
/// `now`: the first of them is to leave at once, not at an hour the crew chose.
pub(crate) fn ready_plans(
    departures: Vec<crate::nav::wxroute::Departure>,
    assumed: Option<String>,
    now: bool,
) -> (Vec<ReadyPlan>, usize) {
    use crate::render::ui::{duration_text, DepartureView};
    let best = crate::nav::wxroute::best_to_leave(&departures);
    let show = departures.iter().position(|d| d.plan.is_ok()).unwrap_or(0);
    let refused = departures.first().and_then(|d| {
        let when = if now { "NOW".to_string() } else { local_hour(d.at) };
        d.plan.as_ref().err().map(|why| format!("NOT {when}: {why}"))
    });
    let plans = departures
        .into_iter()
        .enumerate()
        .map(|(i, d)| {
            let at_once = now && i == 0;
            let when = if at_once { "Now".to_string() } else { local_hour(d.at) };
            let leave = (!at_once).then_some(d.at);
            let (wind, engine) = d.wind_and_engine();
            let mut p = match d.plan {
                Ok(p) => p,
                Err(why) => {
                    let view = DepartureView { label: format!("{when}: no"), hint: why, possible: false, best: false };
                    return ReadyPlan { view, route: None, headline: String::new(), warnings: Vec::new(), about: String::new() };
                }
            };
            p.warnings.splice(0..0, assumed.clone());
            if let (Some(refused), true) = (&refused, i == show) {
                p.warnings.insert(0, refused.clone());
            }
            gravest_first(&mut p.warnings);
            if leave.is_some() {
                p.route.name = format!("{} (leave {})", p.route.name, d.at.with_timezone(&chrono::Local).format("%a %H:%M"));
            }
            let under_way = duration_text((p.arrival - d.at).num_minutes());
            let motor = if engine >= 0.1 { format!(", {engine:.1} h under engine") } else { String::new() };
            ReadyPlan {
                view: DepartureView {
                    label: format!("{when}: {under_way}"),
                    hint: format!("Arrive {}, wind up to {wind:.0} kn{motor}", local_hour(p.arrival)),
                    possible: true,
                    best: best == Some(i),
                },
                headline: format!(
                    "{}Arrive {} · {under_way}",
                    leave.map(|t| format!("Leave {} · ", local_hour(t))).unwrap_or_default(),
                    local_hour(p.arrival)
                ),
                about: about(&p.route, p.agreement.as_deref()),
                warnings: p.warnings,
                route: Some((p.route, p.waypoints)),
            }
        })
        .collect();
    (plans, show)
}

/// The warnings in capitals before the rest, each as a sentence.
fn gravest_first(warnings: &mut [String]) {
    warnings.sort_by_key(|w| !crate::render::ui::is_grave(w));
    for w in warnings {
        let mut c = w.chars();
        *w = c.next().map_or(String::new(), |first| first.to_uppercase().chain(c).collect());
    }
}

fn about(route: &crate::nav::Route, agreement: Option<&str>) -> String {
    let nm: f64 = route.legs.iter().map(|l| l.distance_nm).sum();
    let agreement = agreement.map(|a| format!(" · {a}")).unwrap_or_default();
    format!("{nm:.1} NM, {} waypoints{agreement}", route.waypoints.len())
}

/// What a sailing plan needs of the settings.
pub(crate) struct WxSettings {
    hours: u32,
    polar_path: String,
    use_waves: bool,
    use_currents: bool,
    config: crate::nav::RoutingConfig,
}

/// The polar to plan with, and what to call it.
pub(crate) fn read_polar(path: &str) -> Result<(String, String), String> {
    let path = path.trim();
    if path.is_empty() {
        return Ok((crate::nav::wxroute::DEFAULT_POLAR.to_string(), "built-in cruiser".to_string()));
    }
    // A polar saved before the rename may have moved with Manx's folder.
    std::fs::read_to_string(crate::paths::moved(std::path::Path::new(path)))
        .map(|t| (t, path.to_string()))
        .map_err(|e| format!("polar unreadable: {e}"))
}

pub(crate) fn forecast_cache() -> std::path::PathBuf {
    crate::paths::config_dir().map(|d| d.join("grib")).unwrap_or_else(|| "grib-cache".into())
}

impl RouteNetEvent {
    pub(crate) fn cable_way(
        way: &crate::nav::autoroute::CableWay,
        from: crate::geo::LatLon,
        to: crate::geo::LatLon,
        name: &str,
        sail: bool,
    ) -> Self {
        Self::CableWay(crate::render::ui::CableWayOffer {
            text: crate::nav::wxroute::cable_way_text(way),
            from,
            to,
            name: name.to_string(),
            sail,
        })
    }
}

/// Sends [`RouteNetEvent::JobDone`] when a worker thread ends, on every path
/// including a panic unwind.
pub(crate) struct JobGuard(pub(crate) std::sync::mpsc::Sender<RouteNetEvent>);

impl Drop for JobGuard {
    fn drop(&mut self) {
        let _ = self.0.send(RouteNetEvent::JobDone);
    }
}

impl Core {
    /// A sender for a worker about to be spawned. Taking one counts a job:
    /// its [`JobGuard`] reports the end, whatever the ending.
    pub(crate) fn route_net_sender(&mut self) -> std::sync::mpsc::Sender<RouteNetEvent> {
        self.route_net_jobs += 1;
        if self.route_net_tx.is_none() {
            let (tx, rx) = std::sync::mpsc::channel();
            self.route_net_tx = Some(tx);
            self.route_net_rx = Some(rx);
        }
        self.route_net_tx.as_ref().unwrap().clone()
    }

    /// Fetch the wind for the visible area on a worker thread.
    pub(crate) fn spawn_wind_fetch(&mut self) {
        let area = self.eye.area;
        let hours = self.views.weather.hours.min(48);
        self.views.wind.busy = true;
        self.views.wind.failed = false;
        self.views.wind.status = "Getting the wind forecast…".into();
        self.views.wind.source = crate::nav::grib::GribSource::NoaaGfs025.label().into();
        let tx = self.route_net_sender();
        std::thread::spawn(move || {
            let _done = JobGuard(tx.clone());
            let cache = crate::paths::config_dir()
                .map(|d| d.join("grib"))
                .unwrap_or_else(|| "grib-cache".into());
            let progress_tx = tx.clone();
            let result = crate::nav::grib::GribForecast::fetch(
                crate::nav::grib::GribSource::NoaaGfs025,
                area,
                hours,
                &cache,
                move |m| {
                    let _ = progress_tx.send(RouteNetEvent::WindProgress(m));
                },
            );
            let _ = tx.send(match result {
                Ok(f) => RouteNetEvent::WindLoaded(Box::new(f)),
                Err(e) => RouteNetEvent::WindFailed(e.to_string()),
            });
        });
    }

    /// The instant every weather display on screen is showing.
    ///
    /// One reading of one cursor, used by the barbs, the current arrows and
    /// the sheet alike. Before there was a sheet each display carried its own
    /// step index, and it was possible — easy, in fact — to have the barbs on
    /// one hour and the numbers on another.
    pub(crate) fn weather_cursor_ms(&self) -> i64 {
        let now = chrono::Utc::now().timestamp_millis();
        // A closed sheet has no visible cursor, so nothing on screen says
        // which hour the overlays show — they must then show the present,
        // not the +30 h someone scrubbed to before closing it.
        if self.views.sheet.show {
            self.views.sheet.cursor(now)
        } else {
            now
        }
    }

    /// The cursor, held inside a field's own span — or `None` when it lies
    /// well outside it. Clamping a little is honest (the steps are hours
    /// apart); clamping +72 h to a field that ends at +48 h would draw
    /// Tuesday's wind labelled as Thursday's.
    pub(crate) fn field_time_ms(&self, first: i64, last: i64) -> Option<i64> {
        const SLACK_MS: i64 = 3 * 3_600_000;
        let t = self.weather_cursor_ms();
        (t >= first - SLACK_MS && t <= last + SLACK_MS).then(|| t.clamp(first, last))
    }

    /// Say so when the loaded field has nothing to show here, rather than
    /// drawing an empty sea and letting it read as calm.
    pub(crate) fn refresh_wind_coverage(&mut self, drawn: usize) {
        let loaded = self.wind_forecast.is_some();
        // Past the field's last step the overlay draws nothing on purpose;
        // say when it ends rather than blame the view.
        let ends = self
            .wind_forecast
            .as_ref()
            .and_then(|f| f.valid_span())
            .filter(|&(first, last)| self.field_time_ms(first, last).is_none())
            .map(|(_, last)| last);
        let ui = &mut self.views;
        if !(ui.wind.show || ui.wind.fill) || ui.wind.busy || ui.wind.failed || !loaded {
            return;
        }
        ui.wind.status = if let Some(last) = ends {
            format!("The wind forecast ends {}", day_and_hour(last))
        } else if drawn == 0 && !ui.wind.steps.is_empty() {
            "No wind forecast for this part of the chart yet. Press \"Update here\"".into()
        } else {
            wind_of(self.wind_forecast.as_ref().and_then(|f| f.run))
        };
    }

    /// The same for the current: no arrows is not no stream.
    pub(crate) fn refresh_current_coverage(&mut self, drawn: usize) {
        let Some(field) = self.current_forecast.as_ref().filter(|_| self.views.sheet.current_field) else { return };
        let (Some(&first), Some(&last)) = (field.steps().first(), field.steps().last()) else { return };
        let ends = self.field_time_ms(first, last).is_none();
        if self.current_busy {
            return;
        }
        self.views.sheet.current_status = if ends {
            format!("The current forecast ends {}", day_and_hour(last))
        } else if drawn == 0 {
            "No current forecast for this part of the chart. Press \"Update here\"".into()
        } else {
            String::new()
        };
    }

    /// Fetch the point forecast behind the sheet on a worker thread.
    pub(crate) fn spawn_point_fetch(&mut self) {
        let at = self.weather_at.take().unwrap_or(self.eye.centre);
        // Only the last one asked for is waited for.
        self.point_asked += 1;
        let asked = self.point_asked;
        // At least the sheet's widest span (3 days), or a third of it would be
        // blank. Its days are counted from midnight, so today is one more.
        let days = (self.views.weather.hours.div_ceil(24) + 1).clamp(4, 8);
        self.views.sheet.busy = true;
        self.views.sheet.status = "Getting the forecast…".into();
        // The place moves only when its forecast arrives: moved now, a
        // failed fetch would leave the old lanes under the new name.
        if self.views.sheet.data.is_none() {
            self.views.sheet.anchor = Some([at.lat, at.lon]);
            self.views.sheet.place = crate::nav::pointfx::place_label(at.lat, at.lon);
            self.views.sheet.source = crate::nav::pointfx::POINT_SOURCE_PENDING.into();
        }
        self.views.sheet.show = true;
        let tx = self.route_net_sender();
        std::thread::spawn(move || {
            let _done = JobGuard(tx.clone());
            let _ = tx.send(
                match crate::nav::pointfx::PointForecast::fetch(at.lat, at.lon, days) {
                    Ok(f) => RouteNetEvent::PointLoaded(asked, Box::new(f)),
                    Err(e) => RouteNetEvent::PointFailed(asked, e),
                },
            );
        });
    }

    /// Fetch the surface current for the visible area on a worker thread.
    pub(crate) fn spawn_current_fetch(&mut self) {
        let area = self.eye.area;
        let hours = self.views.weather.hours.min(72);
        self.current_busy = true;
        self.views.sheet.current_status = "Getting the current forecast…".into();
        let tx = self.route_net_sender();
        std::thread::spawn(move || {
            let _done = JobGuard(tx.clone());
            let _ = tx.send(
                match crate::nav::currents::CurrentForecast::fetch(area, hours) {
                    Ok(f) => RouteNetEvent::CurrentLoaded(Box::new(f)),
                    Err(e) => RouteNetEvent::CurrentFailed(e),
                },
            );
        });
    }

    /// Search ORC certificates on a worker thread; results drain back into
    /// the boat window.
    pub(crate) fn spawn_orc_search(&mut self, query: String, country: String) {
        self.views.boat.busy = true;
        self.views.boat.status = "Searching…".into();
        let tx = self.route_net_sender();
        std::thread::spawn(move || {
            let _done = JobGuard(tx.clone());
            let cache = crate::paths::config_dir()
                .map(|d| d.join("orc"))
                .unwrap_or_else(|| "orc-cache".into());
            let progress_tx = tx.clone();
            let result = crate::nav::orc::search(&country, &query, &cache, move |m| {
                let _ = progress_tx.send(RouteNetEvent::OrcProgress(m));
            });
            let _ = tx.send(match result {
                Ok(hits) => RouteNetEvent::OrcResults(hits),
                Err(e) => RouteNetEvent::OrcFailed(e),
            });
        });
    }

    /// Install a search hit: write its polar next to the settings, point
    /// the weather router at it, and let the certificate fill in whichever
    /// specs the user has not typed — the certificate knows the class, the
    /// user knows their boat, and a typed number always wins.
    pub(crate) fn adopt_orc_polar(&mut self, index: usize) {
        let ui = &mut self.views;
        let Some(hit) = ui.boat.results.get(index).cloned() else { return };
        let dir = crate::paths::config_dir()
            .map(|d| d.join("polars"))
            .unwrap_or_else(|| "polars".into());
        if let Err(e) = std::fs::create_dir_all(&dir) {
            ui.boat.status = format!("could not create {}: {e}", dir.display());
            return;
        }
        let slug = crate::nav::orc::slug(&hit.class);
        let path = dir.join(format!("{slug}.pol"));
        if let Err(e) = crate::paths::write_whole(&path, hit.pol.as_bytes()) {
            ui.boat.status = format!("could not write the polar: {e}");
            return;
        }
        ui.weather.polar_path = path.display().to_string();
        ui.boat.fill_from_certificate(&hit.class, hit.loa_m, hit.beam_m, hit.draft_m);
        ui.boat.status = format!("polar installed: {} ({})", hit.class, path.display());
        log::info!("orc: installed polar for {} at {}", hit.class, path.display());
    }

    /// The routers' safety envelope, from the boat's own numbers where the
    /// user has entered them, and a note naming those assumed.
    pub(crate) fn safety_from_boat(&self) -> (crate::nav::autoroute::SafetyConfig, Option<String>) {
        let boat = &self.views.boat;
        let (mut safety, assumed) = crate::nav::autoroute::SafetyConfig::for_boat(boat.loa_m, boat.draft_m, boat.air_draft_m);
        safety.use_canals = self.views.weather.use_canals;
        (safety, assumed)
    }

    /// Plan between two written positions: an empty start means the boat,
    /// and `sail` picks the engine. Every refusal lands on the card under
    /// the chart.
    pub(crate) fn plan_passage(&mut self, from: &str, to: &str, sail: bool) {
        // "From the boat" means from where she is now: a position last
        // heard some time ago would plan a passage from somewhere else.
        let start = if from.trim().is_empty() {
            crate::nav::alarms::live(self.own_fix())
        } else {
            crate::geo::parse_latlon(from)
        };
        let finish = crate::geo::parse_latlon(to);
        let status = |s: &mut Self, msg: &str| {
            s.views.weather.status = msg.into();
        };
        match (start, finish) {
            (Some(a), Some(b)) => {
                let verb = if sail { "Sail" } else { "Motor" };
                let start = crate::nav::pointfx::place_label(a.lat, a.lon);
                let name = match self.named_place.as_ref().filter(|(at, _)| at == to) {
                    Some((_, place)) if from.trim().is_empty() => format!("{verb} to {place}"),
                    Some((_, place)) => format!("{verb} {start} to {place}"),
                    None => format!("{verb} {start} to {}", crate::nav::pointfx::place_label(b.lat, b.lon)),
                };
                if sail {
                    self.spawn_wx_plan(a, b, name, false);
                } else {
                    self.spawn_motor_plan(a, b, name, false);
                }
                // The window has done its job, and it sits where the route
                // is about to be drawn: the card under the chart takes over.
                self.views.search.open = false;
            }
            (None, _) if from.trim().is_empty() => {
                status(self, "Manx does not know where the boat is. Connect to her under More, \
                              or set a start under Where to?");
            }
            (None, _) => status(self, "The start is not a position. Write it as 56°24.6'N 10°58.8'E or 56.41, 10.98"),
            (_, None) => status(self, "The destination is not a position. Write it as 56°24.6'N 10°58.8'E or 56.41, 10.98"),
        }
    }

    pub(crate) fn wx_settings(&self) -> WxSettings {
        let (weather, boat) =
            (self.views.weather.clone(), self.views.boat.clone());
        let limits = boat.comfort.limits(boat.loa_m);
        WxSettings {
            hours: weather.hours,
            polar_path: weather.polar_path,
            use_waves: weather.use_waves,
            use_currents: weather.use_currents,
            // The engine joins the plan where sailing crawls — only if the
            // boat has one worth using.
            config: crate::nav::RoutingConfig {
                motor_speed_kt: (boat.motor_kt > 0.0).then_some(boat.motor_kt),
                max_tws_kt: limits.wind_kt,
                max_gust_kt: limits.gust_kt,
                max_wave_m: limits.wave_m,
                max_opposed: limits.opposed,
                polar_day: boat.polar_day_pct / 100.0,
                polar_night: boat.polar_night_pct / 100.0,
                ..Default::default()
            },
        }
    }

    /// This route is the crew's now, or gone: no card has it to throw away
    /// or to offer. What a card says of the weather stands.
    pub(crate) fn off_the_cards(&mut self, route_id: uuid::Uuid) {
        let weather = &mut self.views.weather;
        if weather.planned.as_ref().is_some_and(|p| p.route_id == route_id) {
            weather.planned = None;
        }
        if let Some(offer) = weather.reroute.as_mut().filter(|o| o.route_id == Some(route_id)) {
            offer.route_id = None;
        }
    }

    /// Another plan is asked for while the card still asks whether to save
    /// this one: the answer was no.
    pub(crate) fn drop_unsaved_plan(&mut self) {
        let Some(plan) = self.views.weather.planned.take() else { return };
        if self.route_follow.as_ref().map(|f| f.route_id) == Some(plan.route_id) {
            return;
        }
        if let Some(store) = self.route_store.as_mut() {
            let _ = store.delete_route(plan.route_id);
        }
        self.views.routes.visible.remove(&plan.route_id);
        self.refresh_route_rows();
    }

    /// Put one of the plans the card offers in the store and on the chart,
    /// in place of the one there.
    pub(crate) fn show_plan(&mut self, index: usize) {
        let Some(plan) = self.ready_plans.get(index) else { return };
        let Some((route, waypoints)) = plan.route.clone() else { return };
        let (headline, mut warnings, about) = (plan.headline.clone(), plan.warnings.clone(), plan.about.clone());
        self.ensure_route_store();
        let planned_id = route.id;
        let suggested = route.name.clone();
        let asked = self.views.weather.planned.as_ref();
        let before = asked.map(|p| p.route_id);
        // A name typed for one departure holds for the next one looked at.
        let name = asked.and_then(|p| p.given_name()).unwrap_or_else(|| suggested.clone());
        let followed = self.route_follow.as_ref().map(|f| f.route_id);
        let details = asked.is_some_and(|p| p.details);
        if let Some(store) = self.route_store.as_mut() {
            if let Some(old) = before.filter(|id| *id != planned_id && Some(*id) != followed) {
                let _ = store.delete_route(old);
            }
            for wp in waypoints {
                store.waypoints.insert(wp);
            }
            if let Err(e) = store.upsert_route(route) {
                log::warn!("wx: could not save: {e}");
                warnings.insert(0, format!("THIS ROUTE COULD NOT BE SAVED and is lost when Manx closes: {e}"));
            }
        }
        self.views.weather.busy = false;
        self.views.weather.status.clear();
        self.views.weather.departure = index;
        self.views.weather.planned =
            Some(crate::render::ui::PlannedView { route_id: planned_id, headline, warnings, about, details, name, suggested });
        if let Some(old) = before {
            self.views.routes.visible.remove(&old);
        }
        // The plan someone just waited for belongs on the chart, not
        // behind a checkbox.
        self.views.routes.visible.insert(planned_id);
        self.refresh_route_rows();
        self.needs_redraw = true;
    }

    /// Hold the route being followed against the newest forecast, from where
    /// the boat is now. `asked`: by the crew, who then get an answer either
    /// way; by itself it speaks up only when there is something to say.
    pub(crate) fn spawn_replan(&mut self, asked: bool) {
        if self.replanning {
            // The answer on its way is the one asked for.
            if asked {
                self.replan_asked = true;
                self.views.weather.busy = true;
                self.views.weather.status = LOOKING.into();
            }
            return;
        }
        let at = crate::nav::alarms::live(self.own_fix());
        let route = self.route_follow.as_ref().and_then(|f| {
            let store = self.route_store.as_ref()?;
            let route = store.route(f.route_id)?;
            let rest = crate::nav::wxroute::remaining(route, &store.waypoints, f.leg());
            Some((route.id, route.name.clone(), rest))
        });
        let (Some(at), Some((followed, name, rest)), Some(dir)) = (at, route, self.chart_root.clone()) else {
            if asked {
                self.views.weather.status = "Needs a position fix, a route to follow and charts".into();
            }
            return;
        };
        let Some(finish) = rest.last().map(|r| r.0) else { return };
        let set = self.wx_settings();
        let (safety, assumed) = self.safety_from_boat();
        self.replanning = true;
        self.replan_outdated = false;
        self.replan_asked = asked;
        self.replanned_at = Some(chrono::Utc::now());
        if asked {
            self.drop_unsaved_plan();
        }
        if asked {
            let ui = &mut self.views;
            ui.weather.busy = true;
            ui.weather.departures.clear();
            ui.weather.status = LOOKING.into();
        }
        // "… (replanned 14:20)", however often it is done.
        let name = format!(
            "{} (replanned {})",
            name.split(" (replanned").next().unwrap_or_default(),
            chrono::Local::now().format("%H:%M")
        );
        let tx = self.route_net_sender();
        std::thread::spawn(move || {
            let _done = JobGuard(tx.clone());
            let generation = crate::nav::isochrone::begin_cancellable();
            let answer = read_polar(&set.polar_path).and_then(|(polar_text, polar_name)| {
                crate::nav::wxroute::replan(
                    &crate::nav::wxroute::PlanRequest {
                        chart_dir: &dir,
                        start: at,
                        finish,
                        leave: None,
                        hours: set.hours,
                        cache_dir: &forecast_cache(),
                        polar_text: &polar_text,
                        polar_name: &polar_name,
                        config: &set.config,
                        safety: &safety,
                        use_waves: set.use_waves,
                        use_currents: set.use_currents,
                        name: &name,
                    },
                    &rest,
                    |_| {},
                )
            });
            let answer = answer.map(|mut a| {
                if let crate::nav::wxroute::Replanned::Better(p, _) = &mut a {
                    p.warnings.extend(assumed);
                }
                a
            });
            let cancelled = crate::nav::isochrone::plan_cancelled(generation);
            let answer = if cancelled { Err(CANCELLED.into()) } else { answer };
            let _ = tx.send(RouteNetEvent::Replanned { followed, answer });
        });
    }

    /// Put away what the newest forecast had to say, and the route with it.
    pub(crate) fn drop_reroute(&mut self) {
        let Some(offer) = self.views.weather.reroute.take() else { return };
        if let Some(id) = offer.route_id {
            if let Some(store) = self.route_store.as_mut() {
                let _ = store.delete_route(id);
            }
            self.views.routes.visible.remove(&id);
            self.refresh_route_rows();
        }
        self.needs_redraw = true;
    }

    /// In ten minutes, not in three hours.
    pub(crate) fn look_again_soon(&mut self) {
        self.replanned_at = Some(chrono::Utc::now() - chrono::Duration::minutes(170));
    }

    pub(crate) fn take_replanned(&mut self, followed: uuid::Uuid, answer: Result<crate::nav::wxroute::Replanned, String>) {
        use crate::nav::wxroute::Replanned;
        use crate::render::ui::RerouteView;
        self.replanning = false;
        if std::mem::take(&mut self.replan_outdated) && self.route_follow.as_ref().map(|f| f.route_id) == Some(followed) {
            // Looked for from the route as it was: once more, for the crew
            // if they asked.
            let asked = std::mem::take(&mut self.replan_asked);
            self.look_again_soon();
            if asked {
                self.views.weather.busy = false;
                self.views.weather.status.clear();
                self.spawn_replan(true);
            }
            return;
        }
        if matches!(&answer, Err(e) if e == CANCELLED) {
            // Another plan was asked for, or none: look again before long.
            self.look_again_soon();
            self.replan_asked = false;
            return;
        }
        let asked = std::mem::take(&mut self.replan_asked);
        if asked {
            let ui = &mut self.views;
            ui.weather.busy = false;
            ui.weather.status.clear();
        }
        // The crew has gone over to something else meanwhile.
        if self.route_follow.as_ref().map(|f| f.route_id) != Some(followed) {
            return;
        }
        // A new answer takes the place of the last. No answer does not: a
        // warning stands until something better is known.
        if answer.is_ok() {
            self.drop_reroute();
        }
        let say = |s: &mut Self, text: String| {
            if asked {
                s.views.weather.status = text;
            }
        };
        match answer {
            Ok(Replanned::Keep(arrival, mut warnings)) => {
                gravest_first(&mut warnings);
                let mut text = format!("No better way in the newest forecast. This route arrives {}", local_hour(arrival));
                // What is grave is said whether it was asked or not.
                let grave = warnings.iter().any(|w| crate::render::ui::is_grave(w));
                for w in warnings.iter().filter(|w| asked || crate::render::ui::is_grave(w)) {
                    text += &format!(". {w}");
                }
                if asked {
                    say(self, text);
                } else if grave {
                    self.views.weather.reroute = Some(RerouteView { text, route_id: None });
                }
            }
            Ok(Replanned::NoWay(text)) => {
                self.views.weather.reroute = Some(RerouteView { text, route_id: None });
            }
            Ok(Replanned::Better(mut p, why)) => {
                let id = p.route.id;
                gravest_first(&mut p.warnings);
                let mut text = format!("{why}. Arrive {}", local_hour(p.arrival));
                for w in &p.warnings {
                    text += &format!(". {w}");
                }
                if let Some(store) = self.route_store.as_mut() {
                    for wp in p.waypoints {
                        store.waypoints.insert(wp);
                    }
                    if let Err(e) = store.upsert_route(p.route) {
                        log::warn!("replan: could not save: {e}");
                        text += &format!(". The new route could not be saved and is lost when Manx closes: {e}");
                    }
                }
                self.views.routes.visible.insert(id);
                self.views.weather.reroute = Some(RerouteView { text, route_id: Some(id) });
            }
            Err(e) => {
                log::info!("replan: {e}");
                say(self, format!("Could not replan: {e}"));
                // Out of reach of a network, most likely: again in half an
                // hour, not in three.
                self.replanned_at = Some(chrono::Utc::now() - chrono::Duration::minutes(150));
            }
        }
    }

    /// Weather-route between two positions on a worker thread, with the
    /// forecast, polar and sea-state settings the Routes window holds.
    pub(crate) fn spawn_wx_plan(
        &mut self,
        a: crate::geo::LatLon,
        b: crate::geo::LatLon,
        name: String,
        under_cables: bool,
    ) {
        self.ensure_route_store();
        self.save_settings();
        let Some(dir) = self.chart_root.clone() else {
            self.views.weather.status = "There are no charts to plan on. Get some under More, Charts".into();
            return;
        };
        let set = self.wx_settings();
        self.drop_unsaved_plan();
        self.views.weather.busy = true;
        self.views.weather.cable_way = None;
        self.views.weather.departures.clear();
        self.views.weather.status = "Reading the charts…".into();
        let (mut safety, assumed) = self.safety_from_boat();
        safety.allow_unknown_overhead = under_cables;
        let leave = self.views.plan.leaving(chrono::Utc::now());
        let tx = self.route_net_sender();
        std::thread::spawn(move || {
            let _done = JobGuard(tx.clone());
            let generation = crate::nav::isochrone::begin_cancellable();
            let (polar_text, polar_name) = match read_polar(&set.polar_path) {
                Ok(p) => p,
                Err(e) => {
                    let _ = tx.send(RouteNetEvent::WxFailed(e));
                    return;
                }
            };
            let progress_tx = tx.clone();
            let mut cable_way = None;
            let result = crate::nav::wxroute::plan_from_chart_dir(
                &crate::nav::wxroute::PlanRequest {
                    chart_dir: &dir,
                    start: a,
                    finish: b,
                    leave,
                    hours: set.hours,
                    cache_dir: &forecast_cache(),
                    polar_text: &polar_text,
                    polar_name: &polar_name,
                    config: &set.config,
                    safety: &safety,
                    use_waves: set.use_waves,
                    use_currents: set.use_currents,
                    name: &name,
                },
                move |msg| {
                    if !crate::nav::isochrone::plan_cancelled(generation) {
                        let _ = progress_tx.send(RouteNetEvent::WxProgress(msg));
                    }
                },
                &mut cable_way,
            );
            // A cancelled plan says nothing more: the UI has moved on, and
            // may already be waiting on the next one.
            if crate::nav::isochrone::plan_cancelled(generation) {
                return;
            }
            if let Some(way) = &cable_way {
                let _ = tx.send(RouteNetEvent::cable_way(way, a, b, &name, true));
            }
            let _ = tx.send(match result {
                Ok(departures) => {
                    let (plans, show) = ready_plans(departures, assumed, leave.is_none());
                    RouteNetEvent::WxPlanned { plans, show }
                }
                Err(e) => RouteNetEvent::WxFailed(e),
            });
        });
    }

    /// The shortest safe route between two positions — the M3 grid router on
    /// a worker thread, same charts, no weather. What you steer under engine.
    pub(crate) fn spawn_motor_plan(
        &mut self,
        a: crate::geo::LatLon,
        b: crate::geo::LatLon,
        name: String,
        under_cables: bool,
    ) {
        self.ensure_route_store();
        let Some(dir) = self.chart_root.clone() else {
            self.views.weather.status = "There are no charts to plan on. Get some under More, Charts".into();
            return;
        };
        self.drop_unsaved_plan();
        self.views.weather.busy = true;
        self.views.weather.cable_way = None;
        self.views.weather.departures.clear();
        self.views.weather.status = "Planning…".into();
        let (mut safety, assumed) = self.safety_from_boat();
        safety.allow_unknown_overhead = under_cables;
        let leave = self.views.plan.leaving(chrono::Utc::now());
        let motor_kt = self.views.boat.motor_kt;
        let tx = self.route_net_sender();
        std::thread::spawn(move || {
            let _done = JobGuard(tx.clone());
            let generation = crate::nav::isochrone::begin_cancellable();
            let progress_tx = tx.clone();
            let mut cable_way = None;
            let result = crate::nav::wxroute::motor_plan_from_chart_dir(&dir, a, b, leave, &forecast_cache(), &safety, |msg| {
                if !crate::nav::isochrone::plan_cancelled(generation) {
                    let _ = progress_tx.send(RouteNetEvent::WxProgress(msg));
                }
            }, &mut cable_way);
            if crate::nav::isochrone::plan_cancelled(generation) {
                return;
            }
            if let Some(way) = &cable_way {
                let _ = tx.send(RouteNetEvent::cable_way(way, a, b, &name, false));
            }
            let _ = tx.send(match result {
                Ok(mut p) => {
                    p.warnings.splice(0..0, assumed);
                    gravest_first(&mut p.warnings);
                    p.route.name = name;
                    let nm: f64 = p.route.legs.iter().map(|l| l.distance_nm).sum();
                    let time = (motor_kt > 0.0)
                        .then(|| crate::render::ui::duration_text((nm / motor_kt * 60.0).round() as i64))
                        .map(|t| format!(" · about {t} at {motor_kt:.1} kn"));
                    let plan = ReadyPlan {
                        view: crate::render::ui::DepartureView {
                            label: "Now".into(),
                            hint: String::new(),
                            possible: true,
                            best: false,
                        },
                        headline: format!("{nm:.1} NM{}", time.unwrap_or_default()),
                        about: about(&p.route, None),
                        warnings: p.warnings,
                        route: Some((p.route, p.waypoints)),
                    };
                    RouteNetEvent::WxPlanned { plans: vec![plan], show: 0 }
                }
                Err(e) => RouteNetEvent::WxFailed(e),
            });
        });
    }

    /// Fold in results from route network jobs.
    pub(crate) fn drain_route_net(&mut self) {
        let Some(rx) = self.route_net_rx.as_ref() else { return };
        let mut events = Vec::new();
        while let Ok(e) = rx.try_recv() {
            events.push(e);
        }
        if events.is_empty() {
            return;
        }
        for event in events {
            match event {
                RouteNetEvent::Status(msg) => {
                    self.views.routes.status = msg;
                    self.views.routes.net_busy = false;
                }
                RouteNetEvent::WxProgress(msg) => {
                    self.views.weather.status = msg;
                }
                RouteNetEvent::WindProgress(msg) => {
                    self.views.wind.status = msg;
                }
                RouteNetEvent::WindFailed(msg) => {
                    self.views.wind.busy = false;
                    self.views.wind.failed = true;
                    self.views.wind.status = msg;
                }
                RouteNetEvent::WindLoaded(forecast) => {
                    let steps = forecast.steps().to_vec();
                    let run = forecast.run;
                    let source = forecast.label.clone();
                    self.wind_forecast = Some(*forecast);
                    self.views.wind.busy = false;
                    self.views.wind.source = source;
                    self.views.wind.steps = steps;
                    self.views.wind.status = wind_of(run);
                    self.needs_redraw = true;
                }
                RouteNetEvent::CurrentFailed(msg) => {
                    // Over an older field it stays until the next is asked for.
                    self.current_forecast = None;
                    self.current_busy = false;
                    self.views.sheet.current_status = msg;
                }
                RouteNetEvent::CurrentLoaded(field) => {
                    self.current_forecast = Some(*field);
                    self.current_busy = false;
                    // The switch is the skipper's, and may have been
                    // turned off while this was on its way.
                    self.views.sheet.current_status.clear();
                    self.needs_redraw = true;
                }
                RouteNetEvent::PointFailed(n, _) | RouteNetEvent::PointLoaded(n, _) if n != self.point_asked => {}
                RouteNetEvent::PointFailed(_, msg) => {
                    self.views.sheet.busy = false;
                    self.views.sheet.status = msg;
                }
                RouteNetEvent::PointLoaded(_, point) => {
                    self.views.sheet.busy = false;
                    self.views.sheet.anchor = Some([point.lat, point.lon]);
                    self.views.sheet.place =
                        crate::nav::pointfx::place_label(point.lat, point.lon);
                    self.views.sheet.source = point.source_label();
                    self.views.sheet.status = match &point.sea_failed {
                        Some(why) => format!("No waves, current or tide: {why}"),
                        None if point.has_sea => String::new(),
                        None => "No waves, current or tide here: this is not at sea".into(),
                    };
                    // A new place is a new picture: hand the cursor back
                    // to the present rather than leaving it parked on an
                    // hour the reader chose for somewhere else.
                    self.views.sheet.cursor_ms = None;
                    self.views.sheet.window_start_ms = None;
                    self.views.sheet.data = Some(point);
                    self.needs_redraw = true;
                }
                RouteNetEvent::OrcProgress(msg) => {
                    self.views.boat.status = msg;
                }
                RouteNetEvent::JobDone => {
                    self.route_net_jobs = self.route_net_jobs.saturating_sub(1);
                    // With nothing left running, no busy flag can still be
                    // true honestly. A worker that panicked never sent its
                    // own result, and without this the spinner would turn
                    // for the rest of the session.
                    if self.route_net_jobs == 0 {
                        self.replanning = false;
                        self.current_busy = false;
                        self.replan_asked = false;
                        self.views.routes.net_busy = false;
                        self.views.wind.busy = false;
                        self.views.search.reading = None;
                        if self.views.weather.busy {
                            self.views.weather.busy = false;
                            self.views.weather.status = "The planner stopped unexpectedly. Please try again".into();
                        }
                        if self.views.boat.busy {
                            self.views.boat.busy = false;
                            self.views.boat.status = "The search stopped unexpectedly. Please try again".into();
                        }
                        if self.views.sheet.busy {
                            self.views.sheet.busy = false;
                            self.views.sheet.status =
                                "The forecast stopped unexpectedly. Please try again".into();
                        }
                    }
                }
                RouteNetEvent::OrcFailed(msg) => {
                    self.views.boat.busy = false;
                    self.views.boat.status = msg;
                }
                RouteNetEvent::OrcResults(hits) => {
                    self.views.boat.busy = false;
                    self.views.boat.status = if hits.is_empty() {
                        "No certificate of that name. Try fewer letters or another country".into()
                    } else {
                        if hits.len() == 1 { "1 boat found".into() } else { format!("{} boats found", hits.len()) }
                    };
                    self.views.boat.results = hits;
                }
                RouteNetEvent::PlacesRead { places, progress, of } => {
                    // From a chart folder since left, it is not wanted.
                    if Arc::ptr_eq(&of, &self.place_stop) {
                        self.place_names.add(places);
                        self.views.search.reading = progress;
                        self.search_places();
                    }
                }
                RouteNetEvent::PlacesFailed { why, of } => {
                    if Arc::ptr_eq(&of, &self.place_stop) {
                        self.views.search.reading = None;
                        self.views.search.status = format!("The charts could not be read: {why}");
                    }
                }
                RouteNetEvent::CableWay(offer) => {
                    self.views.weather.cable_way = Some(offer);
                }
                RouteNetEvent::WxFailed(msg) => {
                    self.views.weather.busy = false;
                    self.views.weather.status = msg;
                }
                RouteNetEvent::WxPlanned { plans, show } => {
                    self.views.weather.busy = false;
                    self.views.weather.departures = plans.iter().map(|p| p.view.clone()).collect();
                    self.ready_plans = plans;
                    self.show_plan(show);
                }
                RouteNetEvent::Replanned { followed, answer } => {
                    self.take_replanned(followed, answer);
                }
                RouteNetEvent::Fetched(routes) => {
                    self.ensure_route_store();
                    // A fetched route can replace the very route being
                    // followed — publish and fetch round-trip the same id, so
                    // another client's edit arrives here and renumbers the
                    // legs underneath the follower. Same reasoning as a
                    // manual edit: hold on to the mark, not the index.
                    let steering_to = self.route_follow.as_ref().and_then(|f| {
                        let route = self.route_store.as_ref()?.route(f.route_id)?;
                        Some((f.route_id, route.waypoints.clone()))
                    });
                    let count = routes.len();
                    let mut kept_local: Vec<String> = Vec::new();
                    let mut not_saved = None;
                    if let Some(store) = self.route_store.as_mut() {
                        for (route, wps) in routes {
                            match store.merge_fetched(route, wps) {
                                Ok(Some(kept)) => kept_local.push(kept),
                                Ok(None) => {}
                                Err(e) => not_saved = Some(e),
                            }
                        }
                    }
                    self.views.routes.net_busy = false;
                    self.views.routes.status = if kept_local.is_empty() {
                        format!("Got {count} route(s) from the boat")
                    } else {
                        format!(
                            "Got {count} route(s) from the boat. Kept your changes to {}; \
                             the boat's version is beside it as \"… (Signal K)\".",
                            kept_local.join(", ")
                        )
                    };
                    if let Some(e) = not_saved {
                        self.route_not_saved(&e);
                    }
                    if let Some((id, ahead)) = steering_to {
                        let route =
                            self.route_store.as_ref().and_then(|s| s.route(id)).cloned();
                        if let (Some(follow), Some(route)) =
                            (self.route_follow.as_mut(), route)
                        {
                            if route.waypoints != ahead {
                                follow.retarget(&route, &ahead);
                                self.followed_route_changed();
                            }
                        }
                    }
                }
            }
        }
        self.refresh_route_rows();
        self.needs_redraw = true;
    }

    pub fn routing_busy(&self) -> bool {
        self.route_net_jobs > 0
            || self.chart_load.is_some()
            || self.free_jobs > 0
            || self.views.weather.busy
            || self.views.boat.busy
            || self.views.shop.busy
    }
}
