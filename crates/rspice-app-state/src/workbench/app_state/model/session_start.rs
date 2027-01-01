//! The model a new session starts with.

use super::super::sim_setup::SimSetupState;
use super::Model;

impl Model {
    /// The model a new session starts with: the bootstrapped project, showing
    /// its active schematic, with the default simulation setup and no model
    /// file.
    pub fn session_start() -> Self {
        let mut library_manager = crate::state::LibraryManager::with_primitives();
        let mut workspace = crate::state::ProjectWorkspace::new_bootstrapped(&mut library_manager);
        let schematic = workspace
            .active_schematic()
            .map(|source| source.clone_editor())
            .unwrap_or_default();
        workspace.save_active_schematic(&schematic);
        let sim_setup = SimSetupState::new();
        if let Ok(plan) = sim_setup.stable_analysis_plan() {
            workspace.content.migrate_active_plan_data(plan.id());
        }
        Model {
            schematic,
            simulation: crate::state::SimulationState::default(),
            design_execution_epoch: 0,
            active_schematic_epoch: 0,
            project_design_history: Default::default(),
            design_checks: Default::default(),
            diagnostics: Default::default(),
            sim_setup,
            analysis_lifecycle_status: Default::default(),
            log_buffer: crate::diagnostics::LogBuffer::default(),
            notices: Default::default(),
            netlist_artifacts: Box::default(),
            library_manager,
            workspace,
            project_open: Default::default(),
            model_library_manager: crate::workbench::workspace::default_model_library_manager(),
            preferences: Default::default(),
            safe_mode: crate::state::write_policy::LocalSafeModeState::default(),
            live: crate::state::write_policy::LiveEditing::default(),
            recorded_sync_failures: Default::default(),
            frame_sync: Default::default(),
            held_projection: Default::default(),
            kept_excitations: Default::default(),
            kept_listing: Default::default(),
            stimulus_uses_memo: Default::default(),
            parts_index_memo: Default::default(),
            library_folder_reading: Default::default(),
            model_lookup_memo: Default::default(),
            test_followers_memo: Default::default(),
            veriloga_compile_log: Default::default(),
            run_compiled_modules: Vec::new(),
            table_files: Default::default(),
            sections_in_effect_memo: Default::default(),
            nominal_memo: Default::default(),
            swept_rows_memo: Default::default(),
            variable_uses_memo: Default::default(),
            field_values_memo: Default::default(),
            section_clashes_memo: Default::default(),
            shared_names_memo: Default::default(),
            unsaved_pin_renames: Default::default(),
            unsaved_library_operations: Default::default(),
            symbol_in_place_layout: None,
            generated_symbol_ports: Default::default(),
            sheets_in_step: Default::default(),
            hand_drawn_symbol_ports: Default::default(),
            model_files_on_disk: Default::default(),
            library_files: Default::default(),
            unsaved_model_edit: None,
            recovered_model_edit: None,
        }
    }
}
