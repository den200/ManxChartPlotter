//! The routes: drawing and changing them, and following one.

use super::Core;

/// Complete render state for chart visualization
/// A route as it stood before an edit: which marks, in what order, and
/// where each was. Enough to take any edit back — an added, removed,
/// reordered or moved waypoint alike.
pub(crate) struct RouteSnapshot {
    route_id: uuid::Uuid,
    waypoints: Vec<uuid::Uuid>,
    legs: Vec<crate::nav::Leg>,
    positions: Vec<(uuid::Uuid, crate::geo::LatLon)>,
    /// How it was being followed, and what she was making for once edited.
    follow: Option<crate::nav::follow::Following>,
    after: Option<MakingFor>,
    /// What the edit was, for the Undo button: "Moved WP 3".
    what: String,
}

/// The leg, if she is on one, the mark, and whether she has reached it.
type MakingFor = (Option<usize>, Option<uuid::Uuid>, bool);

/// A waypoint being dragged across the chart.
pub(crate) struct RouteDrag {
    waypoint: uuid::Uuid,
    /// Whether it has moved yet: a press that never moves is a tap.
    moved: bool,
}

/// Does this tile's box overlap the camera's ground footprint?
///
/// The footprint is a convex quad — a rectangle untilted, a trapezium tilted —
/// so the separating-axis test over both shapes' edge normals is exact, and
/// cheap enough to run per candidate tile during the quadtree walk. Testing the
/// footprint's *bounding box* instead would pull in the two large wedges either
/// side of the trapezium, which at a 45 degree tilt is most of the tiles.
/// Where in the route a waypoint action means, given both the position the
/// UI saw and the mark's identity.
///
/// The position wins when it still holds that mark — a route may legally
/// visit the same mark twice, and then only the position distinguishes them.
/// Otherwise an earlier action in the same batch has renumbered the list, and
/// the identity is what survives that. `None` when the mark has gone
/// altogether, which is the correct no-op.
pub(crate) fn resolve_waypoint(
    route: &crate::nav::Route,
    index: usize,
    waypoint: uuid::Uuid,
) -> Option<usize> {
    if route.waypoints.get(index) == Some(&waypoint) {
        return Some(index);
    }
    route.waypoints.iter().position(|w| *w == waypoint)
}

/// The name for the next waypoint added to a route: one past the highest
/// "WP n" already on it, not the count — after a deletion the count would
/// hand out a name already in use.
pub(crate) fn next_waypoint_name(store: &crate::nav::RouteStore, id: uuid::Uuid) -> String {
    let n = store
        .route(id)
        .map(|r| {
            r.waypoints
                .iter()
                .filter_map(|w| store.waypoints.get(*w))
                .filter_map(|w| w.name.strip_prefix("WP ")?.parse::<usize>().ok())
                .max()
                .unwrap_or(0)
                .max(r.waypoints.len())
        })
        .unwrap_or(0);
    format!("WP {}", n + 1)
}

/// A name for a new route that no existing route already answers to.
/// "Route 1", then "Route 2" — a plotter full of identical "New route"s is
/// a plotter you cannot navigate by name.
pub(crate) fn unique_route_name(store: Option<&crate::nav::RouteStore>) -> String {
    let Some(store) = store else { return "Route 1".into() };
    let taken: std::collections::HashSet<&str> =
        store.routes().map(|r| r.name.as_str()).collect();
    (1..)
        .map(|n| format!("Route {n}"))
        .find(|name| !taken.contains(name.as_str()))
        .unwrap_or_else(|| "Route".into())
}

impl Core {
    /// The notes on the chart.
    pub(crate) fn notes(&self) -> Vec<crate::render::ui_notes::NoteView> {
        let marks = self.route_store.iter().flat_map(|s| s.loose_waypoints());
        marks.map(|w| crate::render::ui_notes::NoteView { id: w.id, at: w.position, text: w.note() }).collect()
    }

    pub(crate) fn save_note(&mut self, id: uuid::Uuid, at: crate::geo::LatLon, text: &str) {
        self.change_notes("saved", |store| store.save_note(id, at, text));
    }

    pub(crate) fn delete_note(&mut self, id: uuid::Uuid) {
        self.change_notes("deleted", |store| store.delete_waypoint(id));
    }

    /// Done, the field closes; if it could not be, it stays and says why.
    fn change_notes(
        &mut self,
        what: &str,
        change: impl FnOnce(&mut crate::nav::RouteStore) -> Result<(), crate::nav::store::StoreError>,
    ) {
        self.ensure_route_store();
        let done = match self.route_store.as_mut() {
            Some(store) => change(store).map_err(|e| e.to_string()),
            None => Err(self.views.routes.status.clone()),
        };
        match (done, self.views.note.as_mut()) {
            (Ok(()), _) => self.views.note = None,
            (Err(e), Some(draft)) => draft.error = format!("The note could not be {what}: {e}"),
            (Err(e), None) => log::warn!("note not {what}: {e}"),
        }
        self.needs_redraw = true;
    }

    /// If a planner pin is armed, fill its field from this tap and disarm.
    /// Answers whether the tap was claimed.
    pub(crate) fn plan_pick_fill(&mut self, at: crate::geo::LatLon) -> bool {
        let ui = &mut self.views;
        match ui.plan.picking.take() {
            Some(crate::render::ui::PlanPickTarget::From) => ui.plan.from = crate::geo::format_latlon(at.lat, at.lon),
            // Any tap on the chart asks what is there, and its card is where
            // to go there from.
            Some(crate::render::ui::PlanPickTarget::To) | None => return false,
        }
        ui.search.open = true;
        self.needs_redraw = true;
        true
    }

    /// Put the whole of a route on the screen.
    pub(crate) fn show_route(&mut self, route_id: uuid::Uuid) {
        self.ensure_route_store();
        let points = self.route_store.as_ref().and_then(|store| {
            let marks = store.route(route_id)?.waypoints.iter();
            Some(marks.filter_map(|id| store.waypoints.get(*id)).map(|w| w.position).collect())
        });
        self.views.routes.visible.insert(route_id);
        self.look = points;
    }

    /// The visible routes, for the chart overlay.
    pub(crate) fn routes_display(&self) -> Vec<crate::render::ui_routes::RouteDisplay> {
        let Some(store) = self.route_store.as_ref() else {
            return Vec::new();
        };
        let ui = &self.views;
        let active = ui.routes.active;
        store
            .routes()
            .filter(|r| {
                ui.routes.visible.contains(&r.id)
                    || active == Some(r.id)
                    || ui.routes.editing == Some(r.id)
            })
            .map(|r| {
                let is_active = active == Some(r.id);
                let to_wp = self.route_follow.as_ref().filter(|_| is_active).and_then(|f| f.target(r));
                let points = r
                    .waypoints
                    .iter()
                    .enumerate()
                    .filter_map(|(i, id)| {
                        let wp = store.waypoints.get(*id)?;
                        // The plan's ETA lives on the leg ENDING here.
                        let eta = (i > 0)
                            .then(|| r.legs.get(i - 1))
                            .flatten()
                            .and_then(|l| l.plan.as_ref())
                            .map(|p| {
                                // Local, like the weather sheet's clock: the
                                // same instant must not read 12:00 beside the
                                // barbs and 14:00 on the sheet.
                                p.eta.with_timezone(&chrono::Local).format("%H:%M").to_string()
                            });
                        let arrival_radius_m = (to_wp == Some(*id))
                            .then(|| wp.arrival_radius_nm.unwrap_or(0.1) * crate::geo::METRES_PER_NM);
                        Some(crate::render::ui_routes::RoutePointDisplay {
                            at: wp.position,
                            name: wp.name.clone(),
                            eta,
                            arrival_radius_m,
                        })
                    })
                    .collect();
                let editing = ui.routes.editing == Some(r.id);
                let sailed = self.route_follow.as_ref().filter(|_| is_active).and_then(|f| f.sailed_to(r, &store.waypoints));
                crate::render::ui_routes::RouteDisplay {
                    name: r.name.clone(),
                    editing,
                    selected: ui.routes.selected.filter(|_| editing),
                    is_active,
                    active_leg: sailed.map(|s| s.0),
                    abeam: sailed.and_then(|s| s.1),
                    points,
                }
            })
            .collect()
    }

    /// Whether the chart is keeping the boat centred.
    pub fn follow_on(&self) -> bool {
        self.views.instruments.follow
    }

    /// Load the route store on first use, reporting problems into the window.
    pub(crate) fn ensure_route_store(&mut self) {
        if self.route_store.is_some() {
            return;
        }
        // `MANX_ROUTES=<dir>` points the store elsewhere — captures and
        // tests must not write into the user's real route folder.
        let dir = std::env::var("MANX_ROUTES")
            .map(std::path::PathBuf::from)
            .ok()
            .or_else(crate::nav::RouteStore::default_dir)
            .unwrap_or_else(|| std::path::PathBuf::from("routes"));
        match crate::nav::RouteStore::open(dir) {
            Ok((store, problems)) => {
                if !problems.is_empty() {
                    let what = problems.iter().map(|p| p.to_string()).collect::<Vec<_>>().join("; ");
                    self.trouble("Some routes or notes could not be read", &what);
                    self.views.routes.status = what;
                }
                self.route_store = Some(store);
            }
            Err(e) => {
                self.views.routes.status = format!("Route store unavailable: {e}");
                self.trouble("Routes and notes cannot be read or saved", &e);
            }
        }
    }

    /// Begin following a route: the action handler and the capture hook share
    /// this.
    pub(crate) fn activate_route(&mut self, route_id: uuid::Uuid) {
        self.ensure_route_store();
        // Followed already, it goes on from the mark she is steering to.
        if self.route_follow.as_ref().is_some_and(|f| f.route_id == route_id) {
            return;
        }
        let started = self
            .route_store
            .as_ref()
            .and_then(|s| s.route(route_id))
            .and_then(|r| {
                crate::nav::Following::start(r, crate::nav::FollowConfig::default())
                    .map(|f| (f, r.name.clone()))
            });
        match started {
            Some((f, name)) => {
                // A better way begins where she was when it was looked for; from
                // where she is now it has not been checked.
                let offered = self.views.weather.reroute.as_ref().is_some_and(|o| o.route_id == Some(route_id));
                self.route_follow = Some(if offered { f.under_way() } else { f });
                // Followed from the start again: no Undo takes that back.
                self.route_undo.iter_mut().for_each(|s| s.follow = None);
                self.replanned_at = None;
                if offered {
                    self.look_again_soon();
                }
                // The card that asked whether to keep it has its answer; its
                // × would now delete the route she sails by.
                if self.views.weather.planned.as_ref().is_some_and(|p| p.route_id == route_id) {
                    self.views.weather.planned = None;
                }
                // The better route on offer, taken from the list: it is
                // no longer an offer, to be thrown away unanswered. One for
                // the route followed before is.
                if offered {
                    self.views.weather.reroute = None;
                }
                self.drop_reroute();
                self.views.routes.active = Some(route_id);
                self.views.routes.visible.insert(route_id);
                self.views.routes.status = format!("Following {name}");
            }
            None => {
                self.views.routes.status =
                    "That route cannot be followed (fewer than two waypoints)".into();
            }
        }
        self.refresh_route_rows();
    }

    /// Go on with the route followed when Manx last ran.
    pub(crate) fn restore_followed(&mut self) {
        let Some(kept) = self.watch.followed else { return };
        self.activate_route(kept.route);
        let route = self.route_store.as_ref().and_then(|s| s.route(kept.route));
        if let (Some(follow), Some(route)) = (self.route_follow.take(), route) {
            self.route_follow = Some(follow.restored(route, kept));
        }
    }

    /// Keep which route is followed, and how far, for a restart.
    pub(crate) fn keep_followed(&mut self) {
        let route = |id| self.route_store.as_ref()?.route(id);
        let now = self.route_follow.as_ref().and_then(|f| f.kept(route(f.route_id)?));
        // Not for a capture, which shows the boat of its own run.
        if now != self.watch.followed && std::env::var_os("MANX_SHOT").is_none() {
            self.watch.followed = now;
            self.save_watch();
        }
    }

    /// Rebuild the routes window's table from the store.
    pub(crate) fn refresh_route_rows(&mut self) {
        let ui = &mut self.views;
        let active = ui.routes.active;
        let editing = ui.routes.editing;
        ui.routes.rows = self
            .route_store
            .as_ref()
            .map(|store| {
                store
                    .routes()
                    .map(|r| crate::render::ui_routes::RouteRow {
                        id: r.id,
                        name: r.name.clone(),
                        legs: r.legs.len(),
                        distance_nm: r.total_distance_nm(),
                        active: active == Some(r.id),
                        visible: ui.routes.visible.contains(&r.id) || active == Some(r.id),
                        // Only the route under the editor pays for its list.
                        waypoints: if editing == Some(r.id) {
                            r.waypoints
                                .iter()
                                .enumerate()
                                .filter_map(|(i, wid)| {
                                    let wp = store.waypoints.get(*wid)?;
                                    Some(crate::render::ui_routes::RouteWaypointRow {
                                        id: wp.id,
                                        name: wp.name.clone(),
                                        lat: wp.position.lat,
                                        lon: wp.position.lon,
                                        leg: i.checked_sub(1).and_then(|p| {
                                            let prev = store.waypoints.get(r.waypoints[p])?;
                                            let (m, brg) = crate::geo::range_bearing(
                                                prev.position,
                                                wp.position,
                                            );
                                            Some((
                                                m / crate::geo::METRES_PER_NM,
                                                brg.to_degrees().rem_euclid(360.0),
                                            ))
                                        }),
                                    })
                                })
                                .collect()
                        } else {
                            Vec::new()
                        },
                        provenance: r.generated.as_ref().map(|g| {
                            format!(
                                "wx: {} run {} · {}",
                                g.grib_source.as_deref().unwrap_or("?"),
                                g.grib_run
                                    .map(|t| t.format("%d %b %HZ").to_string())
                                    .unwrap_or_default(),
                                g.polar
                            )
                        }),
                    })
                    .collect()
            })
            .unwrap_or_default();
    }

    /// Take the guidance strip down.
    ///
    /// A strip of steering numbers that stopped updating is worse than no
    /// strip: XTE, bearing and time-to-go all still look live, and nothing
    /// on screen says the fix behind them is minutes old. The same reasoning
    /// as the instrument bar clearing itself when Signal K drops.
    pub(crate) fn clear_guidance(&mut self) {
        self.guidance_waiting(None);
    }

    /// No guidance this frame. `why`, when a route is still being followed,
    /// is what the strip says instead.
    pub(crate) fn guidance_waiting(&mut self, why: Option<String>) {
        if self.views.routes.guidance.take().is_some() || self.views.routes.guidance_waiting != why {
            self.needs_redraw = true;
        }
        self.views.routes.guidance_waiting = why;
    }

    /// Start a new, empty route and open it for drawing on the chart.
    pub(crate) fn create_route(&mut self) {
        self.finish_route_edit();
        self.ensure_route_store();
        let route = crate::nav::Route::new(unique_route_name(
            self.route_store.as_ref(),
        ));
        let id = route.id;
        let saved = self
            .route_store
            .as_mut()
            .map(|s| s.upsert_route(route))
            .transpose();
        match saved {
            Ok(_) => {
                self.views.routes.editing = Some(id);
                self.views.routes.open = false;
                self.views.routes.visible.insert(id);
                self.views.routes.status =
                    "tap the chart to place the first waypoint".into();
                self.refresh_route_rows();
                self.needs_redraw = true;
            }
            Err(e) => {
                self.route_not_saved(&e);
            }
        }
    }

    /// A route changed here and not on disk. Said over the chart: the
    /// Routes window is closed while one is drawn.
    pub(crate) fn route_not_saved(&mut self, why: &dyn std::fmt::Display) {
        log::warn!("route not saved: {why}");
        self.trouble("A route could not be saved and is lost when Manx closes", why);
        self.views.routes.status = format!("Could not save the route: {why}");
    }

    /// Stop following, and forget the guidance the strip was drawing.
    pub(crate) fn deactivate_route(&mut self) {
        self.route_follow = None;
        self.drop_reroute();
        self.views.routes.weather_routed = false;
        self.views.routes.active = None;
        self.views.routes.guidance = None;
        self.views.routes.guidance_waiting = None;
        self.refresh_route_rows();
        self.needs_redraw = true;
    }

    /// Apply an edit to a stored route and write it back.
    ///
    /// Every manual edit goes through here so that saving, re-deriving the
    /// legs (which `upsert_route` does), refreshing the table and reporting
    /// a failure all happen in exactly one place. The closure sees the route
    /// by value; returning `false` abandons the edit untouched.
    pub(crate) fn edit_route(&mut self, id: uuid::Uuid, edit: impl FnOnce(&mut crate::nav::Route) -> bool) {
        self.ensure_route_store();
        // Which mark are we steering to? Reordering, reversing or removing a
        // waypoint renumbers the legs, and a follower holding a bare index
        // would silently start guiding somewhere the crew never chose. The
        // index is restored below from the identity of the target.
        let steering_to = self
            .route_follow
            .as_ref()
            .filter(|f| f.route_id == id)
            .and_then(|_| Some(self.route_store.as_ref()?.route(id)?.waypoints.clone()));

        let Some(store) = self.route_store.as_mut() else { return };
        let Some(mut route) = store.route(id).cloned() else { return };
        if !edit(&mut route) {
            return;
        }
        let result = store.upsert_route(route);
        if let Err(e) = result {
            // The route in use has changed all the same: go on below.
            self.route_not_saved(&e);
        }

        if let Some(target) = steering_to {
            let route = self.route_store.as_ref().and_then(|s| s.route(id)).cloned();
            if let (Some(follow), Some(route)) = (self.route_follow.as_mut(), route) {
                if route.waypoints != target {
                    follow.retarget(&route, &target);
                    self.followed_route_changed();
                }
            }
        }
        // A route the user is editing is a route they want to watch.
        self.views.routes.visible.insert(id);
        self.refresh_route_rows();
        self.update_route_following();
        self.needs_redraw = true;
    }

    /// Append a waypoint at a tapped position to the route being edited.
    /// Answers whether the tap was claimed.
    /// Leave route editing, however the user got out: Done, closing the
    /// window, or starting on another route. A route left with no waypoints
    /// is discarded — pressing New route and changing your mind should not
    /// leave "Route 3 · 0 legs" behind to be cleaned up by hand.
    pub(crate) fn finish_route_edit(&mut self) {
        self.views.routes.status.clear();
        // A mark still held is put down where it is, and saved.
        self.route_drag_end();
        let mut status = self.views.routes.status.clone();
        self.views.routes.undo = None;
        self.views.routes.selected = None;
        self.route_undo.clear();
        let Some(id) = self.views.routes.editing.take() else {
            return;
        };
        let empty = self
            .route_store
            .as_ref()
            .and_then(|s| s.route(id))
            .is_some_and(|r| r.waypoints.is_empty());
        if empty {
            if self.views.routes.active == Some(id) {
                self.deactivate_route();
            }
            if let Some(Ok(_)) = self.route_store.as_mut().map(|s| s.delete_route(id)) {
                status = "empty route discarded".into();
            }
            self.views.routes.visible.remove(&id);
        }
        self.views.routes.status = status;
        self.refresh_route_rows();
        self.needs_redraw = true;
    }

    pub(crate) fn route_edit_append(&mut self, at: crate::geo::LatLon) -> bool {
        let Some(id) = self.views.routes.editing else {
            return false;
        };
        self.ensure_route_store();
        let Some(store) = self.route_store.as_mut() else { return false };
        if store.route(id).is_none() {
            // The route went away under the editor; drop the mode rather
            // than swallowing taps forever.
            self.views.routes.editing = None;
            return false;
        }
        let name = next_waypoint_name(store, id);
        let before = self.route_snapshot(id, &format!("Added {name}"));
        let Some(store) = self.route_store.as_mut() else { return false };
        let wp = crate::nav::model::Waypoint::new(name, at.lat, at.lon);
        let wp_id = wp.id;
        store.waypoints.insert(wp);
        self.edit_route(id, |route| {
            route.waypoints.push(wp_id);
            true
        });
        self.push_route_undo(before);
        true
    }

    /// A tap on the chart while a route is being drawn. On a waypoint it
    /// picks that waypoint out (to rename or remove — or, tapped again, lets
    /// it go); on a leg it puts a new waypoint into the leg there; on open
    /// water it adds one to the end. Answers whether the tap was claimed.
    pub(crate) fn route_edit_tap(
        &mut self,
        hit: Option<(uuid::Uuid, crate::render::ui_routes::RouteHit)>,
        at: crate::geo::LatLon,
    ) -> bool {
        use crate::render::ui_routes::RouteHit;
        match hit {
            Some((_, RouteHit::Waypoint(i))) => {
                self.views.routes.selected = (self.views.routes.selected != Some(i)).then_some(i);
                self.needs_redraw = true;
                true
            }
            Some((id, RouteHit::Leg(i))) => {
                let Some(store) = self.route_store.as_mut() else { return false };
                let name = next_waypoint_name(store, id);
                let wp = crate::nav::model::Waypoint::new(name.clone(), at.lat, at.lon);
                let wp_id = wp.id;
                let before = self.route_snapshot(id, &format!("Added {name}"));
                if let Some(store) = self.route_store.as_mut() {
                    store.waypoints.insert(wp);
                }
                self.edit_route(id, |route| {
                    let at = (i + 1).min(route.waypoints.len());
                    route.waypoints.insert(at, wp_id);
                    true
                });
                self.push_route_undo(before);
                self.views.routes.selected = Some(i + 1);
                true
            }
            None => {
                self.views.routes.selected = None;
                self.route_edit_append(at)
            }
        }
    }

    /// Take hold of this waypoint of the route being drawn.
    pub(crate) fn route_drag_begin(&mut self, waypoint: uuid::Uuid) -> bool {
        self.route_drag = Some(RouteDrag { waypoint, moved: false });
        true
    }

    /// The waypoint being dragged is here now.
    pub fn route_drag_move(&mut self, at: crate::geo::LatLon) {
        let Some(drag) = self.route_drag.as_ref() else { return };
        let (waypoint, first_move) = (drag.waypoint, !drag.moved);
        let Some(id) = self.views.routes.editing else { return };
        if first_move {
            let name = self
                .route_store
                .as_ref()
                .and_then(|s| s.waypoints.get(waypoint))
                .map(|w| w.name.clone())
                .unwrap_or_default();
            let before = self.route_snapshot(id, &format!("Moved {name}"));
            self.push_route_undo(before);
            if let Some(drag) = self.route_drag.as_mut() {
                drag.moved = true;
            }
        }
        if let Some(store) = self.route_store.as_mut() {
            store.move_waypoint_unsaved(waypoint, crate::geo::LatLon::new(at.lat.clamp(-89.9, 89.9), at.lon));
        }
        self.refresh_route_rows();
        self.needs_redraw = true;
    }

    /// Let go of the waypoint in hand, writing where it now is. Answers
    /// whether it was moved at all; a press that never moved is a tap.
    pub fn route_drag_end(&mut self) -> bool {
        let Some(drag) = self.route_drag.take() else { return false };
        if !drag.moved {
            return false;
        }
        let saved = self.route_store.as_mut().and_then(|store| {
            let wp = store.waypoints.get(drag.waypoint)?.clone();
            Some(store.update_waypoint(wp))
        });
        if let Some(Err(e)) = saved {
            self.route_not_saved(&e);
        }
        self.followed_mark_moved(drag.waypoint);
        self.refresh_route_rows();
        self.update_route_following();
        // The edit is only done now.
        if let Some(id) = self.route_undo.last().map(|s| s.route_id) {
            let after = self.making_for(id);
            if let Some(last) = self.route_undo.last_mut() {
                last.after = after;
            }
        }
        self.needs_redraw = true;
        true
    }

    fn followed_mark_moved(&mut self, mark: uuid::Uuid) {
        let Some(follow) = self.route_follow.as_mut() else { return };
        let route = self.route_store.as_ref().and_then(|s| s.route(follow.route_id));
        let Some(route) = route.filter(|r| r.waypoints.contains(&mark)) else { return };
        follow.mark_moved(route, mark);
        self.followed_route_changed();
    }

    /// A better way was looked for from the route as it was, to where that
    /// led: it is no answer any more. What was said of danger stands.
    pub(crate) fn followed_route_changed(&mut self) {
        self.replan_outdated = self.replanning;
        self.look_again_soon();
        if self.views.weather.reroute.as_ref().is_some_and(|o| o.route_id.is_some()) {
            self.drop_reroute();
        }
    }

    /// The route as it stands, to be kept for Undo before an edit.
    pub(crate) fn route_snapshot(&self, id: uuid::Uuid, what: &str) -> Option<RouteSnapshot> {
        let store = self.route_store.as_ref()?;
        let route = store.route(id)?;
        Some(RouteSnapshot {
            route_id: id,
            waypoints: route.waypoints.clone(),
            legs: route.legs.clone(),
            positions: route
                .waypoints
                .iter()
                .filter_map(|w| Some((*w, store.waypoints.get(*w)?.position)))
                .collect(),
            follow: self.route_follow.clone().filter(|f| f.route_id == id),
            after: None,
            what: what.to_string(),
        })
    }

    /// Keep a snapshot for Undo, now that the edit it precedes has happened.
    pub(crate) fn push_route_undo(&mut self, before: Option<RouteSnapshot>) {
        let Some(mut before) = before else { return };
        before.after = self.making_for(before.route_id);
        // Only for the route on the chart's drawing board: the list's
        // buttons work on any route, and their Undo lives with the editor.
        if self.views.routes.editing != Some(before.route_id) {
            return;
        }
        self.views.routes.undo = Some(before.what.clone());
        self.route_undo.push(before);
        // Fifty steps back is further than anyone retraces by hand.
        if self.route_undo.len() > 50 {
            self.route_undo.remove(0);
        }
    }

    /// What she is making for, if this route is the one followed.
    fn making_for(&self, id: uuid::Uuid) -> Option<MakingFor> {
        let follow = self.route_follow.as_ref().filter(|f| f.route_id == id)?;
        Some((follow.leg(), follow.target(self.route_store.as_ref()?.route(id)?), follow.done()))
    }

    /// Take back the last edit made to the route being drawn.
    pub(crate) fn undo_route_edit(&mut self) {
        let Some(snapshot) = self.route_undo.pop() else { return };
        // Nothing passed since the edit: she is where she was before it, and
        // a mark that comes back behind her is not a new one.
        let making_for = self.making_for(snapshot.route_id);
        let before = snapshot.follow.filter(|before| {
            let (Some(now), Some(after)) = (making_for, snapshot.after) else { return false };
            // The mark itself, reached since, stays reached.
            let marks = before.leg().map_or(before.leg, |leg| leg + 1);
            let same_mark = snapshot.waypoints.get(marks).copied() == now.1;
            (now.0, now.1) == (after.0, after.1) && (now.2 == after.2 || (now.2 && same_mark))
        });
        let now = self.route_follow.clone();
        let mut moved = Vec::new();
        for (id, position) in &snapshot.positions {
            let Some(store) = self.route_store.as_mut() else { break };
            if store.waypoints.get(*id).is_some_and(|w| w.position != *position) {
                store.move_waypoint_unsaved(*id, *position);
                if let Some(wp) = store.waypoints.get(*id).cloned() {
                    let _ = store.update_waypoint(wp);
                }
                self.followed_mark_moved(*id);
                moved.push(*id);
            }
        }
        let (waypoints, legs) = (snapshot.waypoints, snapshot.legs);
        self.edit_route(snapshot.route_id, |route| {
            (route.waypoints, route.legs) = (waypoints, legs);
            true
        });
        let route = self.route_store.as_ref().and_then(|s| s.route(snapshot.route_id));
        if let (Some(before), Some(now), Some(route)) = (before, now, route) {
            // Making for the same mark, in the same place?
            let steered_to = making_for.and_then(|m| m.1).filter(|m| !moved.contains(m));
            if let Some(follow) = before.resumed(route, &now, steered_to) {
                self.route_follow = Some(follow);
                self.update_route_following();
            }
        }
        self.views.routes.undo = self.route_undo.last().map(|s| s.what.clone());
        self.views.routes.selected = None;
    }

    /// Advance the follower with the latest fix and feed the strip.
    pub(crate) fn update_route_following(&mut self) {
        let held = self.route_drag.as_ref().filter(|d| d.moved).map(|d| d.waypoint);
        // Compute everything with short borrows, then write to the UI.
        let update = {
            let (Some(follow), Some(store)) =
                (self.route_follow.as_mut(), self.route_store.as_ref())
            else {
                self.clear_guidance();
                return;
            };
            let Some(route) = store.route(follow.route_id) else {
                self.clear_guidance();
                return;
            };
            let name = route.name.clone();
            if route.legs.is_empty() {
                if let Some((lat, lon)) = self.fleet.own.position() {
                    follow.seen(crate::geo::LatLon::new(lat, lon));
                }
                self.guidance_waiting(Some(format!(
                    "Following {name} — it needs at least two waypoints"
                )));
                return;
            }
            let fresh = self
                .fleet
                .own
                .get("navigation.position")
                .is_some_and(|r| !r.is_stale());
            let Some((lat, lon)) = self.fleet.own.position().filter(|_| fresh) else {
                // No fix, or a fix gone stale: the last guidance is not
                // guidance any more, it is a photograph of one.
                self.guidance_waiting(Some(format!(
                    "Following {name} — waiting for a position fix"
                )));
                return;
            };
            let here = crate::geo::LatLon::new(lat, lon);
            if !self.steady.believe(here, crate::clock::since_boot().as_secs() as i64) {
                self.guidance_waiting(Some(format!(
                    "Following {name} — the position jumped, waiting for it to settle"
                )));
                return;
            }
            follow.held = held;
            // Signal K is SI: m/s and radians. Guidance speaks knots/degrees.
            let sog_kt = self
                .fleet
                .own
                .live("navigation.speedOverGround")
                .map(|v| v * 3600.0 / 1852.0);
            let cog_deg = self
                .fleet
                .own
                .live("navigation.courseOverGroundTrue")
                .map(f64::to_degrees);
            follow
                .update(
                    route,
                    &store.waypoints,
                    here,
                    sog_kt,
                    cog_deg,
                )
        };
        let followed = self
            .route_follow
            .as_ref()
            .and_then(|f| self.route_store.as_ref()?.route(f.route_id));
        let by_weather = followed.is_some_and(|r| r.generated.as_ref().is_some_and(|g| g.grib_source.is_some()));
        let due = followed.is_some_and(|r| crate::nav::wxroute::replan_due(r, self.replanned_at, chrono::Utc::now()));
        let finished = update.as_ref().is_none_or(|g| g.finished);
        self.views.routes.weather_routed = by_weather && !finished;
        let planning = self.views.weather.busy;
        if due && !finished && !planning && held.is_none() {
            self.spawn_replan(false);
        }
        let Some(guidance) = update else {
            // Nothing left to steer to — the route lost its legs under us.
            self.clear_guidance();
            return;
        };

        if self.views.routes.guidance.as_ref() != Some(&guidance) {
            self.needs_redraw = true;
        }
        self.views.routes.guidance = Some(guidance);
        self.views.routes.guidance_waiting = None;
    }
}
