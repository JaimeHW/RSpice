//! Stable persisted simulation setup document.
//!
//! Only the fields below are written to a project, and only they are read
//! back.

mod catalog;

use crate::design_configuration::DesignConfiguration;
use crate::design_variable::DesignVariable;
use crate::effective_variables::EffectiveDesignVariables;
use crate::output_policy::SimulationSavePolicy;
use crate::plan_catalog::StoredSimulationPlan;
use crate::plan_model::SimulationPlan;
use crate::run_set::{ReferencePoint as ReferencePvtPoint, RunSetState};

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
    /// Ordered, content-pinned model libraries consumed by this plan.
    /// Absence is an explicit empty closure; execution never falls back to
    /// every library currently loaded in the project manager.
    #[serde(default)]
    pub model_bindings: Vec<rspice_model_library::SimulationPlanModelBinding>,
    /// What this test does with each of the project's model files: whether
    /// it reads the file, and which sections. A file it makes no choice
    /// for is read with no section chosen.
    pub model_file_choices: Vec<rspice_model_library::ModelFileChoice>,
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
}
