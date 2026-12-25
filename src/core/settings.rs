//! The settings file.

use super::Core;

/// Set when any part of the settings file could not be read, for the user to
/// be told once there is a window: the draft and the alarm limits are in it.
pub(crate) static SETTINGS_UNREADABLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// One key of the settings file: its default when it is not there, an error
/// when it is and cannot be read.
pub(crate) fn section_of<T: Default + serde::de::DeserializeOwned>(text: &str, key: &str) -> serde_json::Result<T> {
    let mut all: serde_json::Value = serde_json::from_str(text)?;
    match all.get_mut(key) {
        Some(part) => serde_json::from_value(part.take()),
        None => Ok(T::default()),
    }
}

/// The chart folder a settings file names, if it names one.
pub(crate) fn chart_folder_in_settings(text: &str) -> Option<std::path::PathBuf> {
    #[derive(serde::Deserialize)]
    struct Persisted {
        charts: crate::render::ui::ChartFolderView,
    }
    let p: Persisted = serde_json::from_str(text).ok()?;
    let chosen = p.charts.chosen.trim();
    // A folder remembered from before the rename may have moved with the
    // rest of Manx's files.
    (!chosen.is_empty()).then(|| crate::paths::moved(std::path::Path::new(chosen)))
}

impl Core {
    /// The folder the last session was using, if it is still there.
    ///
    /// Read straight from the settings file rather than through the UI, because
    /// `main` needs it before there is a window to hold a UI at all.
    pub fn remembered_chart_folder() -> Option<std::path::PathBuf> {
        // A folder on a memory stick that is no longer plugged in must not
        // stop the plotter starting.
        Self::saved_chart_folder().filter(|dir| dir.is_dir())
    }

    /// The folder the settings file names, whether or not it is there now.
    ///
    /// This, not [`remembered_chart_folder`](Self::remembered_chart_folder),
    /// is what the settings are seeded with: charts on a stick that mounts
    /// late, or is out for one start, are still the boat's charts. Seeded
    /// only when present, the first setting saved in that session wrote the
    /// folder out of the file for good.
    pub(crate) fn saved_chart_folder() -> Option<std::path::PathBuf> {
        let text = std::fs::read_to_string(Self::settings_path()?).ok()?;
        chart_folder_in_settings(&text)
    }

    pub(crate) fn settings_path() -> Option<std::path::PathBuf> {
        Some(crate::paths::config_dir()?.join("settings.json"))
    }

    /// One part of the settings file, or its defaults.
    pub(crate) fn settings_section<T: Default + serde::de::DeserializeOwned>(key: &str) -> T {
        let Some(path) = Self::settings_path() else { return T::default() };
        let Some(text) = Self::settings_text(&path) else { return T::default() };
        section_of(&text, key).unwrap_or_else(|e| {
            log::warn!("ignoring unreadable {key} settings at {}: {e}", path.display());
            Self::keep_unreadable_settings(&path);
            T::default()
        })
    }

    /// The settings file, if there is one that can be read.
    pub(crate) fn settings_text(path: &std::path::Path) -> Option<String> {
        match std::fs::read_to_string(path) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                log::warn!("ignoring unreadable settings at {}: {e}", path.display());
                Self::keep_unreadable_settings(path);
                None
            }
        }
    }

    /// Settings that could not be read are about to be saved over with
    /// defaults. A copy stays beside them.
    pub(crate) fn keep_unreadable_settings(path: &std::path::Path) {
        let _ = std::fs::copy(path, path.with_extension("json.unreadable"));
        SETTINGS_UNREADABLE.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub(crate) fn save_settings(&mut self) {
        let (true, Some(path)) = (self.settings_loaded, Self::settings_path()) else {
            return;
        };
        let ui = &self.views;
        #[derive(serde::Serialize)]
        struct Persisted<'a> {
            instruments: &'a crate::render::ui::InstrumentView,
            weather: &'a crate::render::ui::WeatherView,
            boat: &'a crate::render::ui::BoatView,
            charts: &'a crate::render::ui::ChartFolderView,
            display: &'a crate::render::ui::DisplayView,
            safety: &'a crate::render::ui_safety::SafetyView,
            logbook: &'a crate::render::ui_logbook::LogView,
            /// o-charts licence agreements accepted on this machine.
            ocharts_eula: Vec<String>,
        }
        // An env override is for this run; the file keeps what the user set.
        let mut instruments = ui.instruments.clone();
        if let Some(ref saved) = self.signalk_override_saved {
            instruments.url = saved.clone();
        }
        let Ok(json) = serde_json::to_string_pretty(&Persisted {
            instruments: &instruments,
            weather: &ui.weather,
            boat: &ui.boat,
            charts: &ui.charts,
            display: &ui.display,
            safety: &ui.safety,
            logbook: &ui.logbook,
            ocharts_eula: crate::shop::eula::accepted_ids(),
        }) else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(e) = crate::paths::write_whole(&path, json.as_bytes()) {
            // Not fatal: the session works, it just will not be remembered.
            log::warn!("could not save settings to {}: {e}", path.display());
            self.views.charts.trouble = format!("The settings could not be saved and will be lost when Manx closes: {e}");
        }
    }

    pub(crate) fn load_settings() -> Option<crate::render::ui::InstrumentView> {
        let path = Self::settings_path()?;
        let text = Self::settings_text(&path)?;
        #[derive(serde::Deserialize)]
        struct Persisted {
            instruments: crate::render::ui::InstrumentView,
        }
        // Current shape first, then the pre-weather file that was the
        // instruments alone — the user keeps their layout across the change.
        let current = crate::render::ui::InstrumentView::upgraded;
        if let Ok(p) = serde_json::from_str::<Persisted>(&text) {
            return Some(current(p.instruments));
        }
        match serde_json::from_str(&text) {
            Ok(v) => Some(current(v)),
            Err(e) => {
                // A settings file from an older build should cost the user
                // their layout, not their session.
                log::warn!("ignoring unreadable settings at {}: {e}", path.display());
                Self::keep_unreadable_settings(&path);
                None
            }
        }
    }

    pub(crate) fn load_weather_settings() -> crate::render::ui::WeatherView {
        let mut weather: crate::render::ui::WeatherView = Self::settings_section("weather");
        // A polar chosen before the rename moved with the rest of Manx's
        // files. The router already followed it there; the Boat window went
        // on naming a folder that no longer exists.
        let polar = weather.polar_path.trim();
        if !polar.is_empty() {
            weather.polar_path = crate::paths::moved(std::path::Path::new(polar))
                .display()
                .to_string();
        }
        weather
    }

    pub(crate) fn load_display_settings() -> crate::render::ui::DisplayView {
        let mut display: crate::render::ui::DisplayView = Self::settings_section("display");
        // The angle a twist left is not kept, so neither is the mode.
        if display.chart_up == crate::render::ui::ChartUp::Free {
            display.chart_up = crate::render::ui::ChartUp::North;
        }
        display
    }

    pub(crate) fn load_logbook_settings() -> crate::render::ui_logbook::LogView {
        Self::settings_section("logbook")
    }

    pub(crate) fn load_safety_settings() -> crate::render::ui_safety::SafetyView {
        Self::settings_section("safety")
    }

    /// The windows as they were left: their settings, and nothing open.
    pub(crate) fn load_views() -> crate::render::ui::Views {
        crate::render::ui::Views {
            // Whatever was arranged last time, or the four readings a plotter
            // is expected to answer without being asked.
            instruments: Self::load_settings().unwrap_or_default(),
            weather: Self::load_weather_settings(),
            boat: Self::load_boat_settings(),
            display: Self::load_display_settings(),
            safety: Self::load_safety_settings(),
            logbook: Self::load_logbook_settings(),
            ..Default::default()
        }
    }

    pub(crate) fn load_boat_settings() -> crate::render::ui::BoatView {
        Self::settings_section("boat")
    }
}

#[cfg(test)]
mod chart_folder_tests {
    use super::chart_folder_in_settings;

    /// A part that cannot be read is an error, so that it is kept and said,
    /// not taken for one that was never saved.
    #[test]
    fn an_unreadable_part_of_the_settings_is_not_an_absent_one() {
        use super::section_of;
        assert_eq!(section_of::<u32>(r#"{"a": 7}"#, "a").unwrap(), 7);
        assert_eq!(section_of::<u32>(r#"{"a": 7}"#, "b").unwrap(), 0);
        assert!(section_of::<u32>(r#"{"a": "seven"}"#, "a").is_err());
        assert!(section_of::<u32>(r#"{"a": 7"#, "a").is_err());
    }

    /// Charts on a stick that is not plugged in are still the boat's
    /// charts: the folder is read from the settings whether or not it is
    /// there, so that the next save writes it back instead of dropping it.
    #[test]
    fn a_chart_folder_that_is_not_there_is_still_the_remembered_one() {
        let gone = "/Volumes/no-such-stick-7c1e/charts";
        assert!(!std::path::Path::new(gone).exists());
        let text = format!(r#"{{"charts":{{"chosen":"{gone}"}}}}"#);
        assert_eq!(chart_folder_in_settings(&text), Some(std::path::PathBuf::from(gone)));
        // No folder chosen yet is no folder, not the current directory.
        assert_eq!(chart_folder_in_settings(r#"{"charts":{"chosen":"  "}}"#), None);
        assert_eq!(chart_folder_in_settings("not json"), None);
    }
}
