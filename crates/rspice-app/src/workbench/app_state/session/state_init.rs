//! Building the default session.
//!
//! The initial [`AppState`], and the default model library and analysis
//! viewers behind it; and the state a launch starts from.

use super::session_store::tab_at_start;
use crate::workbench::app_state::AppState;
use rspice_app_results::workbench::app_state::session::calculator::CalculatorPanel;
use rspice_app_results::workbench::app_state::viewer_capabilities::AnalysisWorkspaceState;
use rspice_app_services::workbench::lifecycle::durable_records;
use rspice_app_settings::workbench::app_state::session::preferences_file::PreferencesStore;
use rspice_app_state::diagnostics::{LogSeverity, LogSource};

impl AppState {
    /// The state a launch starts from: the stored session, with the
    /// preferences file read over it. The desktop keeps the session, and the
    /// record its windows share, beside the preferences.
    pub(in crate::workbench) fn restore_with_preferences_file(
        storage: Option<&dyn eframe::Storage>,
    ) -> Self {
        let store = PreferencesStore::production();
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(PreferencesStore::File(preferences)) = &store
            && let Some(folder) = preferences.parent()
        {
            return Self::restore_from_folder(folder);
        }
        Self::restore_with_store(storage, store)
    }

    /// [`Self::restore_with_preferences_file`] for the settings in `folder`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn restore_from_folder(folder: &std::path::Path) -> Self {
        use rspice_app_services::services::open_windows::{OpenWindow, session_file};
        use rspice_app_settings::workbench::app_state::session::preferences_file::FILE_NAME;

        let (window, found) = OpenWindow::start(folder);
        let mut state = Self::start_from(
            Self::restore_session_file(&session_file(folder)),
            None,
            Some(PreferencesStore::File(folder.join(FILE_NAME))),
        );
        state.platform.recent_files = found.recent_files;
        state.platform.open_window = Some(window);
        state.platform.left_open = found.left_open;
        if !found.not_kept.is_empty() {
            state.model.report_warning(
                "Not everything was kept when RSpice last closed",
                found.not_kept.join(" "),
            );
        }
        state
    }

    pub fn restore_with_store(
        storage: Option<&dyn eframe::Storage>,
        store: Option<PreferencesStore>,
    ) -> Self {
        let restored = storage.and_then(|storage| {
            if durable_records::browser_records().is_some() {
                Self::restore_tab_session(storage, &tab_at_start())
            } else {
                Self::restore_eframe_session(storage)
            }
        });
        Self::start_from(restored, storage, store)
    }

    fn start_from(
        restored: Option<Self>,
        storage: Option<&dyn eframe::Storage>,
        store: Option<PreferencesStore>,
    ) -> Self {
        let first_start = restored.is_none();
        let mut state = restored.unwrap_or_default();
        // The browser keeps the session's runs apart from it, in its durable
        // records.
        if durable_records::browser_records().is_some() {
            state.platform.tab_session = tab_at_start();
            state.restore_browser_project(storage);
            state.restore_browser_runs(storage);
        }
        // A first start on an empty sheet opens the Design side panel on the
        // component shelf, the parts a new drawing begins with, where the
        // Navigator would show an empty tree. A later start keeps the tab the
        // reader left in front.
        if first_start && state.model.schematic.document().components.is_empty() {
            state.design.show_component_shelf();
        }
        match store {
            Some(store) => state.preferences_file_parts().bind_preferences_file(store),
            None => {
                state.record(
                    LogSeverity::Warning,
                    LogSource::Studio,
                    "This system reports no folder for user settings, so preferences are kept \
                     with the session only.",
                );
            }
        }
        state
    }
}

pub(in crate::workbench) fn default_analysis_viewers() -> AnalysisWorkspaceState {
    AnalysisWorkspaceState {
        bode_plot_state: rspice_results_ui::bode::BodePlotState::default(),
        eye_diagram_state: rspice_results_ui::eye_diagram::EyeDiagramState::default(),
        fft_state: rspice_results_ui::fft::FftState::default(),
        smith_chart_state: rspice_results_ui::smith_chart::SmithChartState::default(),
        histogram_state: rspice_results_ui::histogram::HistogramState::default(),
        cache_authority: Default::default(),
    }
}

pub(in crate::workbench) fn default_app_state() -> AppState {
    let analysis = default_analysis_viewers();
    let model = rspice_app_state::workbench::app_state::model::Model::session_start();
    let snap_grid_size = model
        .schematic
        .document()
        .document_policy
        .grid_pitch
        .canvas_grid_size();

    let mut state = AppState {
        model,
        shell: Default::default(),
        platform: Box::default(),
        design: Box::default(),
        code: Box::default(),
        simulate: Box::default(),
        project: Box::default(),
        results: Box::default(),
        hardcopy: Box::default(),
        settings: Box::default(),
        cloud: Box::default(),
        sheets: Box::default(),
        models: Box::default(),
        runs: Box::default(),
        workbench: Box::default(),
        shortcut_resolver:
            rspice_app_workbench::workbench::app_state::session::shortcuts::ShortcutResolverState::default(),
    };
    // The slots derive their `Default`; these are the values a new session
    // was always built with, set where they always were.
    state.design.property_registry = rspice_app_design::properties::PropertyEditorSchema::new();
    state.results.calculator_panel = CalculatorPanel::new();
    *state.results.analysis = analysis;
    state.design.schematic_snap.grid_size = snap_grid_size;
    // A first start opens on this untitled project: until it is edited,
    // New project, Close project and Exit have nothing of it to save.
    rspice_app_services::workbench::lifecycle::project_lifecycle::mark_pristine(&mut state);
    state
}

#[cfg(test)]
mod tests {
    use crate::workbench::app_state::AppState;

    /// A first start on an empty sheet shows the parts to place, not an
    /// empty Navigator tree; a start that restores a session keeps the tab it
    /// stored.
    #[test]
    fn a_first_start_opens_the_side_panel_on_the_component_shelf() {
        let first = AppState::restore_with_store(None, None);
        assert!(first.design.component_shelf_shown());

        #[derive(Default)]
        struct MemoryStorage(std::collections::HashMap<String, String>);
        impl eframe::Storage for MemoryStorage {
            fn get_string(&self, key: &str) -> Option<String> {
                self.0.get(key).cloned()
            }
            fn set_string(&mut self, key: &str, value: String) {
                self.0.insert(key.to_owned(), value);
            }
            fn remove_string(&mut self, key: &str) {
                self.0.remove(key);
            }
            fn flush(&mut self) {}
        }

        let mut storage = MemoryStorage::default();
        let mut navigating = AppState::default();
        assert!(!navigating.design.component_shelf_shown());
        navigating.store_session(&mut storage);
        let restored = AppState::restore_with_store(Some(&storage), None);
        assert!(!restored.design.component_shelf_shown());
    }

    #[test]
    fn a_new_session_compiles_no_veriloga_source() {
        let state = super::default_app_state();
        assert!(
            state
                .code
                .source_editing
                .veriloga
                .compiles
                .latest_receipt()
                .is_none(),
            "a new project has no Verilog-A source, so startup compiles none"
        );
    }
}
