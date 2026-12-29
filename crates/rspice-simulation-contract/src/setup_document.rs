//! Stable persisted simulation setup document.
//!
//! Only the fields below are written to a project, and only they are read
//! back.

mod catalog;

use crate::design_configuration::{DesignConfiguration, PlanDesign};
use crate::design_variable::DesignVariable;
use crate::effective_variables::EffectiveDesignVariables;
use crate::output_policy::SimulationSavePolicy;
use crate::plan_catalog::StoredSimulationPlan;
use crate::plan_model::SimulationPlan;
use crate::run_set::{ReferencePoint as ReferencePvtPoint, RunSetState};
use rspice_design_model::cell_view::CellViewRef;
use rspice_vocabulary::product::SimulationPlanId;

/// Flat, portable simulation plan state saved with the project.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimulationSetupDocument {
    /// Authoritative reference PVT point used by nominal analyses.
    pub reference_pvt: ReferencePvtPoint,
    /// Global process, supply, and temperature space applied to every
    /// executable analysis in the active plan: the one home of temperature,
    /// supply and process corners.
    pub run_set: RunSetState,
    /// What this test does with each of the project's model files: whether
    /// it reads the file, and which sections. A file it makes no choice
    /// for is read under the section it was added with.
    pub model_file_choices: Vec<rspice_model_library::ModelFileChoice>,
    /// The cell this plan simulates; none simulates the project's top cell.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub simulated_cell: Option<CellViewRef>,
    /// The hierarchy configuration this plan's design elaborates under.
    #[serde(default, skip_serializing_if = "DesignConfiguration::follows_runs")]
    pub design_configuration: DesignConfiguration,
    /// Result storage, live delivery, and per-plan history policy.
    #[serde(default)]
    pub save_policy: SimulationSavePolicy,
    /// Validated project-unique name of the active simulation plan.
    #[serde(default)]
    pub active_plan_name: crate::plan_catalog::SimulationPlanName,
    /// Whether the active test is left out when the enabled tests run.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub active_plan_disabled: bool,
    /// Where the active test stands in the tests list, counted from the
    /// first: the inactive tests stand around it in their stored order.
    #[serde(default)]
    pub active_plan_position: usize,
    /// Complete inactive plans retained in deterministic catalog order.
    #[serde(default)]
    pub inactive_plans: Vec<StoredSimulationPlan>,
    /// Stable, revisioned analysis-instance plan. `None` is accepted only
    /// while reading schema-3 projects/sessions and must be deterministically
    /// migrated before validation, editing, or execution.
    #[serde(default)]
    pub analysis_plan: Option<SimulationPlan>,
    /// Effective engine options (validated).
    pub options: crate::options::SimulationOptions,
    /// The safe-operating-area limits every transient in the plan is checked
    /// against; none while the plan checks none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub soa_checks: Option<crate::soa_draft::SoaDialogState>,
    /// The project's shared variables: every test reads each one unless it
    /// sets the same name itself. They belong to the tests list, not to the
    /// open test, so opening another test leaves them where they are.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub shared_variables: Vec<DesignVariable>,
}

impl SimulationSetupDocument {
    /// A test's variables `own` as its runs read them: the shared variables
    /// under the test's own.
    #[must_use]
    pub fn variables_of(&self, own: &[DesignVariable]) -> EffectiveDesignVariables {
        EffectiveDesignVariables::of(&self.shared_variables, own)
    }

    /// The design the active plan runs: its cell, and the hierarchy
    /// configuration the cell elaborates under.
    #[must_use]
    pub const fn design(&self) -> PlanDesign<'_> {
        PlanDesign {
            cell: self.simulated_cell.as_ref(),
            configuration: self.design_configuration,
        }
    }

    /// The design the plan `id` runs, active or not; `None` where there is
    /// no such plan.
    #[must_use]
    pub fn design_of_plan(&self, id: SimulationPlanId) -> Option<PlanDesign<'_>> {
        if self
            .analysis_plan
            .as_ref()
            .is_some_and(|plan| plan.id() == id)
        {
            return Some(self.design());
        }
        self.inactive_plans
            .iter()
            .find(|plan| plan.id() == id)
            .map(StoredSimulationPlan::design)
    }

    /// The design every plan runs, the active plan's first.
    pub fn designs(&self) -> impl Iterator<Item = PlanDesign<'_>> {
        std::iter::once(self.design())
            .chain(self.inactive_plans.iter().map(StoredSimulationPlan::design))
    }
}
