//! egui integration.
//!
//! Deliberately shallow. egui owns no window, no event loop and no part of the
//! chart pipeline: it draws in its own pass over the already-resolved surface,
//! after the chart is finished with it. That keeps the two independent — the
//! chart pass keeps its multisampling and its depth buffer, egui needs neither
//! — and it means a mistake in the UI cannot change a pixel of the chart.
//!
//! Everything the UI needs to say about the world goes through [`UiState`], and
//! everything it wants done comes back as [`UiAction`]. The chart renderer
//! never calls egui and egui never calls the chart renderer.

use egui_wgpu::ScreenDescriptor;

/// What the UI asks the application to do.
///
/// Returned rather than executed so the UI stays a pure function of state:
/// nothing in here borrows the renderer, so a panel cannot accidentally reach
/// into the camera or the tile cache.
#[derive(Debug, Clone, PartialEq)]
pub enum UiAction {
    /// The Safety window's settings (or the notice) changed: save them.
    SafetyChanged,
    /// Silence every ringing alarm.
    AlarmsSilence,
    /// Let the alarm be heard once.
    SoundTest,
    /// Man overboard: mark the boat's position now.
    MobMark,
    /// The person is back aboard.
    MobClear,
    /// Start the anchor watch round the boat's position now.
    AnchorDrop,
    /// Stop the anchor watch.
    AnchorUp,
    /// A note in the logbook: today's (stamped now, with the position) or,
    /// with `day`, a remark on a past day.
    LogNoteAdd { day: Option<chrono::NaiveDate>, text: String },
    LogNoteDelete(crate::nav::logbook::Note),
    /// Open a day in the logbook, or go back to the list.
    LogSelect { day: Option<chrono::NaiveDate> },
    /// Fit the open day's track on the screen.
    LogFit,
    LogExport { day: chrono::NaiveDate, csv: bool },
    LogDelete(chrono::NaiveDate),
    /// Write a note on the chart, or change the words of one.
    NoteSave { id: uuid::Uuid, lat: f64, lon: f64, text: String },
    NoteDelete { id: uuid::Uuid },
    /// Close the object-query bubble.
    DismissPick,
    /// The display settings changed: re-apply them and save.
    DisplayChanged,
    /// Look up what is installed, and ask NOAA for sizes and dates.
    FreeChartsRefresh,
    /// Download (or update) a NOAA package.
    FreeChartsDownload { code: String },
    /// Stop the download in progress.
    FreeChartsCancel,
    /// Delete an installed NOAA package.
    FreeChartsRemove { code: String },
    /// Abandon the passage plan being computed.
    PlanCancel,
    /// Keep the boat centred on the chart, or stop.
    FollowSet { on: bool },
    /// Which way up the chart is drawn.
    ChartUpSet { mode: ChartUp },
    /// Zoom about the middle of the chart: above 1 is in, below 1 is out.
    Zoom { factor: f32 },
    /// Put the whole of a route on the screen.
    RouteShow { route_id: uuid::Uuid },
    /// Plan a passage from the boat (or the planner's start, if one is
    /// set) to this position — "go here", from a tap on the chart.
    /// `name`: the place was looked up by it.
    PlanTo { lat: f64, lon: f64, sail: bool, name: Option<String> },
    /// Read the names off the charts, for the search to look in.
    PlacesRead,
    /// What is typed in the search changed.
    PlaceSearch,
    /// Show one of the places found on the chart.
    PlaceShow { index: usize },
    /// Add this position to the route being drawn, starting one if none is.
    RouteAddPoint { lat: f64, lon: f64 },
    /// Take the forecast for this position.
    WeatherAt { lat: f64, lon: f64 },
    /// Put away the card about the last plan.
    PlanDismiss,
    /// Plan the way under a cable of unknown height that the card offers.
    PlanUnderCable,
    /// Take the plan for another departure instead.
    PlanDeparture { index: usize },
    /// Hold the route being followed against the newest forecast now.
    ReplanNow,
    /// Change over to the better route that was found, or stay.
    RerouteTake,
    RerouteKeep,
    /// Sign in to the chart shop and list what the account owns.
    ShopSignIn {
        email: String,
        password: String,
        /// Keep the session on this device, so the next start is signed in.
        remember: bool,
    },
    /// Re-read the entitlement list.
    ShopRefresh,
    /// Forget the session.
    ShopSignOut,
    /// Register this machine with the account under a name.
    ShopRegister { system_name: String },
    /// Claim a slot for a chart and ask the shop for its current edition.
    ShopDownload { chart_id: String },
    /// The user accepted the o-charts licence agreement on screen.
    EulaAccept,
    /// The user would not: the charts stay closed.
    EulaDecline,
    /// Open the licence agreement of the charts in use, to read.
    EulaRead,
    /// Put a download that spends a licence slot to the user first.
    ShopConfirmDownload { chart_id: String },
    /// Drop the pending confirmation.
    ShopCancelDownload,
    /// Open the Signal K stream at this address.
    SignalKConnect { url: String },
    /// Close it and stop reconnecting.
    SignalKDisconnect,
    /// The instrument layout changed and should be written to disk.
    SettingsChanged,
    /// Open (and lazily load) the routes window.
    RoutesOpen,
    /// Follow this route.
    RouteActivate { route_id: uuid::Uuid },
    /// Stop following.
    RouteDeactivate,
    /// PUT this route to the Signal K server's resources.
    RoutePublish { route_id: uuid::Uuid },
    /// Save a route as a GPX file in Downloads, for another plotter.
    RouteExport { route_id: uuid::Uuid },
    /// Read the server's route resources into the store.
    RoutesFetchSignalK,
    /// Start a new, empty route and open it for editing.
    RouteCreate,
    /// Delete a route and its file.
    RouteDelete { route_id: uuid::Uuid },
    /// Give a route a new name.
    RouteRename { route_id: uuid::Uuid, name: String },
    /// Open a route for editing — while one is open, a chart tap appends a
    /// waypoint to it. `None` closes the editor.
    RouteEdit { route_id: Option<uuid::Uuid> },
    /// Drop this waypoint from the route. The mark itself survives: a plan
    /// changing its mind does not unmake a place.
    ///
    /// Carrying both the position and the identity is deliberate. The UI
    /// builds its actions from a snapshot of the row, so by the time one is
    /// applied an earlier action in the same batch may already have
    /// renumbered the list; the identity survives that. The index is still
    /// the primary key because a route may legally visit the same mark
    /// twice, and then only the position says which one was meant.
    RouteWaypointDelete {
        route_id: uuid::Uuid,
        index: usize,
        waypoint: uuid::Uuid,
    },
    /// Put back the waypoint removed last.
    RouteWaypointUndo,
    /// Move a waypoint one place earlier (`-1`) or later (`+1`).
    RouteWaypointMove {
        route_id: uuid::Uuid,
        index: usize,
        waypoint: uuid::Uuid,
        delta: i32,
    },
    /// Give this waypoint a new name.
    RouteWaypointRename {
        route_id: uuid::Uuid,
        index: usize,
        waypoint: uuid::Uuid,
        name: String,
    },
    /// Sail the route the other way round.
    RouteReverse { route_id: uuid::Uuid },
    /// Load this folder of charts, replacing whatever is showing.
    ChartFolderOpen { path: String },
    /// Read the same folder again, the view left where it is.
    ChartFolderReload,
    /// Show or hide the weather sheet along the bottom of the chart.
    WeatherSheetToggle,
    /// Take the whole forecast for what is on screen now: the point forecast
    /// behind the sheet, and whichever chart fields are switched on.
    WeatherRefreshHere,
    /// Show or hide the wind field (the barbs) over the chart.
    WindToggle,
    /// Show or hide the wind as a wash of colour over the chart.
    WindFillToggle,
    /// Show or hide the surface current over the chart.
    CurrentFieldToggle,
    /// Search ORC certificates for a class or boat name.
    BoatSearch { query: String, country: String },
    /// Install the polar (and specs) of a search hit by index.
    BoatUsePolar { index: usize },
    /// Weather-route between a route's endpoints, on the current forecast.
    WeatherRoute { route_id: uuid::Uuid },
}

/// The Charts window's three ways to get charts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChartsTab {
    /// Buy o-charts cells.
    #[default]
    Shop,
    /// Download free NOAA charts.
    Free,
    /// Point at a folder of charts already on disk.
    Folder,
}

/// One NOAA package, as the Free charts tab lists it.
#[derive(Debug, Clone)]
pub struct FreeRow {
    pub code: &'static str,
    pub name: &'static str,
    /// What NOAA offers now; `None` until asked (or if it did not answer).
    pub remote: Option<crate::shop::noaa::Remote>,
    pub installed: Option<crate::shop::noaa::Installed>,
}

/// The Free charts tab.
#[derive(Debug, Clone, Default)]
pub struct FreeChartsView {
    pub rows: Vec<FreeRow>,
    pub filter: String,
    /// NOAA has been asked for sizes and dates this session.
    pub probed: bool,
    /// The package downloading now: code, bytes so far, total.
    pub active: Option<(String, u64, u64)>,
    /// A package whose removal is waiting for a second tap.
    pub confirm_remove: Option<String>,
    pub status: String,
    /// The last download that failed, and why — shown on its row, where
    /// the eye is, not only in the line under the list.
    pub failed: Option<(String, String)>,
    /// Where packages are saved, for the line that says so.
    pub folder: String,
}

/// The chart folder in use, and the browser for choosing another.
///
/// Only the chosen folder is written to disk; where the user happened to be
/// browsing when they picked it is nobody's business next session. A plotter
/// that boots on a boat should come up on its own charts without a command
/// line, which is the whole reason this is remembered at all.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct ChartFolderView {
    /// The folder the charts came from. Empty until one is chosen.
    pub chosen: String,
    /// Which tab of the Charts window is showing.
    #[serde(skip)]
    pub tab: ChartsTab,
    /// The directory on show.
    #[serde(skip)]
    pub at: String,
    /// Which directory [`entries`](Self::entries) describes. The listing is
    /// re-read when this falls behind `at` and never per frame: a folder of
    /// six hundred cells is a syscall per entry, and this window is drawn
    /// sixty times a second.
    #[serde(skip)]
    pub scanned: Option<String>,
    /// Sub-directories of `at`, by name, in reading order.
    #[serde(skip)]
    pub entries: Vec<String>,
    /// How many `.oesu` cells sit in `at` — the catalogue reads no other
    /// extension, so this is exactly what would load.
    #[serde(skip)]
    pub cells: usize,
    /// The count stopped early: this folder holds a lot besides charts.
    #[serde(skip)]
    pub cells_partial: bool,
    #[serde(skip)]
    pub status: String,
    /// Charts that should be there and are not, for the notice over the
    /// chart. Empty once it has been read.
    #[serde(skip)]
    pub trouble: String,
    /// A folder is being loaded in the background.
    #[serde(skip)]
    pub loading: bool,
}

impl ChartFolderView {
    /// Re-read the listing if it has fallen behind the directory on show.
    pub fn rescan(&mut self) {
        if self.scanned.as_deref() == Some(self.at.as_str()) {
            return;
        }
        self.entries.clear();
        self.cells = 0;
        match std::fs::read_dir(&self.at) {
            Ok(rd) => {
                for entry in rd.flatten() {
                    let path = entry.path();
                    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                        continue;
                    };
                    // Dot-directories are noise on a chart plotter.
                    if name.starts_with('.') {
                        continue;
                    }
                    if path.is_dir() {
                        self.entries.push(name.to_string());
                    } else if path
                        .extension()
                        .is_some_and(|e| e.eq_ignore_ascii_case("oesu"))
                    {
                        self.cells += 1;
                    }
                }
                self.entries.sort_by_key(|n| n.to_lowercase());
                // Free S-57 charts (NOAA's ENC_ROOT and the like) sit in a
                // folder per cell, so count those below this one too — the
                // same search the catalogue makes.
                // Bounded: this runs on the UI thread, and a home folder
                // holds far more than charts. A few thousand entries answer
                // for any chart folder in milliseconds.
                let (found, more) =
                    crate::senc::find_s57_cells_within(std::path::Path::new(&self.at), 5, 3_000);
                self.cells += found.len();
                self.cells_partial = more;
                self.status.clear();
            }
            Err(e) => self.status = format!("cannot read this folder: {e}"),
        }
        self.scanned = Some(self.at.clone());
    }

    /// Move to `dir` and mark the listing stale.
    pub fn go(&mut self, dir: String) {
        self.at = dir;
    }
}

#[cfg(test)]
mod chart_folder_tests {
    use super::ChartFolderView;

    /// The listing is read once per folder, not once per frame: this window
    /// is drawn sixty times a second and a chart set is six hundred entries.
    #[test]
    fn a_folder_is_read_once_and_then_left_alone() {
        // A fresh folder of its own: a fixed name under the shared temp
        // directory collides with any other run of the suite going at the
        // same moment, which then deletes this one's files mid-test.
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_path_buf();
        std::fs::create_dir_all(dir.join("Denmark")).unwrap();
        std::fs::create_dir_all(dir.join(".hidden")).unwrap();
        std::fs::write(dir.join("OC-45-A.oesu"), b"x").unwrap();
        std::fs::write(dir.join("OC-45-B.OESU"), b"x").unwrap();
        std::fs::write(dir.join("ChartList.XML"), b"x").unwrap();

        let mut v = ChartFolderView {
            at: dir.display().to_string(),
            ..Default::default()
        };
        v.rescan();
        // Sub-folders are offered; dot-folders are noise on a plotter.
        assert_eq!(v.entries, vec!["Denmark".to_string()]);
        // Counted the way the catalogue counts — `.oesu`, either case, and
        // nothing else. The XML is not a chart.
        assert_eq!(v.cells, 2);
        assert!(v.status.is_empty());

        // A second pass must not touch the disk, so a file appearing behind
        // its back changes nothing until the folder is left and returned to.
        std::fs::write(dir.join("OC-45-C.oesu"), b"x").unwrap();
        v.rescan();
        assert_eq!(v.cells, 2, "the listing was re-read when it need not be");
        v.go(dir.display().to_string() + "/Denmark");
        v.rescan();
        assert_eq!(v.cells, 0);
        assert!(v.entries.is_empty());
    }

    /// A folder that is not there must say so rather than look empty: an
    /// unplugged memory stick and a stick full of holiday photographs are
    /// different problems and the user has to be able to tell them apart.
    #[test]
    fn an_unreadable_folder_says_so() {
        let mut v = ChartFolderView {
            at: "/no/such/folder/anywhere".into(),
            ..Default::default()
        };
        v.rescan();
        assert!(!v.status.is_empty(), "no complaint about a missing folder");
        assert_eq!(v.cells, 0);
    }
}

/// Weather-routing preferences, persisted.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct WeatherView {
    /// Forecast horizon requested from the source.
    pub hours: u32,
    /// A polar file of the user's own; empty means the built-in cruiser.
    pub polar_path: String,
    /// Fetch GFS waves and let sea state slow (and, over the limit, block)
    /// the boat.
    pub use_waves: bool,
    /// Fetch surface currents (Open-Meteo/SMOC) and let the water carry the
    /// boat.
    pub use_currents: bool,
    /// Let routes, sailed or motored, go through canals and locks.
    pub use_canals: bool,
    // Live state below.
    #[serde(skip)]
    pub busy: bool,
    #[serde(skip)]
    pub status: String,
    /// The passage just planned, until the crew has said what to do with
    /// it: follow it, look at it, or throw it away.
    #[serde(skip)]
    pub planned: Option<PlannedView>,
    /// A way under a cable of unknown height, offered beside the answer.
    #[serde(skip)]
    pub cable_way: Option<CableWayOffer>,
    /// The hours the plan was tried for, and which of them it shows.
    #[serde(skip)]
    pub departures: Vec<DepartureView>,
    #[serde(skip)]
    pub departure: usize,
    /// What the newest forecast says of the route being followed, when the
    /// crew should know.
    #[serde(skip)]
    pub reroute: Option<RerouteView>,
}

/// One departure on the plan's card.
#[derive(Debug, Clone, PartialEq)]
pub struct DepartureView {
    /// "Now: 7 h 30 min", "17:00: 6 h 10 min", "20:00: no".
    pub label: String,
    /// The arrival, the wind and the engine; or why it cannot be sailed.
    pub hint: String,
    pub possible: bool,
    /// Worth waiting for.
    pub best: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RerouteView {
    pub text: String,
    /// The better route, drawn beside the one being followed; none if there
    /// is no other way.
    pub route_id: Option<uuid::Uuid>,
}

/// The passage to plan again, this time under cables of unknown height.
#[derive(Debug, Clone, PartialEq)]
pub struct CableWayOffer {
    pub text: String,
    pub from: crate::geo::LatLon,
    pub to: crate::geo::LatLon,
    pub name: String,
    pub sail: bool,
}

/// A finished passage plan, as the card under the chart shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct PlannedView {
    pub route_id: uuid::Uuid,
    /// The answer: "Arrive Tue 16:40 · 4 h 50 min" for a plan on the
    /// weather, "12.3 NM" for the shortest safe route.
    pub headline: String,
    /// What to know before following it, the gravest first.
    pub warnings: Vec<String>,
    /// How long it is and how the weather models agree on it.
    pub about: String,
    /// The card shows everything there is to say and do.
    pub details: bool,
    /// The name in the card's field, to save the route under.
    pub name: String,
    /// The name it was planned under, which the field starts with.
    pub suggested: String,
}

impl PlannedView {
    /// How many of the warnings the card shows before its details are asked
    /// for: two, but every one written in capitals.
    pub fn first_warnings(&self) -> usize {
        self.warnings.iter().filter(|w| is_grave(w)).count().max(2).min(self.warnings.len())
    }

    /// The name the crew gave it, if they gave it one.
    pub fn given_name(&self) -> Option<String> {
        let name = self.name.trim();
        (!name.is_empty() && name != self.suggested).then(|| name.to_string())
    }
}

/// The planner writes in capitals what can sink the boat.
pub(crate) fn is_grave(warning: &str) -> bool {
    warning.chars().filter(|c| c.is_alphabetic()).take(4).all(char::is_uppercase)
}

/// "50 min", "4 h 50 min", "2 d 3 h": a passage's length as a crew says it.
pub fn duration_text(minutes: i64) -> String {
    let minutes = minutes.max(0);
    let (d, h, m) = (minutes / 1440, minutes % 1440 / 60, minutes % 60);
    if d > 0 {
        format!("{d} d {h} h")
    } else if h > 0 {
        format!("{h} h {m:02} min")
    } else {
        format!("{m} min")
    }
}

impl Default for WeatherView {
    fn default() -> Self {
        Self {
            hours: 48,
            polar_path: String::new(),
            use_waves: true,
            use_currents: true,
            use_canals: true,
            busy: false,
            status: String::new(),
            planned: None,
            cable_way: None,
            departures: Vec::new(),
            departure: 0,
            reroute: None,
        }
    }
}

/// The boat: who she is and what she needs under her and above her.
/// Persisted — a boat does not change between sessions. The draft and air
/// draft feed the routers' safety envelope; the polar found here feeds
/// their speed.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct BoatView {
    pub name: String,
    pub boat_type: String,
    pub loa_m: f64,
    pub beam_m: f64,
    pub draft_m: f64,
    pub air_draft_m: f64,
    /// Engine cruising speed, knots. Zero: not entered — open water is
    /// planned under sail only, and 4 kn is assumed in a calm or in narrow
    /// water with no room to tack.
    pub motor_kt: f64,
    /// The weather she is taken out in: the sail planner's limits.
    pub comfort: crate::nav::Comfort,
    /// How much of the polar's speed the crew sails, percent, by day and by
    /// night.
    pub polar_day_pct: f64,
    pub polar_night_pct: f64,
    /// What the last certificate filled in, to tell it from what was typed:
    /// class, length, beam and draft.
    pub certificate: (String, f64, f64, f64),
    // Live state below.
    #[serde(skip)]
    pub open: bool,
    #[serde(skip)]
    pub search: String,
    #[serde(skip)]
    pub country: String,
    #[serde(skip)]
    pub results: Vec<crate::nav::orc::OrcHit>,
    #[serde(skip)]
    pub busy: bool,
    #[serde(skip)]
    pub status: String,
}

impl Default for BoatView {
    fn default() -> Self {
        Self {
            name: String::new(),
            boat_type: String::new(),
            loa_m: 0.0,
            beam_m: 0.0,
            draft_m: 0.0,
            air_draft_m: 0.0,
            motor_kt: 0.0,
            comfort: Default::default(),
            polar_day_pct: crate::nav::CREW_POLAR.0 * 100.0,
            polar_night_pct: crate::nav::CREW_POLAR.1 * 100.0,
            certificate: Default::default(),
            open: false,
            search: String::new(),
            country: "DEN".into(),
            results: Vec::new(),
            busy: false,
            status: String::new(),
        }
    }
}

impl BoatView {
    /// Take the boat's class and sizes from an ORC certificate, wherever
    /// nothing was typed. What an earlier certificate filled in was not
    /// typed, and belongs to another boat.
    pub fn fill_from_certificate(&mut self, class: &str, loa_m: f64, beam_m: f64, draft_m: f64) {
        let last = std::mem::replace(&mut self.certificate, (class.into(), loa_m, beam_m, draft_m));
        if self.boat_type.trim().is_empty() || self.boat_type == last.0 {
            self.boat_type = class.into();
        }
        for (own, was, new) in [
            (&mut self.loa_m, last.1, loa_m),
            (&mut self.beam_m, last.2, beam_m),
            (&mut self.draft_m, last.3, draft_m),
        ] {
            if *own == 0.0 || *own == was {
                *own = new;
            }
        }
    }
}

#[cfg(test)]
mod boat_tests {
    use super::BoatView;

    /// One boat's certificate and then another's: the second replaces what
    /// the first filled in, the draft above all, and never what was typed.
    #[test]
    fn a_certificate_replaces_the_one_before_and_nothing_typed() {
        let mut b = BoatView { beam_m: 3.3, ..Default::default() };
        b.fill_from_certificate("First 31.7", 9.6, 3.2, 1.9);
        assert_eq!((b.boat_type.as_str(), b.loa_m, b.beam_m, b.draft_m), ("First 31.7", 9.6, 3.3, 1.9));
        b.fill_from_certificate("Swan 45", 13.8, 3.9, 2.8);
        assert_eq!((b.boat_type.as_str(), b.loa_m, b.beam_m, b.draft_m), ("Swan 45", 13.8, 3.3, 2.8));
    }
}

/// The wind *field* — the barbs on the water — and the fetch behind it.
///
/// Runtime only: the field belongs to a forecast and an area, and a plotter
/// that silently redisplayed yesterday's wind at boot would be worse than one
/// that asks.
///
/// Which hour the barbs show is deliberately *not* here. That is the weather
/// sheet's cursor, so the barbs and the sheet cannot disagree about the time.
#[derive(Default)]
pub struct WindView {
    /// Drawing the field over the chart as barbs.
    pub show: bool,
    /// Drawing it as a wash of colour as well — the two read the same
    /// forecast and are independently useful, so they are separate switches.
    pub fill: bool,
    /// Valid times of the loaded steps; empty until one is loaded.
    pub steps: Vec<i64>,
    pub source: String,
    pub busy: bool,
    /// The last fetch failed, and `status` says why.
    pub failed: bool,
    pub status: String,
}

/// Which planner field the next chart tap should fill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanPickTarget {
    From,
    To,
}

/// The passage being planned. Runtime only: half-typed coordinates are not
/// worth persisting.
#[derive(Default)]
pub struct PlanView {
    /// Departure, "lat, lon". Empty means the boat's own position.
    pub from: String,
    /// Destination, "lat, lon".
    pub to: String,
    /// Armed pin: the next chart tap fills this field instead of running
    /// the object query. One tap, then it disarms itself.
    pub picking: Option<PlanPickTarget>,
    /// When to leave, if not now.
    pub leave: Option<chrono::DateTime<chrono::Local>>,
}

impl PlanView {
    /// The hour to leave, if that is not now. One gone by is forgotten.
    pub fn leaving(&mut self, now: chrono::DateTime<chrono::Utc>) -> Option<chrono::DateTime<chrono::Utc>> {
        self.leave = self.leave.filter(|t| *t > now);
        self.leave.map(|t| t.to_utc())
    }
}

/// Eight in the morning of a day to come, or the next whole hour of today.
pub fn hour_to_leave<Tz: chrono::TimeZone>(now: chrono::DateTime<Tz>, days_on: u64) -> Option<chrono::DateTime<Tz>> {
    use chrono::{DurationRound, TimeDelta};
    if days_on == 0 {
        return (now + TimeDelta::hours(1)).duration_trunc(TimeDelta::hours(1)).ok();
    }
    let morning = (now.date_naive() + chrono::Days::new(days_on)).and_hms_opt(8, 0, 0)?;
    now.timezone().from_local_datetime(&morning).earliest()
}

/// A place the search found.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaceRow {
    pub name: String,
    /// What it is and how far: "Built-up area · 12.3 NM from the boat".
    pub about: String,
    pub at: crate::geo::LatLon,
}

/// The Where to? window: a place by its name on the charts, or its position.
#[derive(Default)]
pub struct SearchView {
    pub open: bool,
    /// The keys go to its field, once.
    pub focus: bool,
    pub query: String,
    /// The charts' names have been read, or are being.
    pub started: bool,
    /// How many charts have been read of how many, until all are.
    pub reading: Option<(usize, usize)>,
    /// Why the charts could not be read.
    pub status: String,
    pub results: Vec<PlaceRow>,
}

impl SearchView {
    /// Its button in the bar: a new question each time.
    pub fn toggle(&mut self) {
        self.open = !self.open;
        self.focus = self.open;
        self.query.clear();
        self.results.clear();
    }
}

/// The routes window and the state of following.
#[derive(Default)]
pub struct RoutesView {
    pub open: bool,
    pub rows: Vec<super::ui_routes::RouteRow>,
    /// The route being followed, if any.
    pub active: Option<uuid::Uuid>,
    /// Routes drawn on the chart.
    pub visible: std::collections::HashSet<uuid::Uuid>,
    /// This frame's guidance, for the strip.
    pub guidance: Option<crate::nav::Guidance>,
    /// Why a route being followed has no guidance right now. The strip says
    /// so rather than vanishing, which read as "following is off".
    pub guidance_waiting: Option<String>,
    /// The route followed came from a forecast, and can be held against a
    /// newer one.
    pub weather_routed: bool,
    pub status: String,
    /// The route open in the editor. While one is open its waypoints are
    /// listed and a chart tap appends to it.
    pub editing: Option<uuid::Uuid>,
    /// What Undo would take back, in words — "Moved WP 3" — while there is
    /// an edit to the route being drawn that can be.
    pub undo: Option<String>,
    /// The waypoint of the route being drawn that was tapped last, by its
    /// place in the route: the one the strip offers to rename or remove.
    pub selected: Option<usize>,
    /// A publish or fetch is on the wire. Their buttons wait for it rather
    /// than inviting a second click that would send the same PUT twice.
    pub net_busy: bool,
}

/// A quarter of a nautical mile, and twelve minutes: tight enough not to cry
/// wolf, loose enough to leave time to act. Defaults, not rules.
fn default_cpa_nm() -> f32 { 0.25 }
fn default_tcpa_min() -> f32 { 12.0 }
fn default_true() -> bool { true }

/// Where the instrument strip sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum BarPosition {
    Top,
    /// The default. A chart plotter is looked at from above and in front, and
    /// the helm's own hand covers the bottom of a bracket-mounted screen far
    /// less often than it covers the top.
    #[default]
    Bottom,
    /// Down a side, for a wide screen: the chart loses width, which a
    /// landscape display has to spare, instead of height, which it has not.
    Left,
    Right,
    Hidden,
}

/// Day, dusk or night: the S-52 colour tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum Palette {
    #[default]
    Day,
    Dusk,
    Night,
}

impl Palette {
    /// The next one as the light goes: day, dusk, night, and round to day.
    pub fn next(self) -> Self {
        match self {
            Palette::Day => Palette::Dusk,
            Palette::Dusk => Palette::Night,
            Palette::Night => Palette::Day,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Palette::Day => "Day",
            Palette::Dusk => "Dusk",
            Palette::Night => "Night",
        }
    }

    /// The colour table's name in chartsymbols.xml.
    pub fn table(self) -> &'static str {
        match self {
            Palette::Day => "DAY_BRIGHT",
            Palette::Dusk => "DUSK",
            Palette::Night => "NIGHT",
        }
    }
}

/// How much of the chart to show, as ECDIS names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum ChartDetail {
    /// Display base: coastline, dangers, the safety contour. Never less.
    Base,
    Standard,
    /// Everything the chart carries.
    #[default]
    All,
}

/// How the chart itself is drawn: the palette, and the mariner's settings
/// that decide which water reads as safe.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct DisplayView {
    #[serde(skip)]
    pub open: bool,
    /// A phone's "More" list is showing.
    #[serde(skip)]
    pub more_open: bool,
    pub palette: Palette,
    pub detail: ChartDetail,
    /// Safety depth = the boat's draft + `clearance_m`, and the safety
    /// contour follows it. Off, the two manual values below are used.
    pub depth_from_draft: bool,
    pub clearance_m: f32,
    pub safety_depth_m: f32,
    pub safety_contour_m: f32,
    pub shallow_contour_m: f32,
    pub deep_contour_m: f32,
    pub show_text: bool,
    /// The names of buoys and beacons beside them. Off to start with, as on
    /// OpenCPN's chart: in a buoyed channel they bury the chart, and a tap
    /// on a buoy tells its name.
    pub show_buoy_names: bool,
    pub show_soundings: bool,
    /// Draw free charts by the IHO's S-101 rules, to compare.
    pub s101: bool,
    /// Which way up the chart is drawn.
    pub chart_up: ChartUp,
    /// How opaque the weather colour wash is, 0..1. Enough to read the
    /// colour at a glance, not so much that it hides a rock: where that line
    /// falls depends on the screen and the light, so it is the user's.
    pub weather_opacity: f32,
    /// How big the interface is drawn.
    pub size: UiSize,
}

/// How big the interface is drawn: its text and everything tapped.
///
/// The right size depends on the screen and how far away the crew stands
/// from it, which only they know: the same 1920 × 1080 picture is a 24-inch
/// monitor at the chart table or a 10-inch panel at the helm, and a button
/// that is a fingertip across on one is under four millimetres on the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum UiSize {
    Small,
    #[default]
    Medium,
    Large,
    Larger,
}

impl UiSize {
    pub const ALL: [UiSize; 4] = [UiSize::Small, UiSize::Medium, UiSize::Large, UiSize::Larger];

    /// What the interface is scaled by. Medium is 1: buttons 44 points
    /// high, the size a finger needs on a screen at arm's length.
    pub fn factor(self) -> f32 {
        match self {
            UiSize::Small => 0.8,
            UiSize::Medium => 1.0,
            UiSize::Large => 1.25,
            UiSize::Larger => 1.5,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            UiSize::Small => "Small",
            UiSize::Medium => "Medium",
            UiSize::Large => "Large",
            UiSize::Larger => "Larger",
        }
    }
}

/// A number with a button either side of it: tap − or + to step it, or tap
/// the number to type one. Answers whether it changed.
///
/// A bare number field is set by dragging across it, which is a mouse's
/// gesture: a finger on a moving boat lands on a value by luck.
pub fn stepper(
    ui: &mut egui::Ui,
    value: &mut f64,
    step: f64,
    range: std::ops::RangeInclusive<f64>,
    decimals: usize,
    suffix: &str,
) -> bool {
    number(ui, value, step, range, decimals, suffix, None)
}

/// As [`stepper`], for a number that may not have been given: zero reads
/// "not set", and the first press goes to `first` rather than up from zero.
pub fn stepper_unset(
    ui: &mut egui::Ui,
    value: &mut f64,
    step: f64,
    range: std::ops::RangeInclusive<f64>,
    decimals: usize,
    suffix: &str,
    first: f64,
) -> bool {
    number(ui, value, step, range, decimals, suffix, Some(first))
}

fn number(
    ui: &mut egui::Ui,
    value: &mut f64,
    step: f64,
    range: std::ops::RangeInclusive<f64>,
    decimals: usize,
    suffix: &str,
    first: Option<f64>,
) -> bool {
    let before = *value;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        let (lo, hi) = (*range.start(), *range.end());
        let side = ui.spacing().interact_size.y;
        if ui.add_sized([side, side], egui::Button::new("−")).clicked() {
            *value = step_value(*value, -step, lo, hi);
        }
        let unset = first.filter(|_| *value == 0.0);
        let field = egui::DragValue::new(value).speed(0.0).range(lo..=hi).custom_parser(typed_number);
        let was_set = unset.is_none();
        ui.add(match unset {
            Some(_) => field.custom_formatter(|_, _| "not set".into()),
            None => field.fixed_decimals(decimals).suffix(suffix),
        });
        // Looked at and left, it is what it was, not what it was shown as.
        if was_set && (*value - before).abs() <= 0.5 * 10f64.powi(-(decimals as i32)) {
            *value = before;
        }
        if ui.add_sized([side, side], egui::Button::new("+")).clicked() {
            *value = unset.unwrap_or_else(|| step_value(*value, step, lo, hi));
        }
    });
    *value != before
}

/// A number as people type one: half of them write 2,1 for 2.1, and egui
/// would take that for 2, the last thing it could read on the way.
fn typed_number(text: &str) -> Option<f64> {
    let text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let text = text.trim_end_matches(|c: char| c.is_alphabetic() || c == '%' || c == '°');
    text.replace(',', ".").replace('−', "-").parse().ok()
}

/// As [`stepper`], for the settings kept as `f32`.
pub fn stepper_f32(
    ui: &mut egui::Ui,
    value: &mut f32,
    step: f32,
    range: std::ops::RangeInclusive<f32>,
    decimals: usize,
    suffix: &str,
) -> bool {
    let mut v = *value as f64;
    let changed = stepper(
        ui,
        &mut v,
        step as f64,
        (*range.start() as f64)..=(*range.end() as f64),
        decimals,
        suffix,
    );
    if changed {
        *value = v as f32;
    }
    changed
}

/// One step from `value`, landing on a whole number of steps and inside
/// the limits: from 2.04 a step of 0.1 up is 2.1, not 2.14, so a value
/// typed in by hand comes back onto the grid at the first press.
fn step_value(value: f64, step: f64, lo: f64, hi: f64) -> f64 {
    if step == 0.0 {
        return value.clamp(lo, hi);
    }
    let n = value / step.abs();
    let next = if step > 0.0 { (n + 1e-9).floor() + 1.0 } else { (n - 1e-9).ceil() - 1.0 };
    (next * step.abs()).clamp(lo, hi)
}

/// Which way up the chart is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum ChartUp {
    /// North at the top: the chart as printed.
    #[default]
    North,
    /// The boat's heading at the top (her course over ground when no heading
    /// is received), so what is ahead of the bow is up the screen.
    Head,
    /// Wherever two fingers left it. Not a choice anyone makes from a menu,
    /// only the state a twist leaves behind.
    Free,
}

impl ChartUp {
    /// What the button does next: north-up and head-up take turns, and a
    /// chart twisted by hand goes back to north-up.
    pub fn next(self) -> Self {
        match self {
            ChartUp::North => ChartUp::Head,
            ChartUp::Head | ChartUp::Free => ChartUp::North,
        }
    }
}

impl Default for DisplayView {
    fn default() -> Self {
        let m = crate::s52::MarinerSettings::default();
        Self {
            open: false,
            more_open: false,
            palette: Palette::Day,
            detail: ChartDetail::All,
            depth_from_draft: true,
            // Half a metre under the keel: a common minimum for coastal
            // pilotage. Raise it for a swell.
            clearance_m: 0.5,
            safety_depth_m: m.safety_depth,
            safety_contour_m: m.safety_contour,
            shallow_contour_m: m.shallow_contour,
            deep_contour_m: m.deep_contour,
            show_text: m.show_text,
            show_buoy_names: false,
            show_soundings: m.show_soundings,
            s101: m.s101,
            chart_up: ChartUp::North,
            weather_opacity: DEFAULT_WEATHER_OPACITY,
            size: UiSize::Medium,
        }
    }
}

/// The wash's opacity out of the box. It was a fixed 38 % with pale colours,
/// which read as a stain; strong colours at a little over half let a depth
/// contour and a buoy still read straight through.
pub const DEFAULT_WEATHER_OPACITY: f32 = 0.55;

impl DisplayView {
    /// Apply these choices to `base`. A setting pinned by a `MANX_*`
    /// variable is left alone, so a capture or a conformance run stays
    /// reproducible whatever the user last chose. `draft_m` is the boat's;
    /// zero means unknown, and then the manual depths are used.
    pub fn apply(&self, base: &crate::s52::MarinerSettings, draft_m: f64) -> crate::s52::MarinerSettings {
        self.apply_unless_pinned(base, draft_m, |k| std::env::var(k).is_ok())
    }

    /// [`Self::apply`] with the question "is this setting pinned?" asked of
    /// `pinned` rather than of the process environment — so a test answers
    /// it, and not whatever happens to be exported in the shell running it.
    fn apply_unless_pinned(
        &self,
        base: &crate::s52::MarinerSettings,
        draft_m: f64,
        pinned: impl Fn(&str) -> bool,
    ) -> crate::s52::MarinerSettings {
        let mut s = base.clone();
        if !pinned("MANX_DISPLAY_CAT") {
            (s.show_standard, s.show_other) = match self.detail {
                ChartDetail::Base => (false, false),
                ChartDetail::Standard => (true, false),
                ChartDetail::All => (true, true),
            };
        }
        let (depth, contour) = if self.depth_from_draft && draft_m > 0.0 {
            // The chart then selects the next contour it actually has at or
            // below this depth as the safety contour.
            let d = draft_m as f32 + self.clearance_m.max(0.0);
            (d, d)
        } else {
            (self.safety_depth_m, self.safety_contour_m)
        };
        if !pinned("MANX_SAFETY_DEPTH") {
            s.safety_depth = depth;
        }
        if !pinned("MANX_SAFETY_CONTOUR") {
            s.safety_contour = contour;
        }
        if !pinned("MANX_SHALLOW_CONTOUR") {
            s.shallow_contour = self.shallow_contour_m;
        }
        if !pinned("MANX_DEEP_CONTOUR") {
            s.deep_contour = self.deep_contour_m;
        }
        // S-52's order: shallow <= safety <= deep, and a safety contour no
        // shallower than the safety depth — or the shading calls water safe
        // that the soundings call dangerous.
        s.safety_contour = s.safety_contour.max(s.safety_depth);
        s.shallow_contour = s.shallow_contour.min(s.safety_contour);
        s.deep_contour = s.deep_contour.max(s.safety_contour);
        s.show_text = self.show_text;
        s.show_buoy_names = self.show_buoy_names;
        s.show_soundings = self.show_soundings;
        if !pinned("MANX_S101") {
            s.s101 = self.s101;
        }
        s.today = s.s101.then(|| crate::iho::today(chrono::Local::now())).flatten();
        s
    }
}

/// One page of the instrument strip: a name and its tiles, in order.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct InstrumentPage {
    pub name: String,
    pub tiles: Vec<String>,
}

impl InstrumentPage {
    /// The page a route is followed on. Four tiles, as the first page has,
    /// so that it fits a narrow screen; the other route tiles are a tap away
    /// in the settings window.
    pub fn route() -> Self {
        Self {
            name: "Route".into(),
            tiles: [
                "manx.route.wpDistance",
                "manx.route.wpTime",
                "manx.route.destDistance",
                "manx.route.destEta",
            ]
            .map(String::from)
            .to_vec(),
        }
    }
}

/// The instrument strip and the connection behind it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct InstrumentView {
    /// What the user typed, not the normalised stream URL — so the settings
    /// window shows it back exactly as they wrote it.
    pub url: String,
    pub position: BarPosition,
    /// The bar's pages, swiped between; each lists its tiles in order.
    #[serde(default)]
    pub pages: Vec<InstrumentPage>,
    /// The page showing, and the one the settings window edits.
    #[serde(default)]
    pub page: usize,
    /// The one list of tiles an older build saved, before there were pages.
    /// Read so that layout survives the change; never written.
    #[serde(default, rename = "tiles", skip_serializing)]
    legacy_tiles: Vec<String>,
    pub units: crate::signalk::UnitPrefs,
    /// Follow the boat: recentre the chart as the position moves.
    pub follow: bool,
    /// When a target counts as dangerous. Every ECDIS makes these settings,
    /// because the right answer depends on the water: a quarter-mile CPA is
    /// prudent offshore and unusable in a busy strait, where every ferry would
    /// trip it and the warning would stop meaning anything.
    #[serde(default = "default_cpa_nm")]
    pub cpa_alarm_nm: f32,
    #[serde(default = "default_tcpa_min")]
    pub tcpa_alarm_min: f32,
    /// Show AIS traffic at all.
    #[serde(default = "default_true")]
    pub show_ais: bool,

    // Everything below is live state, not preference.
    #[serde(skip)]
    pub open: bool,
    #[serde(skip)]
    pub status: String,
    #[serde(skip)]
    pub connected: bool,
    /// A connection is wanted: connecting, connected, or waiting to retry.
    /// What decides whether the button offers Connect or Stop — a server that
    /// keeps refusing must still be stoppable.
    #[serde(skip)]
    pub active: bool,
    /// Paths the server has actually sent, for the picker.
    #[serde(skip)]
    pub available: Vec<String>,
}

impl Default for InstrumentView {
    fn default() -> Self {
        Self {
            url: String::new(),
            position: BarPosition::default(),
            pages: vec![
                InstrumentPage {
                    name: "Main".into(),
                    tiles: crate::signalk::catalog::DEFAULT_BAR
                        .iter()
                        .map(|s| s.to_string())
                        .collect(),
                },
                InstrumentPage::route(),
            ],
            page: 0,
            legacy_tiles: Vec::new(),
            units: Default::default(),
            follow: true,
            cpa_alarm_nm: default_cpa_nm(),
            tcpa_alarm_min: default_tcpa_min(),
            show_ais: true,
            open: false,
            status: "Not connected".into(),
            connected: false,
            active: false,
            available: Vec::new(),
        }
    }
}

impl InstrumentView {
    /// Bring settings saved by an older build up to date: renamed tile ids,
    /// and a single list of tiles becoming the first page, with the route
    /// page after it.
    pub fn upgraded(mut self) -> Self {
        if self.pages.is_empty() {
            self.pages = vec![
                InstrumentPage {
                    name: "Main".into(),
                    tiles: std::mem::take(&mut self.legacy_tiles),
                },
                InstrumentPage::route(),
            ];
        }
        for page in &mut self.pages {
            page.tiles = std::mem::take(&mut page.tiles)
                .into_iter()
                .map(crate::signalk::catalog::current_tile)
                .collect();
        }
        self.page = self.page.min(self.pages.len() - 1);
        self
    }

    /// The tiles of the page showing.
    pub fn tiles(&self) -> &[String] {
        self.pages.get(self.page).map_or(&[], |p| &p.tiles)
    }
}

/// A download awaiting the user's word: the first one to this machine
/// spends a licence slot, which cannot be taken back.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingDownload {
    pub chart_id: String,
    pub chart_name: String,
    /// Why, in words.
    pub because: String,
    /// The download claims a new licence slot for this machine.
    pub new_slot: bool,
    /// Said above everything else when a slot will be spent.
    pub slot_note: Option<String>,
    /// On Android, the user has ticked that the slot is for Manx alone.
    pub understood: bool,
    /// The user has ticked that they accept o-charts' licence agreement.
    pub accepted: bool,
}

/// The o-charts licence agreement on screen.
#[derive(Default)]
pub struct EulaView {
    /// An agreement that must be accepted before its charts are used.
    /// Nothing else can be used while it is up.
    pub gate: Option<crate::shop::eula::Pending>,
    /// An agreement opened to be read: the chart set's name and the text.
    pub reading: Option<(String, String)>,
}

/// What the shop panel is showing.
///
/// Lives here because egui needs somewhere to keep the text a user is typing;
/// the renderer fills in the rest as the worker answers.
#[derive(Default)]
pub struct ShopView {
    /// The o-charts licence agreement: waiting to be accepted, or open to
    /// be read.
    pub eula: EulaView,
    pub open: bool,
    pub email: String,
    /// Kept only for as long as it takes to send. Never written to disk.
    pub password: String,
    /// "Remember me": keep the session key — not the password — on this
    /// device, and sign in with it next time.
    pub remember: bool,
    pub status: String,
    pub busy: bool,
    pub signed_in: bool,
    pub system_name: Option<String>,
    /// Why the shop could not say whether it knows this machine.
    pub machine_unknown: Option<String>,
    pub systems: Vec<String>,
    pub charts: Vec<crate::shop::types::Chart>,
    /// Editions already installed, by chart id.
    pub installed: std::collections::HashMap<String, crate::shop::types::Edition>,
    /// A name being typed for this machine.
    pub new_system_name: String,
    /// What the shop said about the last download request, per chart id.
    pub grants: std::collections::HashMap<String, String>,
    /// A download the user has not yet confirmed.
    pub pending: Option<PendingDownload>,
    /// The step the user went back (or forward) to; `None` follows progress.
    pub step: Option<u8>,
    /// A standing problem with this machine — no chart licence found — kept
    /// apart from `status`, which every worker event overwrites. Set as a
    /// status, it was gone before anyone could read it.
    pub warning: String,
}

/// What the UI is allowed to see.
pub struct UiState<'a> {
    /// Objects under the last tap, if the bubble is open.
    pub picked: Option<&'a [crate::pick::PickedObject]>,
    /// A chart at the tap could not be read.
    pub pick_unread: bool,
    /// No chart is loaded: the chart area says so and offers the way to
    /// get some.
    pub no_charts: bool,
    /// How the chart is being looked at.
    pub view: super::chart_view::ChartView,
    /// The picked position itself: latitude, longitude.
    pub pick_geo: Option<[f64; 2]>,
    /// From the boat to the picked position — metres and degrees true —
    /// while the boat has a fresh fix.
    pub pick_from_boat: Option<(f64, f64)>,
    /// Its name, when it was looked up by name.
    pub pick_name: Option<&'a str>,
    /// The note that was tapped, of `notes`.
    pub pick_note: Option<uuid::Uuid>,
    /// The notes on the chart.
    pub notes: Vec<super::ui_notes::NoteView>,
    /// Which query the bubble answers. Each one gets its own window, so a
    /// new tap opens beside itself rather than where the first one did.
    pub pick_id: u64,
    /// The boat.
    pub own_ship: Option<super::ui_ownship::OwnShip>,
    /// The AIS traffic, likewise, with its closest approaches already worked
    /// out on the ellipsoid.
    pub ais: Vec<super::ui_ais::AisTarget>,
    /// Visible routes.
    pub routes: Vec<super::ui_routes::RouteDisplay>,
    /// The wind field, projected onto the screen grid.
    pub wind: Vec<super::ui_wind::WindBarb>,
    /// The wind as a colour wash, under everything.
    pub wind_fill: super::ui_wind::WindFill,
    /// The surface current, likewise.
    pub current: Vec<super::ui_weather::CurrentArrow>,
    /// Raised alarms, man overboard first.
    pub alarms: Vec<super::ui_safety::AlarmLine>,
    pub mob: Option<super::ui_safety::MobView>,
    pub anchor: Option<super::ui_safety::AnchorView>,
    /// Today's track, as the logbook records it.
    pub track: Vec<Vec<crate::geo::LatLon>>,
    /// The logbook day open in its window, when it is shown on the chart,
    /// and its notes that have a position.
    pub log_track: Vec<Vec<crate::geo::LatLon>>,
    pub log_notes: Vec<(crate::geo::LatLon, String)>,
    /// Depth under the boat now, if the sounder is heard.
    pub depth: Option<crate::nav::alarms::Depth>,
    /// The alarm cannot be heard on this device.
    pub sound_fails: bool,
    /// The logbook window's rows, when it is open.
    pub logbook: super::ui_logbook::LogbookState,
}

#[cfg(test)]
impl UiState<'_> {
    /// A chart with nothing on it.
    pub fn empty(view: super::chart_view::ChartView) -> Self {
        Self {
            picked: None,
            pick_unread: false,
            no_charts: false,
            view,
            pick_geo: None,
            pick_from_boat: None,
            pick_name: None,
            pick_note: None,
            notes: Vec::new(),
            pick_id: 0,
            own_ship: None,
            ais: Vec::new(),
            routes: Vec::new(),
            wind: Vec::new(),
            wind_fill: Default::default(),
            current: Vec::new(),
            alarms: Vec::new(),
            mob: None,
            anchor: None,
            track: Vec::new(),
            log_track: Vec::new(),
            log_notes: Vec::new(),
            depth: None,
            sound_fails: false,
            logbook: Default::default(),
        }
    }
}

/// Everything the windows show that is not drawn on the chart, and what the
/// user has set or typed in them. Plain data: the application fills it in,
/// the windows change it.
#[derive(Default)]
pub struct Views {
    /// The chart shop panel's own state.
    pub shop: ShopView,
    /// Which folder the charts came from, and the browser for changing it.
    pub charts: ChartFolderView,
    /// The instrument strip and its Signal K connection.
    pub instruments: InstrumentView,
    /// The routes window and following state.
    pub routes: RoutesView,
    /// Weather-routing preferences.
    pub weather: WeatherView,
    /// The menu bar's passage planner.
    pub plan: PlanView,
    pub search: SearchView,
    /// The note being written on the card of a tap.
    pub note: Option<super::ui_notes::NoteDraft>,
    /// The boat's specs and polar.
    pub boat: BoatView,
    /// The wind field over the chart.
    pub wind: WindView,
    /// The weather sheet: the time axis, the lanes, and the cursor that every
    /// other weather display on screen reads.
    pub sheet: super::ui_weather::SheetView,
    pub display: DisplayView,
    pub free: FreeChartsView,
    /// The notice, alarms, man overboard and anchor watch.
    pub safety: super::ui_safety::SafetyView,
    pub logbook: super::ui_logbook::LogView,
}

pub struct Ui {
    ctx: egui::Context,
    state: egui_winit::State,
    renderer: egui_wgpu::Renderer,
    /// Collected during a frame, drained by the caller.
    actions: Vec<UiAction>,
    /// egui asked to be drawn again, and how soon.
    repaint_after: Option<std::time::Duration>,
    /// What the panels left for the chart, last frame.
    chart_area: Option<egui::Rect>,
}

fn open_menu_id() -> egui::Id {
    egui::Id::new("open-menu")
}

/// A menu's button drawn: `open` says whether its menu is.
pub(super) fn menu_drawn<R>(ctx: &egui::Context, menu: egui::InnerResponse<Option<R>>) {
    if menu.inner.is_some() {
        let pass = ctx.cumulative_pass_nr();
        ctx.data_mut(|d| d.insert_temp(open_menu_id(), pass));
    }
}

/// Whether a menu or a drop-down list was open in the frame on the screen.
fn menu_is_open(ctx: &egui::Context) -> bool {
    let last = ctx.data(|d| d.get_temp::<u64>(open_menu_id()));
    ctx.memory(|m| m.any_popup_open()) || last.is_some_and(|pass| pass + 1 >= ctx.cumulative_pass_nr())
}

impl Ui {
    pub fn new(
        device: &wgpu::Device,
        window: &winit::window::Window,
        surface_format: wgpu::TextureFormat,
    ) -> Self {
        let ctx = egui::Context::default();
        style(&ctx);
        let state = egui_winit::State::new(
            ctx.clone(),
            egui::ViewportId::ROOT,
            window,
            Some(window.scale_factor() as f32),
            None,
            None,
        );
        // No depth and no multisampling: this pass renders over the resolved
        // image, and egui antialiases its own geometry.
        let renderer = egui_wgpu::Renderer::new(device, surface_format, None, 1, false);
        Self {
            ctx,
            state,
            renderer,
            actions: Vec::new(),
            repaint_after: None,
            chart_area: None,
        }
    }

    /// Does egui still have work to finish?
    ///
    /// It animates — a window fades in, a hover highlight grows — and it
    /// reports how soon it wants the next frame. Manx only redraws on
    /// demand, so ignoring this froze every animation part-way: a panel that
    /// had faded to a third of its opacity simply stayed there, looking like a
    /// rendering fault rather than an unfinished fade.
    pub fn wants_repaint(&self) -> bool {
        matches!(self.repaint_after, Some(d) if d < std::time::Duration::from_millis(100))
    }

    /// Offer an event to the UI.
    ///
    /// Both halves of the answer matter. `consumed` is not enough on its own: a
    /// *press* is essentially never consumed, because egui decides consumption
    /// from `wants_pointer_input`, which is false the moment a button goes
    /// down and only becomes true once a frame has run with that press. Use
    /// [`covers`](Self::covers) to gate a press, and
    /// `repaint` to keep the state that answer depends on current.
    pub fn on_window_event(
        &mut self,
        window: &winit::window::Window,
        event: &winit::event::WindowEvent,
    ) -> egui_winit::EventResponse {
        // winit's Android backend leaves a key's `text` empty, and egui types
        // only from `text`: the soft keyboard's letters would reach no field.
        // The character is in the logical key, so it is copied across.
        #[cfg(target_os = "android")]
        if let winit::event::WindowEvent::KeyboardInput { event: key, .. } = event {
            if let (None, winit::keyboard::Key::Character(c)) = (&key.text, &key.logical_key) {
                let mut typed = event.clone();
                if let winit::event::WindowEvent::KeyboardInput { event: key, .. } = &mut typed {
                    key.text = Some(c.clone());
                }
                return self.state.on_window_event(window, &typed);
            }
        }
        self.state.on_window_event(window, event)
    }

    /// Follow the chart's palette: a light interface over the Day chart, a dark
    /// one over Dusk and Night. A bright panel at night ruins night vision,
    /// which is the whole point of the dark palettes.
    /// Re-dress the interface for an S-52 palette.
    pub fn set_palette(&mut self, palette: super::theme::Palette) {
        super::theme::set(palette);
        style(&self.ctx);
    }

    fn covers_point(&self, pos: egui::Pos2) -> bool {
        self.ctx
            .layer_id_at(pos)
            .is_some_and(|layer| layer_is_interface(layer, self.ctx.available_rect().contains(pos)))
    }

    /// Whether a physical-pixel position is under the interface: a window
    /// or area, or one of the panels round the edge. The same test egui's
    /// `is_pointer_over_area` makes, for a position rather than the pointer.
    ///
    /// With a menu open the whole screen is: the tap beside it closes it,
    /// and is not also a tap on the chart.
    pub fn covers(&self, x: f32, y: f32) -> bool {
        if menu_is_open(&self.ctx) {
            return true;
        }
        let ppp = self.ctx.pixels_per_point().max(0.01);
        self.covers_point(egui::pos2(x / ppp, y / ppp))
    }

    /// The chart still showing between the panels, in logical points.
    ///
    /// The menu bar, the instrument strip and the weather sheet are all panels
    /// laid over the chart, and anything drawn under one of them is drawn for
    /// nobody. With the sheet open that is better than a third of the window,
    /// and the wind field is expensive enough per barb to be worth not
    /// drawing. It is last frame's rectangle — egui only knows what the panels
    /// took once they have run — which matters for exactly one frame after the
    /// sheet opens or the window resizes.
    pub fn chart_area(&self) -> egui::Rect {
        self.ctx.available_rect()
    }

    /// Build a frame, draw it over `view`, and return what the user asked for.
    #[allow(clippy::too_many_arguments)]
    pub fn run(
        &mut self,
        window: &winit::window::Window,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        size: [u32; 2],
        state: UiState<'_>,
        views: &mut Views,
        fleet: &crate::signalk::Fleet,
    ) -> Vec<UiAction> {
        self.actions.clear();
        let mut input = self.state.take_egui_input(window);
        // The whole surface, which on iOS is more than egui-winit reports.
        self.ctx.set_zoom_factor(views.display.size.factor());
        let ppp = egui_winit::pixels_per_point(&self.ctx, window).max(0.01);
        input.screen_rect = Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(size[0] as f32, size[1] as f32) / ppp,
        ));
        let edges = Edges::of(window, ppp);
        let actions = &mut self.actions;
        let mut chart_area = egui::Rect::NOTHING;
        let output = self.ctx.run(input, |ctx| {
            edges.reserve(ctx);
            super::ui_panels::build(
                ctx, &state, views, fleet, actions,
            );
            edges.paint(ctx);
            // Read inside the pass: afterwards egui no longer knows it.
            chart_area = ctx.available_rect();
        });
        #[cfg(target_os = "android")]
        android_keyboard(output.platform_output.ime.is_some());
        self.state
            .handle_platform_output(window, output.platform_output);
        self.repaint_after = output
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map(|v| v.repaint_delay);
        // A docked card is laid out at the height it had the frame before:
        // the first frame of a new one is a single row, and it only gets
        // its real height on the next. egui asks for no second frame, and
        // Manx draws on demand, so the tap card opened with its position
        // and its buttons cut off — until a mouse moved. A finger does not
        // hover. So: while the chart area the panels leave is still
        // changing, draw again.
        if self.chart_area != Some(chart_area) {
            self.chart_area = Some(chart_area);
            self.repaint_after = Some(std::time::Duration::ZERO);
        }

        let jobs = self
            .ctx
            .tessellate(output.shapes, output.pixels_per_point);
        for (id, delta) in &output.textures_delta.set {
            self.renderer.update_texture(device, queue, *id, delta);
        }
        let desc = ScreenDescriptor {
            size_in_pixels: size,
            pixels_per_point: output.pixels_per_point,
        };
        self.renderer
            .update_buffers(device, queue, encoder, &jobs, &desc);

        {
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("egui"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        // Load, not Clear: the chart is already there.
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            self.renderer
                .render(&mut pass.forget_lifetime(), &jobs, &desc);
        }

        for id in &output.textures_delta.free {
            self.renderer.free_texture(id);
        }
        std::mem::take(&mut self.actions)
    }
}

/// What a phone or tablet takes of the screen's edges, in points: the notch,
/// the clock, the bar at the bottom. The chart goes under them, the
/// interface does not.
#[derive(Default, Clone, Copy)]
struct Edges {
    top: f32,
    right: f32,
    bottom: f32,
    left: f32,
}

impl Edges {
    #[cfg(target_os = "ios")]
    fn of(window: &winit::window::Window, ppp: f32) -> Self {
        let (all, clear) = (window.outer_size(), window.inner_size());
        let (Ok(at), Ok(from)) = (window.inner_position(), window.outer_position()) else {
            return Self::default();
        };
        let left = (at.x - from.x) as f32;
        let top = (at.y - from.y) as f32;
        Self {
            top: top / ppp,
            left: left / ppp,
            right: (all.width as f32 - clear.width as f32 - left) / ppp,
            bottom: (all.height as f32 - clear.height as f32 - top) / ppp,
        }
    }

    /// `MANX_EDGES="top,right,bottom,left"`, to see an iPhone's on a desktop.
    #[cfg(not(target_os = "ios"))]
    fn of(_: &winit::window::Window, ppp: f32) -> Self {
        static PIXELS: std::sync::OnceLock<Option<[f32; 4]>> = std::sync::OnceLock::new();
        let pixels = PIXELS.get_or_init(|| {
            let text = std::env::var("MANX_EDGES").ok()?;
            let each: Vec<f32> = text.split(',').filter_map(|v| v.trim().parse().ok()).collect();
            each.try_into().ok()
        });
        match pixels {
            Some([top, right, bottom, left]) => {
                Self { top: top / ppp, right: right / ppp, bottom: bottom / ppp, left: left / ppp }
            }
            None => Self::default(),
        }
    }

    /// Keep every panel and window clear of them.
    fn reserve(mut self, ctx: &egui::Context) {
        // The keyboard comes up over the lower half and winit does not say
        // how far; the field being typed in moves above it.
        if cfg!(any(target_os = "ios", target_os = "android")) && ctx.wants_keyboard_input() {
            self.bottom = self.bottom.max(ctx.screen_rect().height() * 0.45);
        }
        let bare = || egui::Frame::none();
        if self.top > 0.5 {
            egui::TopBottomPanel::top("edge-top")
                .exact_height(self.top)
                .show_separator_line(false)
                .frame(bare())
                .show(ctx, |_| {});
        }
        if self.bottom > 0.5 {
            egui::TopBottomPanel::bottom("edge-bottom")
                .exact_height(self.bottom)
                .show_separator_line(false)
                .frame(bare())
                .show(ctx, |_| {});
        }
        if self.left > 0.5 {
            egui::SidePanel::left("edge-left")
                .exact_width(self.left)
                .resizable(false)
                .show_separator_line(false)
                .frame(bare())
                .show(ctx, |_| {});
        }
        if self.right > 0.5 {
            egui::SidePanel::right("edge-right")
                .exact_width(self.right)
                .resizable(false)
                .show_separator_line(false)
                .frame(bare())
                .show(ctx, |_| {});
        }
    }

    /// The top, painted like the menu bar under it, or the clock would stand
    /// on the chart. After the boats, which share its layer.
    fn paint(self, ctx: &egui::Context) {
        let mut strip = ctx.screen_rect();
        strip.set_height(self.top);
        ctx.layer_painter(egui::LayerId::background())
            .rect_filled(strip, 0.0, super::theme::current().panel);
    }
}

/// Manx's look: bigger than egui's default, because this is read at arm's
/// length on a boat, often through spray and often through reading glasses.
/// Whether a press on `layer` is a press on the interface and not on the
/// chart. `in_chart` says the position is inside the chart's rectangle,
/// the part of the window no panel has taken.
///
/// The background layer is the chart where the chart shows, and a panel
/// (which paints on that same layer) elsewhere. Every other layer is
/// interface — including one that merely sits at background *order*, which
/// is how the MOB button stays under the windows. Judged by order alone, a
/// press on that button was taken for a press on the chart: the chart then
/// panned with the pointer after the click and dropped the follow that
/// MOB had just switched on.
fn layer_is_interface(layer: egui::LayerId, in_chart: bool) -> bool {
    layer != egui::LayerId::background() || !in_chart
}

/// The height of a window's title bar, and the size of its close button.
const TITLE_BAR: f32 = 44.0;
const CLOSE_BUTTON: f32 = 24.0;

/// Whether the interface is laid out for a phone: its shorter side is under
/// 460 points. The widest iPhone is 440; the Pi's 7-inch panel, 480 high, and
/// every tablet get the ordinary layout.
///
/// On a phone the chart comes first: one row of buttons at the bottom, under
/// the thumb, with everything else behind "More", and windows that rise from
/// that row, one at a time.
pub(crate) fn phone(ctx: &egui::Context) -> bool {
    ctx.screen_rect().size().min_elem() < 460.0
}

/// `Window::show`, with a title bar that fits its title.
///
/// egui 0.29 paints the bar as tall as the title's font plus the window
/// margins, but lays the title and the close button out in a row at least
/// `interact_size` high. With controls at 44 points the two disagree, and
/// the title sat on the line under the bar. So the window is opened with a
/// row exactly one line high and margins that make the bar 44 points, and
/// the contents get the usual sizes back.
///
/// It also keeps the window inside the screen and scrolls what does not fit.
pub(crate) trait ShowWindow {
    fn show_fitted<R>(
        self,
        ctx: &egui::Context,
        add_contents: impl FnOnce(&mut egui::Ui) -> R,
    ) -> Option<egui::InnerResponse<Option<R>>>;
}

impl ShowWindow for egui::Window<'_> {
    fn show_fitted<R>(
        self,
        ctx: &egui::Context,
        add_contents: impl FnOnce(&mut egui::Ui) -> R,
    ) -> Option<egui::InnerResponse<Option<R>>> {
        let usual = ctx.style().spacing.clone();
        // The font is resolved first: asking the context for its style
        // inside `fonts` would lock it twice.
        let body = egui::TextStyle::Body.resolve(&ctx.style());
        let line = ctx.fonts(|f| f.row_height(&body));
        let margin = ((TITLE_BAR - line) / 2.0).max(usual.window_margin.top);
        ctx.style_mut(|s| {
            s.spacing.interact_size.y = 0.0;
            s.spacing.icon_width = CLOSE_BUTTON;
            s.spacing.window_margin = egui::Margin {
                left: 10.0,
                right: 10.0,
                top: margin,
                bottom: margin,
            };
        });
        let (interact, icon) = (usual.interact_size, usual.icon_width);
        // No window taller than the space between the bars, and what does
        // not fit scrolls. On the Pi the Display window ran off the bottom
        // of the screen; a finger dragged across it to see the rest moved
        // the whole window, and its title bar and close button went under
        // the menu bar, out of reach.
        let room = ctx.available_rect();
        let mut body = (room.height() - TITLE_BAR - 2.0 * margin).max(120.0);
        // Nor wider: on a phone its close button was past the right edge.
        let width = (room.width() - 24.0).max(200.0);
        // As high as what is in it, up to that.
        let mut fitted = self.constrain_to(room).resizable(false).collapsible(false);
        let mut least = 0.0;
        if phone(ctx) {
            // A sheet along the bottom, the chart still in sight above it
            // when the phone is upright.
            fitted = fitted.anchor(egui::Align2::CENTER_BOTTOM, egui::Vec2::ZERO);
            body -= 10.0;
            if room.height() > room.width() {
                body *= 0.7;
            }
            least = width.min(480.0);
        }
        let fitted = fitted.max_height(body);
        let shown = fitted.show(ctx, |ui| {
            ui.spacing_mut().interact_size = interact;
            ui.spacing_mut().icon_width = icon;
            ui.set_max_width(ui.available_width().max(least).min(width));
            ui.set_min_width(least);
            egui::ScrollArea::vertical().max_height(body).auto_shrink([false, true]).show(ui, add_contents).inner
        });
        ctx.style_mut(|s| s.spacing = usual);
        shown
    }
}

/// The one button a window is about, filled: "Follow", "Anchor here". One to
/// a window, or it says nothing.
pub(crate) fn main_button(text: &str) -> egui::Button<'static> {
    let theme = super::theme::current();
    egui::Button::new(egui::RichText::new(text).strong().color(theme.on_signal_for(theme.accent)))
        .fill(theme.accent)
        .min_size(egui::vec2(120.0, 48.0))
}

/// Whether a button that cannot be undone has been tapped a second time: the
/// first tap only asks. `armed` says, before the button is drawn, whether it
/// is asking.
pub(crate) struct AskTwice(egui::Id);

impl AskTwice {
    /// How long the question stands, seconds.
    const STANDS: f64 = 4.0;

    pub(crate) fn new(what: impl std::hash::Hash) -> Self {
        Self(egui::Id::new(("ask-twice", what)))
    }

    pub(crate) fn armed(&self, ctx: &egui::Context) -> bool {
        let now = ctx.input(|i| i.time);
        let asked: Option<f64> = ctx.data(|d| d.get_temp(self.0));
        let armed = asked.is_some_and(|t| (0.0..Self::STANDS).contains(&(now - t)));
        if armed {
            ctx.request_repaint_after(std::time::Duration::from_secs(1));
        }
        armed
    }

    /// Answers a tap: true if it was the second.
    pub(crate) fn tapped(&self, ctx: &egui::Context) -> bool {
        let second = self.armed(ctx);
        let now = ctx.input(|i| i.time);
        ctx.data_mut(|d| if second { d.remove::<f64>(self.0) } else { d.insert_temp(self.0, now) });
        second
    }
}

/// A line to type in, as high as a button.
pub(crate) fn text_field(text: &mut String) -> egui::TextEdit<'_> {
    egui::TextEdit::singleline(text).margin(egui::Margin::symmetric(8.0, 10.0)).vertical_align(egui::Align::Center)
}

/// A row of a list, tapped anywhere along it: a name, and under it what
/// there is to say of it.
pub(crate) fn list_row(ui: &mut egui::Ui, name: &str, about: &str) -> egui::Response {
    let theme = super::theme::current();
    let font = |style: egui::TextStyle| style.resolve(ui.style());
    let mut text = egui::text::LayoutJob::default();
    text.append(name, 0.0, egui::TextFormat::simple(font(egui::TextStyle::Button), theme.ink));
    if !about.is_empty() {
        text.append(&format!("\n{about}"), 0.0, egui::TextFormat::simple(font(egui::TextStyle::Small), theme.ink_dim));
    }
    let size = egui::vec2(ui.available_width(), 44.0);
    ui.add(egui::Button::new(text).wrap().min_size(size))
}

pub(crate) fn style(ctx: &egui::Context) {
    use egui::{FontFamily, FontId, TextStyle};
    ctx.set_visuals(super::theme::current().visuals());
    let mut style = (*ctx.style()).clone();
    // Points, so these track the display's scale factor.
    style.text_styles = [
        (TextStyle::Heading, FontId::new(18.0, FontFamily::Proportional)),
        (TextStyle::Body, FontId::new(15.0, FontFamily::Proportional)),
        (TextStyle::Monospace, FontId::new(14.0, FontFamily::Monospace)),
        (TextStyle::Button, FontId::new(16.0, FontFamily::Proportional)),
        (TextStyle::Small, FontId::new(13.0, FontFamily::Proportional)),
    ]
    .into();
    // Touch first: a finger is about 9 mm, so controls get room. These are the
    // numbers to revisit if the UI ever feels cramped on the plotter.
    // 44 points: the least a finger hits reliably, and what every control
    // gets — there is no smaller kind of button. (Smaller on purpose is the
    // Small interface size, for a mouse at a desk.)
    style.spacing.button_padding = egui::vec2(12.0, 10.0);
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.interact_size = egui::vec2(44.0, 44.0);
    style.visuals.window_rounding = egui::Rounding::same(6.0);
    ctx.set_style(style);
}

#[cfg(test)]
mod display_tests {
    use super::*;

    /// A press steps to the next whole step and stops at the limits.
    #[test]
    fn a_stepper_steps_onto_the_grid_and_stops_at_its_limits() {
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        assert!(near(step_value(2.0, 0.1, 0.0, 5.0), 2.1));
        assert!(near(step_value(2.04, 0.1, 0.0, 5.0), 2.1), "back onto the grid");
        assert!(near(step_value(2.04, -0.1, 0.0, 5.0), 2.0));
        assert!(near(step_value(2.0, -0.1, 0.0, 5.0), 1.9));
        assert!(near(step_value(4.95, 0.1, 0.0, 5.0), 5.0));
        assert!(near(step_value(5.0, 0.1, 0.0, 5.0), 5.0), "no further than the top");
        assert!(near(step_value(0.0, -0.1, 0.0, 5.0), 0.0));
        assert!(near(step_value(40.0, 5.0, 10.0, 500.0), 45.0));
    }

    /// Medium is the interface at its designed size; the others scale it.
    #[test]
    fn the_interface_sizes_run_from_smaller_to_larger() {
        assert_eq!(UiSize::default(), UiSize::Medium);
        assert_eq!(UiSize::Medium.factor(), 1.0);
        let f: Vec<f32> = UiSize::ALL.iter().map(|s| s.factor()).collect();
        assert!(f.windows(2).all(|w| w[0] < w[1]), "{f:?}");
    }

    #[test]
    fn the_hour_to_leave_is_the_next_one_today_and_eight_on_other_days() {
        use chrono::TimeZone;
        let cet = chrono::FixedOffset::east_opt(3600).unwrap();
        let at = |d, h, m| cet.with_ymd_and_hms(2026, 12, d, h, m, 0).unwrap();
        assert_eq!(hour_to_leave(at(23, 14, 20), 0), Some(at(23, 15, 0)));
        assert_eq!(hour_to_leave(at(23, 23, 20), 0), Some(at(24, 0, 0)));
        assert_eq!(hour_to_leave(at(23, 14, 20), 2), Some(at(25, 8, 0)));

        let leave = at(24, 8, 0).with_timezone(&chrono::Local);
        let mut plan = PlanView { leave: Some(leave), ..Default::default() };
        assert_eq!(plan.leaving(at(24, 7, 59).to_utc()), Some(leave.to_utc()));
        assert_eq!(plan.leaving(at(24, 8, 0).to_utc()), None, "an hour gone by is now");
        assert_eq!(plan.leave, None);
    }

    #[test]
    fn a_plan_is_renamed_only_when_the_crew_typed_a_name() {
        let named = |name: &str| PlannedView {
            route_id: uuid::Uuid::nil(),
            headline: String::new(),
            warnings: Vec::new(),
            about: String::new(),
            details: false,
            name: name.into(),
            suggested: "Sail 42.34N to 42.03N".into(),
        };
        assert_eq!(named("Sail 42.34N to 42.03N").given_name(), None);
        assert_eq!(named("  ").given_name(), None, "an emptied field keeps the name it had");
        assert_eq!(named(" Boat show ").given_name().as_deref(), Some("Boat show"));
    }

    #[test]
    fn a_passage_length_reads_as_a_crew_says_it() {
        assert_eq!(duration_text(50), "50 min");
        assert_eq!(duration_text(290), "4 h 50 min");
        assert_eq!(duration_text(65), "1 h 05 min");
        assert_eq!(duration_text(51 * 60), "2 d 3 h");
        assert_eq!(duration_text(-5), "0 min");
    }

    /// Three palettes, one button: every press moves on, and three presses
    /// come back to where they began.
    #[test]
    fn the_palette_button_goes_round_day_dusk_night() {
        assert_eq!(Palette::Day.next(), Palette::Dusk);
        assert_eq!(Palette::Dusk.next(), Palette::Night);
        assert_eq!(Palette::Night.next(), Palette::Day);
    }

    /// A press belongs to the chart only on the true background layer, and
    /// only where the chart shows. The MOB button is an area of its own at
    /// background order: a press on it is a press on the interface.
    #[test]
    fn a_press_on_the_mob_button_is_not_a_press_on_the_chart() {
        let chart = egui::LayerId::background();
        let mob = egui::LayerId::new(egui::Order::Background, egui::Id::new("mob-button"));
        let window = egui::LayerId::new(egui::Order::Middle, egui::Id::new("Routes"));
        assert!(!layer_is_interface(chart, true), "the chart itself");
        assert!(layer_is_interface(chart, false), "a panel paints on the background layer");
        assert!(layer_is_interface(mob, true));
        assert!(layer_is_interface(window, true));
    }

    /// Safety depth follows the draft, and the S-52 ordering holds whatever
    /// was typed: shallow <= safety contour <= deep, contour >= depth.
    #[test]
    fn a_setting_pinned_by_the_environment_is_left_alone() {
        let mut base = crate::s52::MarinerSettings::default();
        base.safety_depth = 7.0;
        base.show_other = false;
        let d = DisplayView {
            safety_depth_m: 3.0,
            detail: ChartDetail::All,
            ..DisplayView::default()
        };
        let pinned = |k: &str| k == "MANX_SAFETY_DEPTH" || k == "MANX_DISPLAY_CAT";
        let s = d.apply_unless_pinned(&base, 0.0, pinned);
        assert_eq!(s.safety_depth, 7.0, "the pinned depth is kept");
        assert!(!s.show_other, "the pinned display category is kept");
        // Unpinned, the same view's choices win.
        let s = d.apply_unless_pinned(&base, 0.0, |_| false);
        assert_eq!(s.safety_depth, 3.0);
        assert!(s.show_other);
    }

    #[test]
    fn display_choices_become_consistent_mariner_settings() {
        let base = crate::s52::MarinerSettings::default();
        let d = DisplayView {
            clearance_m: 0.5,
            shallow_contour_m: 9.0,
            deep_contour_m: 1.0,
            detail: ChartDetail::Standard,
            show_text: false,
            show_buoy_names: true,
            ..DisplayView::default()
        };
        let s = d.apply_unless_pinned(&base, 2.1, |_| false);
        // Draft plus clearance, and the typed contours (shallow 9 above deep
        // 1, the wrong way round) pulled onto it — exactly, not merely into
        // order, or a clamp to the wrong bound would pass.
        let near = |a: f32, b: f32| (a - b).abs() < 1e-5;
        assert!(near(s.safety_depth, 2.6), "{}", s.safety_depth);
        assert!(near(s.safety_contour, 2.6), "{}", s.safety_contour);
        assert!(near(s.shallow_contour, 2.6), "{}", s.shallow_contour);
        assert!(near(s.deep_contour, 2.6), "{}", s.deep_contour);
        assert!(s.show_standard && !s.show_other && s.show_displaybase);
        assert!(!s.show_text);

        // Contours already in order are the user's to keep.
        let sane = DisplayView { shallow_contour_m: 2.0, deep_contour_m: 30.0, ..d.clone() };
        let s = sane.apply_unless_pinned(&base, 2.1, |_| false);
        assert_eq!((s.shallow_contour, s.deep_contour), (2.0, 30.0));

        // Unknown draft: the manual values are used instead.
        let manual = DisplayView { safety_depth_m: 4.0, safety_contour_m: 5.0, ..d.clone() };
        let s = manual.apply_unless_pinned(&base, 0.0, |_| false);
        assert_eq!((s.safety_depth, s.safety_contour), (4.0, 5.0));
        // A contour typed shallower than the safety depth is raised to it:
        // otherwise the shading calls water safe that the soundings do not.
        let shoal = DisplayView { safety_depth_m: 4.0, safety_contour_m: 3.0, ..d };
        assert_eq!(shoal.apply_unless_pinned(&base, 0.0, |_| false).safety_contour, 4.0);
    }
}

/// Show the soft keyboard while a text field has focus, and hide it after.
///
/// egui-winit asks for it through `ANativeActivity_showSoftInput`, which
/// Android refuses: NativeActivity hands InputMethodManager its content
/// view, but the view the IME serves is the window's decor view, and the
/// request fails its "served view" check (the IME tracker in `dumpsys
/// input_method` logs it as STATUS_FAIL at PHASE_CLIENT_VIEW_SERVED). So
/// ask InputMethodManager ourselves, for the decor view.
#[cfg(target_os = "android")]
fn android_keyboard(show: bool) {
    use std::sync::atomic::{AtomicBool, Ordering};
    static SHOWN: AtomicBool = AtomicBool::new(false);
    if SHOWN.swap(show, Ordering::Relaxed) == show {
        return;
    }
    let result = (|| -> jni::errors::Result<()> {
        let context = ndk_context::android_context();
        // SAFETY: android-activity puts the process's JavaVM and the
        // activity in ndk-context before android_main runs.
        let vm = unsafe { jni::JavaVM::from_raw(context.vm().cast()) }?;
        let activity = unsafe { jni::objects::JObject::from_raw(context.context().cast()) };
        let mut env = vm.attach_current_thread()?;
        // Manx's thread stays attached, so free this call's references.
        let shown = env.with_local_frame(16, |env| -> jni::errors::Result<()> {
            let name = env.new_string("input_method")?;
            let imm = env
                .call_method(&activity, "getSystemService", "(Ljava/lang/String;)Ljava/lang/Object;", &[(&name).into()])?
                .l()?;
            let window = env.call_method(&activity, "getWindow", "()Landroid/view/Window;", &[])?.l()?;
            let decor = env.call_method(&window, "getDecorView", "()Landroid/view/View;", &[])?.l()?;
            if show {
                env.call_method(&imm, "showSoftInput", "(Landroid/view/View;I)Z", &[(&decor).into(), 0.into()])?;
            } else {
                let token = env.call_method(&decor, "getWindowToken", "()Landroid/os/IBinder;", &[])?.l()?;
                env.call_method(&imm, "hideSoftInputFromWindow", "(Landroid/os/IBinder;I)Z", &[(&token).into(), 0.into()])?;
            }
            Ok(())
        });
        // A Java exception left pending would fail every later JNI call.
        if env.exception_check()? {
            env.exception_clear()?;
        }
        shown
    })();
    if let Err(e) = result {
        log::warn!("soft keyboard: {e}");
    }
}
