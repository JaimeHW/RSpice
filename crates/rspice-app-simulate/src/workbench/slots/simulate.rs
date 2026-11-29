//! The simulate feature's dialogs: the analysis plan's removal review; and
//! the Simulation and Verification Studios' session: their pages,
//! selections, drafts and filters, and the Jobs manager's review context.

/// What the simulate feature keeps between frames.
#[derive(Debug, Clone)]
pub struct SimulateState {
    /// Destructive review for removing one record from the analysis plan —
    /// an analysis, a design variable, a saved output or a capture group —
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
    /// Device-local Simulation Studio viewport. Keeping this outside egui's
    /// transient widget memory prevents a committed form edit from snapping
    /// the editor back to the top when the selected instance is rebuilt.
    pub simulation_surface_scroll_y: f32,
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
    /// The analysis editor's advanced-option sections the reader opened, by
    /// heading. Each starts closed, and one opened stays open on every
    /// analysis that has it.
    pub open_option_sections: std::collections::BTreeSet<&'static str>,
    /// The analysis form changed the plan in the frame it last drew. A frame
    /// that edits the plan drops every check started in it, so a command that
    /// commits the open field first waits for the next frame.
    pub form_committed: bool,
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
    /// Selected capture group on the Save page, by its stable identity.
    ///
    /// By identity rather than by name because the page offers reordering, and
    /// order is this registry's precedence: a position would follow the wrong
    /// group the moment one was raised.
    pub selected_capture_group: Option<crate::product::CaptureGroupId>,
    /// Selected run-set dimension on the PVT, sweeps & variation page, by its
    /// stable identity. Identities survive reordering, which is a command the
    /// page offers, where a position would not.
    pub selected_run_set_dimension: Option<String>,
    /// In-progress edit of the selected dimension's authored value list.
    /// Runtime-only: half-typed values must never be restored as a declared
    /// run space.
    pub run_set_values_draft: Option<(String, String)>,
    /// The Run Set page's expansion of the declared space, kept until what it
    /// was made from changes.
    pub run_set_expansion: crate::workbench::surfaces::simulate::page_runset::RunSetExpansionMemo,
    /// In-progress edit of the selected design variable's expression.
    /// Runtime-only: a partially typed expression must never be restored as
    /// authoritative plan data.
    pub design_variable_expression_draft: Option<String>,
    /// In-progress edit of the selected design variable's inclusive bounds, as
    /// `(minimum, maximum)`. Runtime-only for the same reason as the
    /// expression draft: a half-typed bound is not a bound.
    pub design_variable_bounds_draft: Option<(String, String)>,
    /// In-progress edit of the selected saved output's name. Runtime-only: a
    /// half-typed name must never be restored as the record's identity.
    pub saved_output_name_draft: Option<String>,
    /// In-progress edit of the selected saved output's source expression.
    pub saved_output_expression_draft: Option<String>,
    /// Filter over the saved-output registry on the outputs page.
    ///
    /// Runtime-only, like the drafts above but for a different reason: a
    /// filter narrows what one reader is looking at and changes nothing the
    /// plan holds. Restoring it would reopen the project on someone's partial
    /// reading of the registry and make the missing rows look deleted.
    pub saved_output_filter: String,
    /// Runtime-only Jobs manager review context. Job and run records live in
    /// `SimulationState`; this state owns presentation only.
    pub jobs_manager: crate::workbench::state::JobsManagerState,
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
            simulation_surface_scroll_y: 0.0,
            simulation_surface_pending_scroll_delta_y: 0.0,
            simulation_surface_editor_anchor_y: None,
            simulation_workflow: None,
            open_draft: None,
            open_option_sections: Default::default(),
            form_committed: false,
            selected_specification: None,
            selected_design_variable: None,
            selected_saved_output: None,
            selected_capture_group: None,
            selected_run_set_dimension: None,
            run_set_values_draft: None,
            run_set_expansion: Default::default(),
            design_variable_expression_draft: None,
            design_variable_bounds_draft: None,
            saved_output_name_draft: None,
            saved_output_expression_draft: None,
            saved_output_filter: String::new(),
            jobs_manager: Default::default(),
        }
    }
}
