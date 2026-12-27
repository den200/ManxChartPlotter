//! What is already on disk, and which shop chart it belongs to.
//!
//! The shop knows what an account owns; only the filesystem knows what has
//! actually been fetched. Matching the two is what lets Manx say "you hold
//! edition 2025/1-20" — and, for a lapsed subscription, what lets it ask for
//! that edition rather than one the licence never covered.

use std::path::{Path, PathBuf};

use super::types::Edition;

/// A chart set found on disk.
#[derive(Debug, Clone, PartialEq)]
pub struct InstalledSet {
    /// The set's family, without the edition: `oeuSENC-DK`.
    pub stem: String,
    /// The edition, read from the set's own `ChartList.XML`.
    pub edition: Edition,
    pub path: PathBuf,
}

/// The family a chart set name belongs to, dropping the edition and anything
/// after it: `oeuSENC-DK-2025-1-20-base-macbook` → `oeuSENC-DK`.
///
/// o-charts names both its directories and its download URLs this way, so the
/// same rule keys an installed directory to the shop's listing. The edition
/// always starts with a four-digit year, which is the only stable boundary —
/// the trailing parts vary (`base`, `update`, the system name) and the leading
/// ones differ per product (`oeuSENC`, `oeSENC`, `oeRNC`).
pub fn set_stem(name: &str) -> Option<String> {
    let segment = name
        .rsplit('/')
        .find(|s| s.contains("SENC") || s.contains("RNC"))?;
    let mut head = Vec::new();
    for part in segment.split('-') {
        if part.len() == 4 && part.chars().all(|c| c.is_ascii_digit()) {
            break;
        }
        head.push(part);
    }
    (!head.is_empty()).then(|| head.join("-"))
}

/// Read the edition a chart set declares.
///
/// `ChartList.XML` carries `<Edition>2025/1-20</Edition>` in the shop's own
/// wording, which beats parsing the directory name: the directory can be
/// renamed, and the file cannot without breaking the set.
fn edition_of(dir: &Path) -> Option<Edition> {
    let xml = std::fs::read_to_string(dir.join("ChartList.XML")).ok()?;
    let open = xml.find("<Edition>")? + "<Edition>".len();
    let close = xml[open..].find("</Edition>")? + open;
    let edition = Edition::parse(xml[open..close].trim());
    edition.is_known().then_some(edition)
}

/// Every chart set under `root`, plus `root` itself if it is one.
///
/// Both cases are real: Manx is usually pointed at a directory of chart
/// sets, but pointing it straight at a single set is the quickest way to open
/// one chart and is what the command line invites.
pub fn scan(root: &Path) -> Vec<InstalledSet> {
    let mut out = Vec::new();
    let mut consider = |dir: &Path| {
        if let (Some(name), Some(edition)) = (
            dir.file_name().and_then(|n| n.to_str()),
            edition_of(dir),
        ) {
            if let Some(stem) = set_stem(name) {
                out.push(InstalledSet {
                    stem,
                    edition,
                    path: dir.to_path_buf(),
                });
            }
        }
    };

    consider(root);
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                consider(&path);
            }
        }
    }
    out
}

/// The chart sets in a folder that is opened as charts, the newest edition
/// last: the folder itself, and the ones the shop installed into it, which
/// each have a folder of their own.
///
/// An update holds only the cells that changed, so older sets still count;
/// but not those older than a complete set of the same charts, whose cells
/// may since have been withdrawn.
pub fn sets_in(dir: &Path) -> Vec<PathBuf> {
    let inside = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path());
    // A name with a dot in front is a set still being unpacked.
    let hidden = |p: &Path| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.'));
    let mut sets: Vec<(Option<Edition>, PathBuf)> = std::iter::once(dir.to_path_buf())
        .chain(inside.filter(|p| p.is_dir() && !hidden(p)))
        .filter(|p| cells_of(p).next().is_some())
        .map(|p| (edition_of(&p), p))
        .collect();
    sets.sort();
    let named = |p: &Path| p.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let superseded = |edition: &Option<Edition>, path: &Path| {
        set_stem(&named(path)).is_some_and(|stem| {
            sets.iter().any(|(e, p)| {
                let name = named(p);
                e > edition && name.contains("-base") && set_stem(&name).is_some_and(|s| s.eq_ignore_ascii_case(&stem))
            })
        })
    };
    sets.iter().filter(|(e, p)| !superseded(e, p)).map(|(_, p)| p.clone()).collect()
}

/// The o-charts cells to use in a chart folder: of a cell that is there more
/// than once, the one of the newest edition.
pub fn cells_in(dir: &Path) -> Vec<PathBuf> {
    let mut cells = std::collections::BTreeMap::new();
    for cell in sets_in(dir).iter().flat_map(|set| cells_of(set)) {
        cells.insert(cell.file_stem().unwrap_or_default().to_ascii_uppercase(), cell);
    }
    cells.into_values().collect()
}

fn cells_of(set: &Path) -> impl Iterator<Item = PathBuf> {
    let files = std::fs::read_dir(set).into_iter().flatten().flatten().map(|e| e.path());
    files.filter(|p| super::eula::is_licensed_cell(p))
}

/// The newest edition installed for a given family.
pub fn newest_for(sets: &[InstalledSet], stem: &str) -> Option<Edition> {
    sets.iter()
        .filter(|s| s.stem.eq_ignore_ascii_case(stem))
        .map(|s| s.edition)
        .max()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_set_name_reduces_to_its_family() {
        assert_eq!(
            set_stem("oeuSENC-DK-2025-1-20-base-macbook").as_deref(),
            Some("oeuSENC-DK")
        );
        // The same rule on a shop URL, which is why it is one rule.
        assert_eq!(
            set_stem("https://o-charts.org/x/oeSENC-PL-2020/44-2-base.zip").as_deref(),
            Some("oeSENC-PL")
        );
        assert_eq!(set_stem("oeRNC-CRBeast-2021").as_deref(), Some("oeRNC-CRBeast"));
        // Already bare.
        assert_eq!(set_stem("oeuSENC-DK").as_deref(), Some("oeuSENC-DK"));
        // Not a chart set at all.
        assert_eq!(set_stem("Downloads"), None);
        assert_eq!(set_stem(""), None);
    }

    fn write_set(root: &Path, name: &str, edition: &str) -> PathBuf {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("ChartList.XML"),
            format!("<chartList><Chart><Edition>{edition}</Edition></Chart></chartList>"),
        )
        .unwrap();
        dir
    }

    fn put(set: &Path, files: &[&str]) {
        for f in files {
            std::fs::write(set.join(f), b"x").unwrap();
        }
    }

    /// Charts bought in Manx land in a folder of their own inside the chart
    /// folder, an update in another. Each cell is used once, the newest, and
    /// a complete new set takes the place of what was there before it.
    #[test]
    fn the_newest_copy_of_each_cell_is_used_wherever_it_landed() {
        let tmp = tempfile::tempdir().unwrap();
        let used = || {
            let mut names: Vec<_> = cells_in(tmp.path())
                .iter()
                .map(|p| p.strip_prefix(tmp.path()).unwrap().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };
        assert!(used().is_empty());
        put(tmp.path(), &["OC-1.oesu"]);
        assert_eq!(used(), ["OC-1.oesu"]);

        let base = write_set(tmp.path(), "oeuSENC-DK-2025-1-20-base-boat", "2025/1-20");
        put(&base, &["OC-1.oesu", "OC-2.oesu", "OC-3.oesu"]);
        let update = write_set(tmp.path(), "oeuSENC-DK-2025-1-9-update-boat", "2025/1-24");
        put(&update, &["OC-2.oesu"]);
        let unfinished = write_set(tmp.path(), ".oeuSENC-DK-2026-1-1-base-boat.installing", "2026/1-1");
        put(&unfinished, &["OC-1.oesu"]);
        let in_base = |n: &str| format!("oeuSENC-DK-2025-1-20-base-boat/OC-{n}.oesu");
        assert_eq!(used(), [in_base("1"), in_base("3"), "oeuSENC-DK-2025-1-9-update-boat/OC-2.oesu".into()]);

        // The next complete set no longer has cell 3: withdrawn.
        let next = write_set(tmp.path(), "oeuSENC-DK-2026-1-1-base-boat", "2026/1-1");
        put(&next, &["OC-1.oesu", "OC-2.oesu"]);
        let other = write_set(tmp.path(), "oeuSENC-NO-2024-1-1-base-boat", "2024/1-1");
        put(&other, &["OC-9.oesu"]);
        let in_next = |n: &str| format!("oeuSENC-DK-2026-1-1-base-boat/OC-{n}.oesu");
        assert_eq!(used(), [in_next("1"), in_next("2"), "oeuSENC-NO-2024-1-1-base-boat/OC-9.oesu".into()]);
    }

    /// The same cell has another key in each edition; the one that goes with
    /// the cell that is used is the one to have.
    #[test]
    fn each_cell_gets_the_key_from_its_own_set() {
        let tmp = tempfile::tempdir().unwrap();
        let keys = |set: &Path, name: &str, of: &[(&str, &str)]| {
            let rows: String =
                of.iter().map(|(c, k)| format!("<Chart><FileName>{c}</FileName><RInstallKey>{k}</RInstallKey></Chart>")).collect();
            std::fs::write(set.join(name), format!("<keyList>{rows}</keyList>")).unwrap();
        };
        let base = write_set(tmp.path(), "oeuSENC-DK-2025-1-20-base-boat", "2025/1-20");
        put(&base, &["OC-1.oesu", "OC-2.oesu", "OC-3.oesu"]);
        keys(&base, "set.XML", &[("OC-1", "old1"), ("OC-2", "old2"), ("OC-3", "old3")]);
        // Unpacked over the set itself, with its keys beside the first ones.
        keys(&base, "set-keys-002.XML", &[("OC-3", "new3")]);
        let update = write_set(tmp.path(), "oeuSENC-DK-2025-1-24-update-boat", "2025/1-24");
        put(&update, &["OC-2.oesu"]);
        keys(&update, "set.XML", &[("OC-1", "not in this set"), ("OC-2", "new2")]);
        let mut store = crate::decrypt::KeyStore::new();
        store.load_chart_folder(tmp.path()).unwrap();
        let found: Vec<_> = ["OC-1", "OC-2", "OC-3"].iter().map(|c| store.lookup(c).unwrap()).collect();
        assert_eq!(found, ["old1", "new2", "new3"]);
    }

    #[test]
    fn sets_are_found_under_a_root_and_as_the_root() {
        let tmp = tempfile::tempdir().unwrap();
        write_set(tmp.path(), "oeuSENC-DK-2025-1-20-base-macbook", "2025/1-20");
        write_set(tmp.path(), "oeuSENC-NO-2026-2-3-base-macbook", "2026/2-3");
        std::fs::create_dir_all(tmp.path().join("not-a-chart-set")).unwrap();

        let found = scan(tmp.path());
        assert_eq!(found.len(), 2, "{found:?}");
        assert_eq!(
            newest_for(&found, "oeuSENC-DK"),
            Some(Edition::parse("2025/1-20"))
        );
        assert_eq!(newest_for(&found, "oeuSENC-XX"), None);

        // Pointed straight at one set, as the command line invites.
        let one = scan(&tmp.path().join("oeuSENC-DK-2025-1-20-base-macbook"));
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].edition, Edition::parse("2025/1-20"));
    }

    #[test]
    fn the_newest_edition_wins_when_two_are_installed() {
        let tmp = tempfile::tempdir().unwrap();
        write_set(tmp.path(), "oeuSENC-DK-2025-1-20-base-macbook", "2025/1-20");
        write_set(tmp.path(), "oeuSENC-DK-2025-1-24-base-macbook", "2025/1-24");
        let found = scan(tmp.path());
        assert_eq!(
            newest_for(&found, "oeuSENC-DK"),
            Some(Edition::parse("2025/1-24"))
        );
    }

    #[test]
    fn a_directory_without_a_chart_list_is_not_a_chart_set() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("oeuSENC-DK-2025-1-20-base")).unwrap();
        assert!(scan(tmp.path()).is_empty());
    }
}
