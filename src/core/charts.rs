//! The charts on disk: the folder open now, the o-charts shop, NOAA's free
//! charts, and the place names read from them.

use std::collections::HashMap;
use std::sync::Arc;

use super::plans::{JobGuard, RouteNetEvent};
use super::{Core, OpenedCharts};
use crate::cache::CachedDecryptor;
use crate::decrypt::KeyStore;
use crate::senc::ChartCatalog;

const UNREAD: &str = "Charts that could not be read";
/// Said of an installed set until it is on the chart.
const LOADING: &str = " — loading the charts…";
const NOT_UPDATED: &str = "Chart updates missing";
const NOT_OPENED: &str = "The charts in";

/// A chart folder being loaded off the UI thread.
pub(crate) struct ChartLoad {
    dir: std::path::PathBuf,
    keep_view: bool,
    rx: std::sync::mpsc::Receiver<Result<Loaded, String>>,
}

type Loaded = (ChartCatalog, Arc<KeyStore>, CachedDecryptor);

/// Read a folder's key lists and build its catalogue. The slow part of
/// opening charts, run on a worker thread by
/// [`Core::start_chart_folder_load`].
pub(crate) fn load_chart_folder(
    dir: &std::path::Path,
) -> Result<Loaded, String> {
    let mut keys = KeyStore::new();
    if let Err(e) = keys.load_chart_folder(dir) {
        // Not fatal on its own: the keys may sit beside the cells under
        // another name, and the catalogue will say so cell by cell.
        log::warn!("chart folder {}: no key list read: {e}", dir.display());
    }
    let mut decryptor = CachedDecryptor::open("license");
    let keys = Arc::new(keys);
    let catalog =
        ChartCatalog::from_chart_folder(dir, &keys, &mut decryptor).map_err(|e| format!("{e}"))?;
    Ok((catalog, keys, decryptor))
}

/// Key each listed chart to the edition on disk under `root`. Without this
/// the panel cannot say which edition is held, and a lapsed subscription has
/// nothing to ask the shop for except the current edition — which is the
/// one it will not grant.
pub(crate) fn match_installed(
    charts: &[crate::shop::types::Chart],
    root: &std::path::Path,
) -> HashMap<String, crate::shop::types::Edition> {
    let on_disk = crate::shop::installed::scan(root);
    let mut installed: HashMap<_, _> = charts
        .iter()
        .filter_map(|c| {
            let stem = c.set_stem()?;
            let edition = crate::shop::installed::newest_for(&on_disk, &stem)?;
            Some((c.id.clone(), edition))
        })
        .collect();
    // The stem comes from the shop's ChartList links, and not every reply
    // carries them. One chart set owned and one installed is unambiguous
    // without any key at all — and it is much the commonest case, one
    // region per boat.
    if installed.is_empty() && charts.len() == 1 && on_disk.len() == 1 && charts[0].set_stem().is_none() {
        installed.insert(charts[0].id.clone(), on_disk[0].edition);
    }
    log::info!(
        "chart shop: {} set(s) on disk, {} matched to the listing",
        on_disk.len(),
        installed.len()
    );
    installed
}

/// What the free-chart (NOAA) workers report.
pub(crate) enum FreeEvent {
    /// NOAA's size and date for a package, or why it could not say.
    Probed(&'static str, Result<crate::shop::noaa::Remote, String>),
    /// Bytes so far and total, for the package downloading.
    Progress(String, u64, u64),
    /// A package is in place in the free-charts library.
    Installed(String, crate::shop::noaa::Installed),
    /// A download failed or was cancelled ("cancelled").
    Failed(String, String),
    /// A worker has finished.
    Done,
}

#[cfg(test)]
mod shop_match_tests {
    use super::match_installed;
    use crate::shop::types::{Chart, Edition};

    fn chart(id: &str, links: &[&str]) -> Chart {
        Chart {
            id: id.into(),
            base_chart_lists: links.iter().map(|l| l.to_string()).collect(),
            ..Default::default()
        }
    }

    fn write_set(root: &std::path::Path, name: &str, edition: &str) {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("ChartList.XML"),
            format!("<chartList><Edition>{edition}</Edition></chartList>"),
        )
        .unwrap();
    }

    /// Each listed chart is keyed to its own family on disk, newest edition
    /// first — the edition a lapsed licence will then ask the shop for.
    #[test]
    fn charts_are_matched_to_their_own_family_on_disk() {
        let tmp = tempfile::tempdir().unwrap();
        write_set(tmp.path(), "oeuSENC-DK-2025-1-20-base-macbook", "2025/1-20");
        write_set(tmp.path(), "oeuSENC-DK-2025-1-24-update-macbook", "2025/1-24");
        write_set(tmp.path(), "oeuSENC-NO-2026-2-3-base-macbook", "2026/2-3");
        let charts = [
            chart("DK", &["https://o-charts.org/x/oeuSENC-DK-2026-1-29/ChartList.XML"]),
            chart("NO", &["https://o-charts.org/x/oeuSENC-NO-2026-2-5/ChartList.XML"]),
            chart("SE", &["https://o-charts.org/x/oeuSENC-SE-2026-1-1/ChartList.XML"]),
        ];
        let m = match_installed(&charts, tmp.path());
        assert_eq!(m.get("DK"), Some(&Edition::parse("2025/1-24")));
        assert_eq!(m.get("NO"), Some(&Edition::parse("2026/2-3")));
        assert_eq!(m.get("SE"), None, "nothing of Sweden is on disk");
        assert_eq!(m.len(), 2);
    }

    /// Denmark on disk is not the Sweden that was bought: taken for it, the
    /// shop would be asked for an update of a set that is not there.
    #[test]
    fn a_set_of_another_country_is_not_the_one_bought() {
        let tmp = tempfile::tempdir().unwrap();
        write_set(tmp.path(), "oeuSENC-DK-2025-1-20-base-boat", "2025/1-20");
        let sweden = chart("SE", &["https://o-charts.org/x/oeuSENC-SE-2025-1-24/ChartList.XML"]);
        assert!(match_installed(&[sweden], tmp.path()).is_empty());
    }

    /// With no links to key by, one chart owned and one set installed is
    /// unambiguous; two of either is not, and nothing is guessed.
    #[test]
    fn without_links_only_the_unambiguous_case_is_matched() {
        let tmp = tempfile::tempdir().unwrap();
        write_set(tmp.path(), "oeuSENC-DK-2025-1-20-base-macbook", "2025/1-20");
        let m = match_installed(&[chart("DK", &[])], tmp.path());
        assert_eq!(m.get("DK"), Some(&Edition::parse("2025/1-20")));

        let m = match_installed(&[chart("DK", &[]), chart("NO", &[])], tmp.path());
        assert!(m.is_empty(), "guessed between two charts: {m:?}");

        write_set(tmp.path(), "oeuSENC-NO-2026-2-3-base-macbook", "2026/2-3");
        let m = match_installed(&[chart("DK", &[])], tmp.path());
        assert!(m.is_empty(), "guessed between two sets: {m:?}");
    }
}

/// The first five names, and how many more there are.
fn first_five<'a>(names: impl ExactSizeIterator<Item = &'a String>) -> String {
    let more = match names.len().saturating_sub(5) {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    names.take(5).map(String::as_str).collect::<Vec<_>>().join(", ") + &more
}

impl Core {
    /// Load chart catalog for tile-based multi-chart rendering.
    /// Takes ownership of decryptor (not Clone) and wraps catalog in Arc.
    /// Remember where chart sets live, so a download lands beside them —
    /// and so the next session opens the same charts without an argument.
    pub fn set_chart_root(&mut self, root: std::path::PathBuf) {
        // Not remembered from here: this is also how the first-run folder
        // and a folder named once on the command line are loaded, and
        // neither is the boat's choice of charts. Choosing a folder in the
        // Charts window is (`poll_chart_load`).
        self.chart_root = Some(root);
        // Loading a folder may have moved stray free charts into the
        // library; say what is there now.
        let free = self.free_root();
        for row in self.views.free.rows.iter_mut() {
            row.installed = crate::shop::noaa::installed(&free, row.code);
        }
    }

    /// Load a folder of charts now, replacing whatever is on screen.
    ///
    /// The startup path in `main` does the same three steps but is allowed to
    /// take `Arc::get_mut` on a key store nothing else holds yet. By the time
    /// the menu can call this, that store is shared with the tile worker, so
    /// the keys are built fresh here rather than mutated in place — the
    /// alternative is a panic the first time somebody changes folder.
    ///
    /// Returns how many cells the catalogue found, or a sentence fit for the
    /// window: a folder of holiday photographs is a thing a user will pick by
    /// accident, and it must say so rather than empty the chart.
    /// Start loading a folder of charts on a worker thread.
    ///
    /// Building the catalogue decrypts every cell's header, which takes the
    /// better part of twenty seconds on a real set — done on the UI thread,
    /// the window froze with no spinner and no way to tell it was working.
    /// `keep_view` holds the camera where it is (a reload after an install);
    /// otherwise the view frames the new charts.
    pub fn start_chart_folder_load(&mut self, dir: std::path::PathBuf, keep_view: bool) {
        // One at a time; the one loading may have read the folder before
        // what is new was in it.
        if self.chart_load.is_some() {
            // A folder chosen meanwhile is not set aside for a reload.
            if !(keep_view && matches!(self.reload_wanted, Some((_, false)))) {
                self.reload_wanted = Some((dir, keep_view));
            }
            return;
        }
        // o-charts' conditions: the licence agreement that comes with a
        // chart set is accepted before the charts are used. Until it is,
        // the folder is not opened; accepting comes back here.
        if let Some(pending) = crate::shop::eula::pending(&dir) {
            self.eula_waiting = Some((dir, keep_view));
            self.views.shop.eula.gate = Some(pending);
            self.views.charts.loading = false;
            self.views.charts.status = "Waiting for the o-charts licence agreement".into();
            self.needs_redraw = true;
            return;
        }
        self.views.charts.loading = true;
        self.views.charts.status = "Loading charts…".into();
        let (tx, rx) = std::sync::mpsc::channel();
        let worker_dir = dir.clone();
        std::thread::spawn(move || {
            let _ = tx.send(load_chart_folder(&worker_dir));
        });
        self.chart_load = Some(ChartLoad { dir, keep_view, rx });
        self.needs_redraw = true;
    }

    /// Charts that could not be read: said over the chart, each of them once.
    pub(crate) fn note_unread(&mut self, names: Vec<String>) {
        let known = self.unread.len();
        self.unread.extend(names);
        if self.unread.len() == known {
            return;
        }
        let names = first_five(self.unread.iter());
        self.trouble(UNREAD, &format!("{names}. Dangers only they show are missing here."));
    }

    /// The chart folder itself could not be opened: a stick not plugged in.
    pub fn chart_folder_failed(&mut self, dir: &std::path::Path, why: &str) {
        self.trouble_over(NOT_OPENED);
        self.trouble(&format!("{NOT_OPENED} {} could not be opened", dir.display()), &why);
    }

    /// Take a finished chart load, if one has arrived.
    pub(crate) fn poll_chart_load(&mut self) {
        // A folder waiting for its licence agreement: keep the question on
        // screen (the interface may not have existed when it was first put).
        if let Some((dir, _)) = &self.eula_waiting {
            if self.views.shop.eula.gate.is_none() {
                self.views.shop.eula.gate = crate::shop::eula::pending(dir);
                self.needs_redraw = true;
            }
        }
        let Some(ref load) = self.chart_load else { return };
        let result = match load.rx.try_recv() {
            Ok(r) => r,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Err("the chart loader stopped unexpectedly".into())
            }
        };
        let ChartLoad { dir, keep_view, .. } = self.chart_load.take().unwrap();
        match result {
            Ok((catalog, keys, decryptor)) => {
                let found = catalog.charts.len();
                let mut unread = match catalog.unreadable.as_slice() {
                    [] => String::new(),
                    bad => format!(" — {} could not be read: {}", bad.len(), bad.join(", ")),
                };
                if !catalog.withdrawn.is_empty() {
                    unread += &format!(" — withdrawn by their producer: {}", catalog.withdrawn.join(", "));
                }
                log::info!("chart folder {}: {found} cells", dir.display());
                self.set_chart_root(dir.clone());
                self.trouble_over(NOT_OPENED);
                self.open_catalog(catalog, keys, decryptor, keep_view);
                self.views.charts.loading = false;
                // Reloading what is open is not choosing it: opened
                // because the boat's own folder is missing, it must not
                // take that folder's place in the settings.
                if !keep_view || self.views.charts.chosen.is_empty() {
                    self.views.charts.chosen = dir.display().to_string();
                }
                self.views.charts.status = format!("{found} cells loaded{unread}");
                self.refresh_installed();
                // Only a folder that actually loaded is worth coming back to
                // next time.
                self.save_settings();
            }
            Err(e) => {
                self.views.charts.loading = false;
                self.views.charts.status = e.clone();
                self.chart_folder_failed(&dir, &e);
                // The folder in use has no charts left: they do not stay on
                // the screen, where they pass for charts that are there.
                if keep_view && self.chart_root.as_ref() == Some(&dir) && e == crate::senc::CatalogError::EmptyDirectory.to_string() {
                    let nothing = (ChartCatalog::new(), Arc::new(KeyStore::new()), CachedDecryptor::open("license"));
                    self.open_catalog(nothing.0, nothing.1, nothing.2, true);
                }
            }
        }
        for status in [&mut self.views.free.status, &mut self.views.shop.status] {
            if let Some((done, _)) = status.split_once(LOADING) {
                *status = format!("{done}.");
            }
        }
        if let Some((dir, keep_view)) = self.reload_wanted.take() {
            // To be read again is what is open now, not what was then.
            let dir = if keep_view { self.free_reload_root() } else { dir };
            self.start_chart_folder_load(dir, keep_view);
        }
        self.needs_redraw = true;
    }

    /// Where free charts go: the chart folder in use, or — before there is
    /// one — Manx's own, which then becomes the chart folder.
    /// Where free charts install: Manx's own folder, never the open chart
    /// set — see [`crate::shop::noaa::library`].
    pub(crate) fn free_root(&self) -> std::path::PathBuf {
        crate::shop::noaa::library()
            .unwrap_or_else(|| std::env::temp_dir().join(crate::paths::APP).join("charts"))
    }

    /// The folder to reload so a free-chart change shows: the one open, or
    /// the library itself when nothing is.
    pub(crate) fn free_reload_root(&self) -> std::path::PathBuf {
        self.chart_root.clone().unwrap_or_else(|| self.free_root())
    }

    /// List the packages with what is installed, and ask NOAA for sizes
    /// and dates in the background.
    pub(crate) fn free_refresh(&mut self) {
        let root = self.free_root();
        self.views.free.probed = true;
        self.views.free.folder = root.join("noaa").display().to_string();
        self.views.free.rows = crate::shop::noaa::REGIONS
            .iter()
            .map(|r| crate::render::ui::FreeRow {
                code: r.code,
                name: r.name,
                remote: None,
                installed: crate::shop::noaa::installed(&root, r.code),
            })
            .collect();
        let tx = self.free_tx.clone();
        self.free_jobs += 1;
        std::thread::spawn(move || {
            for r in crate::shop::noaa::REGIONS {
                let answer = crate::shop::noaa::probe(r.code);
                if tx.send(FreeEvent::Probed(r.code, answer)).is_err() {
                    return;
                }
            }
            let _ = tx.send(FreeEvent::Done);
        });
    }

    pub(crate) fn free_download(&mut self, code: String) {
        if self.views.free.active.is_some() {
            return;
        }
        if self.free_installing.load(std::sync::atomic::Ordering::Relaxed) {
            self.views.free.status = "Still stopping the last download — try again in a moment.".into();
            return;
        }
        let root = self.free_root();
        let name = crate::shop::noaa::REGIONS
            .iter()
            .find(|r| r.code == code)
            .map(|r| r.name)
            .unwrap_or("charts");
        self.views.free.active = Some((code.clone(), 0, 0));
        self.views.free.failed = None;
        self.views.free.folder = root.join("noaa").display().to_string();
        self.views.free.status = format!("Downloading {name}…");
        self.free_cancel.store(false, std::sync::atomic::Ordering::Relaxed);
        let cancel = Arc::clone(&self.free_cancel);
        let installing = Arc::clone(&self.free_installing);
        installing.store(true, std::sync::atomic::Ordering::Relaxed);
        let tx = self.free_tx.clone();
        self.free_jobs += 1;
        std::thread::spawn(move || {
            let mut last = std::time::Instant::now();
            let progress_tx = tx.clone();
            let progress_code = code.clone();
            let progress = |done, total| {
                // Four updates a second is plenty for a progress bar.
                if last.elapsed() >= std::time::Duration::from_millis(250) || done == total {
                    last = std::time::Instant::now();
                    let _ = progress_tx.send(FreeEvent::Progress(progress_code.clone(), done, total));
                }
            };
            // A panic must not leave the next download waiting for this one.
            let result = crate::guard::caught("installing the charts", || {
                crate::shop::noaa::install(&root, &code, progress, &cancel)
            })
            .unwrap_or_else(Err);
            let _ = tx.send(match result {
                Ok(inst) => FreeEvent::Installed(code, inst),
                Err(e) => FreeEvent::Failed(code, e),
            });
            installing.store(false, std::sync::atomic::Ordering::Relaxed);
            let _ = tx.send(FreeEvent::Done);
        });
    }

    pub(crate) fn free_remove(&mut self, code: &str) {
        let root = self.free_root();
        let result = crate::shop::noaa::remove(&root, code);
        match result {
            Ok(()) => {
                if let Some(row) = self.views.free.rows.iter_mut().find(|r| r.code == code) {
                    row.installed = None;
                }
                self.views.free.status = "Removed.".into();
            }
            Err(e) => self.views.free.status = format!("Could not remove: {e}"),
        }
        // Take the removed cells off the map.
        if self.chart_root.is_some() {
            self.start_chart_folder_load(self.free_reload_root(), true);
        }
    }

    /// Fold in what the NOAA workers have to say.
    pub(crate) fn poll_free_charts(&mut self) {
        let events: Vec<FreeEvent> = self.free_rx.try_iter().collect();
        if events.is_empty() {
            return;
        }
        let mut reload = false;
        for event in events {
            let ui = &mut self.views;
            match event {
                FreeEvent::Probed(code, answer) => {
                    if let Some(row) = ui.free.rows.iter_mut().find(|r| r.code == code) {
                        row.remote = answer.ok();
                    }
                }
                FreeEvent::Progress(code, done, total) => {
                    // A cancelled download may still report a chunk that
                    // was on its way; the row has already gone back.
                    if !self.free_cancel.load(std::sync::atomic::Ordering::Relaxed) {
                        ui.free.active = Some((code, done, total));
                    }
                }
                FreeEvent::Installed(code, inst) => {
                    let name = ui.free.rows.iter().find(|r| r.code == code).map(|r| r.name).unwrap_or("");
                    ui.free.status = format!("{name} installed{LOADING}");
                    if let Some(row) = ui.free.rows.iter_mut().find(|r| r.code == code) {
                        row.installed = Some(inst);
                    }
                    ui.free.active = None;
                    reload = true;
                }
                FreeEvent::Failed(code, e) => {
                    ui.free.active = None;
                    if e == "cancelled" {
                        ui.free.status = "Download cancelled.".into();
                    } else {
                        ui.free.status = format!("Download failed: {e}");
                        ui.free.failed = Some((code, e));
                    }
                }
                FreeEvent::Done => self.free_jobs = self.free_jobs.saturating_sub(1),
            }
        }
        if reload {
            // Keep the view where it is when adding to charts already on
            // screen; frame the new ones when they are the first.
            let keep_view = self.chart_root.is_some();
            self.start_chart_folder_load(self.free_reload_root(), keep_view);
        }
        self.needs_redraw = true;
    }

    /// Whether charts are being loaded in the background.
    pub fn chart_load_pending(&self) -> bool {
        self.chart_load.is_some()
    }

    /// Re-key the shop's listing to what is on disk now. After an install
    /// the table must stop saying "Not installed" about what it just put there.
    pub(crate) fn refresh_installed(&mut self) {
        let root = self.chart_root.clone().unwrap_or_else(|| "charts".into());
        let ui = &mut self.views;
        if ui.shop.charts.is_empty() {
            return;
        }
        ui.shop.installed = match_installed(&ui.shop.charts, &root);
    }

    /// These are the charts now. The screen takes them from `opened`.
    pub(crate) fn open_catalog(
        &mut self,
        mut catalog: ChartCatalog,
        keys: Arc<KeyStore>,
        decryptor: CachedDecryptor,
        keep_view: bool,
    ) {
        // No charts yet (a first start): frame the world map instead, or
        // the camera would fit an empty extent and zoom into the Gulf of
        // Guinea's open water.
        if catalog.charts.is_empty() {
            catalog.add_world_basemap();
        }
        // The extent is of the charts themselves: the basemap widens the
        // catalogue to the whole world.
        let extent = catalog.combined_extent.clone();
        catalog.add_world_basemap();
        let catalog = Arc::new(catalog);
        self.unread.clear();
        self.trouble_over(UNREAD);
        self.note_unread(catalog.unreadable.clone());
        self.trouble_over(NOT_UPDATED);
        if !catalog.incomplete.is_empty() {
            let names = first_five(catalog.incomplete.iter());
            self.trouble(NOT_UPDATED, &format!("{names}. What they changed is not on the chart; get the charts again."));
        }
        self.catalog = Some(Arc::clone(&catalog));
        self.forget_place_names();
        self.keys = Some(Arc::clone(&keys));
        self.opened = Some(OpenedCharts { catalog, keys, decryptor, extent, keep_view });
    }

    /// Where the instrument layout is kept between runs.
    ///
    /// A dashboard someone arranged at the chart table must still be there
    /// when they start the engine.
    /// Where "Remember me" keeps the o-charts session: beside the settings,
    /// readable by this user only. The session key, never the password.
    pub(crate) fn shop_session_path() -> Option<std::path::PathBuf> {
        Some(crate::paths::config_dir()?.join("ocharts-session.json"))
    }

    pub(crate) fn save_shop_session(username: &str, key: &str) {
        let Some(path) = Self::shop_session_path() else { return };
        let json = serde_json::json!({ "username": username, "key": key }).to_string();
        let written = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|_| {
                // A file that is there keeps its permissions, whatever they are.
                let _ = std::fs::remove_file(&path);
                let mut options = std::fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
                use std::io::Write;
                options.open(&path)?.write_all(json.as_bytes())
            });
        if let Err(e) = written {
            log::warn!("could not remember the o-charts session: {e}");
        }
    }

    pub(crate) fn load_shop_session() -> Option<(String, String)> {
        let text = std::fs::read_to_string(Self::shop_session_path()?).ok()?;
        let v: serde_json::Value = serde_json::from_str(&text).ok()?;
        let username = v.get("username")?.as_str()?.to_string();
        let key = v.get("key")?.as_str()?.to_string();
        (!username.is_empty() && !key.is_empty()).then_some((username, key))
    }

    pub(crate) fn forget_shop_session() {
        if let Some(path) = Self::shop_session_path() {
            let _ = std::fs::remove_file(path);
        }
    }

    pub(crate) fn shop_send(&mut self, request: crate::shop::service::Request) {
        let shop = self
            .shop
            .get_or_insert_with(crate::shop::service::ShopService::new);
        shop.send(request);
        self.views.shop.busy = true;
        self.needs_redraw = true;
    }

    /// Put a download to the user before sending it, when it spends a
    /// licence slot. A chart set whose licence has expired is not offered
    /// at all: an install can only happen during the licensing period
    /// (o-charts' conditions).
    pub(crate) fn prepare_download(&mut self, chart_id: &str) {
        let ui = &mut self.views;
        let Some(chart) = ui.shop.charts.iter().find(|c| c.id == chart_id) else {
            return;
        };
        if chart.expired {
            ui.shop.pending = None;
            ui.shop.status = crate::shop::protocol::LICENCE_EXPIRED.to_string();
            return;
        }
        let machine = ui.shop.system_name.clone().unwrap_or_default();

        // No slot here yet: the download spends one, for good. Said before,
        // not discovered after.
        let mine = chart.slot_for(&machine).is_some();
        let slot_note = (!mine).then(|| {
            format!(
                "This assigns 1 of the {} free slot(s) on this licence to \"{machine}\", \
                 permanently: o-charts cannot move or cancel an assignment once a chart is \
                 requested for it.",
                chart.free_slots()
            )
        });
        ui.shop.pending = Some(crate::render::ui::PendingDownload {
            chart_id: chart_id.to_string(),
            chart_name: chart.name.clone(),
            because: format!("o-charts' current edition, {}.", chart.edition),
            new_slot: !mine,
            slot_note,
            understood: false,
            accepted: false,
        });
    }

    /// Where the sheet's point forecast was taken, in logical points.
    /// `None` when there is none, or when it has panned off the screen —
    /// a marker clamped to the edge would claim the forecast was taken there.
    /// Read the names off the charts on a worker thread, for the search.
    pub(crate) fn spawn_place_names(&mut self) {
        self.forget_place_names();
        let ui = &mut self.views;
        ui.search.started = true;
        let Some(dir) = self.chart_root.clone() else {
            ui.search.status = "No charts to search. Get some under Charts.".into();
            return;
        };
        ui.search.reading = Some((0, 0));
        let stop = self.place_stop.clone();
        let tx = self.route_net_sender();
        std::thread::spawn(move || {
            let _done = JobGuard(tx.clone());
            let read = crate::nav::places::read_charts(&dir, &stop, |places, done, total| {
                let _ = tx.send(RouteNetEvent::PlacesRead { places, progress: Some((done, total)), of: stop.clone() });
            });
            let _ = tx.send(match read {
                Ok(()) => RouteNetEvent::PlacesRead { places: Vec::new(), progress: None, of: stop.clone() },
                Err(why) => RouteNetEvent::PlacesFailed { why, of: stop.clone() },
            });
        });
    }

    /// Other charts, other names.
    pub(crate) fn forget_place_names(&mut self) {
        self.place_stop.store(true, std::sync::atomic::Ordering::Relaxed);
        self.place_stop = Default::default();
        self.place_names = Default::default();
        self.views.search.started = false;
        self.views.search.reading = None;
        self.views.search.status.clear();
        self.views.search.results.clear();
    }

    /// What the charts have by the name typed; or the position, if it is one.
    pub(crate) fn search_places(&mut self) {
        let boat = crate::nav::alarms::live(self.own_fix());
        let (near, from) = match boat {
            Some(at) => (at, "from the boat"),
            None => (self.eye.centre, "from here"),
        };
        let ui = &mut self.views;
        let row = |name: String, what: &str, at: crate::geo::LatLon| {
            let nm = crate::geo::distance_m(near, at) / crate::geo::METRES_PER_NM;
            let about = if nm < 10.0 { format!("{what} · {nm:.1} NM {from}") } else { format!("{what} · {nm:.0} NM {from}") };
            crate::render::ui::PlaceRow { name, about, at }
        };
        ui.search.results = match crate::geo::parse_latlon(&ui.search.query) {
            Some(at) => vec![row(crate::geo::format_latlon(at.lat, at.lon), "Position", at)],
            None => {
                let found = self.place_names.find(&ui.search.query, near);
                found.into_iter().map(|p| row(p.name, &p.kind, p.at)).collect()
            }
        };
        self.needs_redraw = true;
    }

    pub(crate) fn machine_fingerprint() -> Option<crate::shop::Fingerprint> {
        crate::decrypt::ChartDecryptor::new("license")
            .ok()
            .and_then(|d| crate::shop::Fingerprint::load(d.fpr_path()).ok())
    }

    /// Sign in, sending this machine's fingerprint so the listing can say which
    /// charts are usable here rather than merely owned.
    pub(crate) fn shop_sign_in(&mut self, email: String, password: String) {
        let fingerprint = Self::machine_fingerprint();
        self.views.shop.warning = if fingerprint.is_none() {
            "No chart licence found on this machine; charts can be listed but not \
             assigned here."
                .into()
        } else {
            String::new()
        };
        self.shop_send(crate::shop::service::Request::SignIn {
            email,
            password,
            fingerprint,
        });
    }

    /// Drain the shop worker into the panel.
    pub(crate) fn poll_shop(&mut self) {
        // The first time the shop is opened, carry on with a remembered
        // session rather than asking for the password again.
        let open = self.views.shop.open;
        if !open {
            // Closing the window is how to try again after the shop could not
            // be reached.
            self.shop_resume_tried = false;
        }
        let signed_in = self.views.shop.signed_in || self.views.shop.busy;
        if open && !signed_in && !self.shop_resume_tried {
            self.shop_resume_tried = true;
            if let Some((username, key)) = Self::load_shop_session() {
                self.views.shop.email = username.clone();
                self.views.shop.remember = true;
                self.views.shop.busy = true;
                self.shop_remember = true;
                let fingerprint = Self::machine_fingerprint();
                self.shop_send(crate::shop::service::Request::Resume {
                    username,
                    key,
                    fingerprint,
                });
            }
        }
        let mut reload_after_install = false;
        self.poll_shop_events(&mut reload_after_install);
        // The new cells are drawn now, not after a restart; the view stays
        // where the user left it.
        if reload_after_install {
            self.refresh_installed();
            if let Some(dir) = self.chart_root.clone() {
                self.start_chart_folder_load(dir, true);
            }
        }
    }

    pub(crate) fn poll_shop_events(&mut self, reload_after_install: &mut bool) {
        use crate::shop::service::Event;
        let Some(shop) = self.shop.as_ref() else { return };
        let ui = &mut self.views;
        for event in shop.poll() {
            match event {
                Event::Status(text) => ui.shop.status = text,
                Event::SignedIn { system_name, unknown } => {
                    ui.shop.signed_in = true;
                    ui.shop.machine_unknown = unknown;
                    ui.shop.system_name = system_name;
                    ui.shop.password.clear();
                }
                Event::Charts { charts, systems } => {
                    // Key each listed chart to what is on disk. Without this
                    // the panel cannot say which edition is held, and a lapsed
                    // subscription has nothing to ask the shop for except the
                    // current edition — which is the one it will not grant.
                    let root = self.chart_root.clone().unwrap_or_else(|| "charts".into());
                    ui.shop.installed = match_installed(&charts, &root);
                    ui.shop.charts = charts;
                    ui.shop.systems = systems;
                    ui.shop.busy = false;
                    ui.shop.status = String::new();
                }
                Event::Session { username, key } => {
                    if self.shop_remember {
                        Self::save_shop_session(&username, &key);
                    }
                }
                Event::ResumeFailed { why, refused } => {
                    ui.shop.busy = false;
                    ui.shop.status = if refused {
                        Self::forget_shop_session();
                        format!("Please sign in again ({why}).")
                    } else {
                        format!("{why}. Still remembered: close and reopen Charts to try again.")
                    };
                }
                Event::SignedOut => {
                    ui.shop.signed_in = false;
                    ui.shop.charts.clear();
                    ui.shop.system_name = None;
                    ui.shop.busy = false;
                    ui.shop.status = String::new();
                }
                Event::Progress {
                    chart_id,
                    done,
                    total,
                } => {
                    // The shop's answer to the request ended its own wait.
                    ui.shop.busy = true;
                    ui.shop.grants.insert(
                        chart_id,
                        if total > 0 {
                            format!("{} of {} MB", done / 1_000_000, total / 1_000_000)
                        } else {
                            format!("{} MB", done / 1_000_000)
                        },
                    );
                }
                Event::Installed { chart_id, summary } => {
                    ui.shop.grants.insert(chart_id, format!("installed: {summary}"));
                    ui.shop.busy = false;
                    ui.shop.status = format!("Installed{LOADING}");
                    *reload_after_install = true;
                }
                Event::Grant { chart_id, summary } => {
                    ui.shop.grants.insert(chart_id, summary);
                    ui.shop.busy = false;
                    ui.shop.status = String::new();
                }
                Event::SessionOver(why) => {
                    Self::forget_shop_session();
                    ui.shop.signed_in = false;
                    ui.shop.busy = false;
                    ui.shop.status = format!("Please sign in again ({why}).");
                }
                Event::Failed(text) => {
                    ui.shop.busy = false;
                    ui.shop.status = text;
                }
            }
            self.needs_redraw = true;
        }
    }

    /// Request that the next rendered frame be saved to `path` as a PNG (headless capture).
    /// Whether any o-charts cell is in the catalogue on screen.
    pub fn licensed_charts_loaded(&self) -> bool {
        self.catalog.as_ref().is_some_and(|c| {
            c.charts.iter().any(|i| crate::shop::eula::is_licensed_cell(&i.path))
        })
    }
}
