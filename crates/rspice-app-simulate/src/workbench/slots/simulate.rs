//! The simulate feature's dialogs: the analysis plan's removal review; and
//! the Simulation and Verification Studios' session: their pages,
//! selections, drafts and filters, and the Jobs manager's review context.

/// What the simulate feature keeps between frames.
#[derive(Debug, Clone)]
pub struct SimulateState {
    /// Destructive review for removing one record from the analysis plan —
    /// an analysis, a design variable or a saved output —
    /// raised only where removal orphans something.
    pub plan_removal_review: crate::workbench::app::dialogs::plan_removal::PlanRemovalReview,
    /// Why a removal the plan will not perform was refused before it was
    /// staged. The review above asks; this one only states.
    pub plan_removal_refusal: crate::workbench::app::dialogs::plan_removal::PlanRemovalRefusal,

    pub verification_page: crate::state::VerificationPage,
    /// Selected Simulation Studio setup route.
    pub simulation_page: crate::state::SimulationPage,
    pub verification: Box<crate::workbench::state::VerificationSessionState>,
    /// Stable analysis instance whose configuration is shown in the plan.
    pub active_analysis_instance: Option<crate::product::AnalysisInstanceId>,
    pub analysis_list: crate::workbench::surfaces::simulate::AnalysisListState,
    /// The tests list: its selection, the name being typed into a row and
    /// what the last checks found in each test.
    pub tests_list: crate::workbench::surfaces::simulate::TestsListState,
    /// Device-local Simulation Studio viewport. Keeping this outside egui's
    /// transient widget memory prevents a committed form edit from snapping
    /// the editor back to the top when the selected instance is rebuilt.
    pub simulation_surface_scroll_y: f32,
    /// The list that [`Self::simulation_surface_scroll_y`] scrolls.
    pub simulation_surface_list: Option<egui::Id>,
    /// One-frame correction for structural edits above the stacked analysis
    /// editor. It is consumed after egui reports the current ScrollArea offset.
    pub simulation_surface_pending_scroll_delta_y: f32,
    /// Screen-space top edge of the selected analysis form immediately before
    /// a stacked structural edit, and the analysis it was measured on. The
    /// next frame measures the actual displaced position so scroll
    /// compensation follows egui's rendered geometry and status-message
    /// height changes cannot move the editable controls. Another analysis's
    /// form is not a displacement of this one, so a new selection is never
    /// scrolled by the difference between the two forms' headers.
    pub simulation_surface_editor_anchor_y: Option<(crate::product::AnalysisInstanceId, f32)>,
    /// Active Simulation Studio transaction. Drafts are runtime-only and are
    /// committed atomically by the dialog's primary action.
    pub simulation_workflow: Option<crate::workbench::state::SimulationWorkflowDialog>,
    /// The Simulate field that has the keyboard and has not committed yet.
    pub open_draft: Option<crate::workbench::state::OpenDraft>,
    /// The field of an analysis's form a followed finding is about, by the
    /// label the form draws it under: the form puts it in view and gives it
    /// the keyboard the next time it draws that analysis.
    pub focus_field: Option<(crate::product::AnalysisInstanceId, String)>,
    /// The name the analysis form's Name field last had refused, for which
    /// analysis, and why: the field keeps the name and states why under
    /// itself until the name changes.
    pub refused_name: Option<(crate::product::AnalysisInstanceId, String, String)>,
    /// The analysis editor's advanced-option sections the reader opened, by
    /// heading. Each starts closed, and one opened stays open on every
    /// analysis that has it.
    pub open_option_sections: std::collections::BTreeSet<&'static str>,
    /// The analysis form changed the plan in the frame it last drew. A frame
    /// that edits the plan drops every check started in it, so a command that
    /// commits the open field first waits for the next frame.
    pub form_committed: bool,
    /// What the WAV files' table of each transient holds typed, opened or
    /// refused.
    pub wave_files: crate::workbench::surfaces::simulate::WaveFileTables,
    /// The circuit's periodic sources, which some analyses name: the list
    /// last read for the open test, and the reading of the next one.
    pub periodic_sources: crate::workbench::surfaces::simulate::PeriodicSources,
    /// The page the reader asked for in Simulate's or Verify's navigator,
    /// until the field being typed in has let go.
    pub asked_page: Option<crate::workbench::surfaces::simulate::AskedPage>,
    /// The Connect rules page: the cell of the run's block open for entry
    /// and those it refused. Runtime-only.
    pub connect_rules: crate::workbench::surfaces::simulate::page_connect_rules::ConnectRulesPage,
    /// Selected specification row in the verification matrix, by exact
    /// measurement name. That name is the specification's identity — it is the
    /// key the limit is joined to a result by, and it is unique within a plan.
    /// A row index would silently re-point at a different requirement when the
    /// specification editor, which owns authoring, removes or reorders one.
    ///
    /// The field name differs from the older `selected_spec` deliberately: that
    /// key held an index, and leaving it unread is what makes an older project
    /// start with no selection instead of resolving one to the wrong row.
    pub selected_specification: Option<String>,
    /// Selected design-variable row on the Simulation Studio variables page,
    /// by exact name. Names are unique within a plan, and a name survives the
    /// registry being reordered where a row index would not.
    pub selected_design_variable: Option<String>,
    /// Selected saved-output row on the outputs page, by exact name.
    pub selected_saved_output: Option<String>,
    /// The Stimuli page: each test's selected rows and the menu or select up
    /// on it. Runtime-only.
    pub stimuli: crate::workbench::surfaces::simulate::page_excitations::StimuliPage,
    /// Selected run-set dimension on the PVT, sweeps & variation page, by its
    /// stable identity. Identities survive reordering, which is a command the
    /// page offers, where a position would not.
    pub selected_run_set_dimension: Option<String>,
    /// The Corners & sweeps page: its two tables, the cell open for entry and
    /// the expansion of the declared space. Runtime-only: a half-typed cell
    /// must never be restored as a declared run space.
    /// Boxed, as each page over a kilobyte is, so the slot stays within its
    /// stack budget.
    pub run_set: Box<crate::workbench::surfaces::simulate::page_runset::RunSetPage>,
    /// The Variables page: its table, the cell open for entry and the rows
    /// as drawn. Runtime-only: a half-typed cell is never plan data.
    pub variables: crate::workbench::surfaces::simulate::page_variables::VariablesPage,
    /// The Options page: the field it last refused and its two grids.
    /// Runtime-only: a refused value is never plan data.
    pub options: Box<crate::workbench::surfaces::simulate::page_solver::OptionsPage>,
    /// The Outputs page: its table, the cell open for entry and the rows as
    /// drawn. Runtime-only: a half-typed cell is never plan data.
    pub outputs: crate::workbench::surfaces::simulate::page_outputs::OutputsPage,
    /// The Models page: its table and the menu up on it. Runtime-only.
    pub models: crate::workbench::surfaces::simulate::page_models::ModelsPage,
    /// Design's Setup page: the analysis open in place, the selected row and
    /// the value being typed. Runtime-only, like the pages it stands for.
    pub setup_panel: Box<crate::workbench::docks::setup_panel::SetupPanelState>,
}

impl SimulateState {
    /// The open project is being replaced or closed: what its fields still
    /// hold typed, or refused, the cells open for entry and what a check
    /// found in each test were its tests'.
    /// The next project may have a test of the same identity, a copy of this
    /// one for example, and must not show them.
    pub fn on_project_changed(&mut self) {
        self.open_draft = None;
        self.focus_field = None;
        self.refused_name = None;
        self.wave_files = Default::default();
        self.periodic_sources.forget();
        self.tests_list = Default::default();
        self.connect_rules = Default::default();
        *self.run_set = Default::default();
        self.variables = Default::default();
        *self.options = Default::default();
        self.outputs = Default::default();
        *self.setup_panel = Default::default();
        self.verification.checks_soa_draft = None;
        self.verification.specification_draft = None;
        self.verification.reference_edit = None;
    }
}

/// Written out because the plan opens on the transient analysis, not on the
/// first row a derived default would pick.
impl Default for SimulateState {
    fn default() -> Self {
        Self {
            plan_removal_review: Default::default(),
            plan_removal_refusal: Default::default(),
            verification_page: crate::state::VerificationPage::Specifications,
            simulation_page: crate::state::SimulationPage::Analyses,
            verification: Default::default(),
            active_analysis_instance: None,
            analysis_list: Default::default(),
            tests_list: Default::default(),
            simulation_surface_scroll_y: 0.0,
            simulation_surface_list: None,
            simulation_surface_pending_scroll_delta_y: 0.0,
            simulation_surface_editor_anchor_y: None,
            simulation_workflow: None,
            open_draft: None,
            focus_field: None,
            refused_name: None,
            open_option_sections: Default::default(),
            form_committed: false,
            wave_files: Default::default(),
            periodic_sources: Default::default(),
            asked_page: None,
            connect_rules: Default::default(),
            selected_specification: None,
            selected_design_variable: None,
            selected_saved_output: None,
            stimuli: Default::default(),
            selected_run_set_dimension: None,
            run_set: Default::default(),
            variables: Default::default(),
            options: Default::default(),
            outputs: Default::default(),
            models: Default::default(),
            setup_panel: Default::default(),
        }
    }
}
