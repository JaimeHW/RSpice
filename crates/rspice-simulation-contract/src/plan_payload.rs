//! Persisted, per-plan authored payload independent of the project workspace.

use rspice_vocabulary::product::{RunId, SimulationPlanId};
use serde::{Deserialize, Serialize};

use crate::capture_group::CaptureGroup;
use crate::design_variable::DesignVariable;
use crate::regression_policy::RegressionToleranceRule;
use crate::saved_output::SavedOutput;
use rspice_results::specification::{SpecEntry, SpecificationDefinition, SpecificationPolicy};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimulationPlanPayload {
    #[serde(default)]
    pub design_variables: Vec<DesignVariable>,
    #[serde(default)]
    pub saved_outputs: Vec<SavedOutput>,
    /// Named capture policies over the saved outputs. Empty is the state every
    /// project written before this model loads in, and it means exactly one
    /// thing: every output belongs to the synthesized fallback group, which
    /// overrides nothing. So an old project's forecast and its execution are
    /// unchanged by the field's arrival.
    #[serde(default)]
    pub capture_groups: Vec<CaptureGroup>,
    #[serde(default)]
    pub specs: Vec<SpecEntry>,
    /// Governed specification records. Empty means the project predates this
    /// model and is deterministically migrated from `specs` on first access.
    #[serde(default)]
    pub specification_definitions: Vec<SpecificationDefinition>,
    #[serde(default)]
    pub specification_policy: SpecificationPolicy,
    #[serde(default)]
    pub regression_baseline_run: Option<RunId>,
    #[serde(default)]
    pub regression_tolerances: Vec<RegressionToleranceRule>,
}

impl SimulationPlanPayload {
    /// Whether a run under `after` computes and keeps what one under this
    /// payload would: the same design variables and capture policies, and
    /// the same Save tick on every output both hold. Everything else here is
    /// read from a run once it has run (an output's name, expression,
    /// analyses and plot tick, the limits, the regression baseline), so
    /// adding, editing or removing it changes nothing a run computes or
    /// keeps. A Save tick turned does, since a rerun would keep other
    /// signals.
    #[must_use]
    pub fn runs_keep_the_same(&self, after: &Self) -> bool {
        self.design_variables == after.design_variables
            && self.capture_groups == after.capture_groups
            && self.saved_outputs.iter().all(|output| {
                after
                    .saved_outputs
                    .iter()
                    .find(|kept| kept.id == output.id)
                    .is_none_or(|kept| kept.save == output.save)
            })
    }
}

/// Vec-backed because product UUID wrappers intentionally do not define an
/// ordering. Validation guarantees unique owners; lifecycle hashing sorts a
/// canonical projection by UUID bytes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimulationPlanPayloadRecord {
    pub plan_id: SimulationPlanId,
    pub payload: SimulationPlanPayload,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::saved_output::SavedOutputCompatibility;

    fn output(name: &str, expression: &str) -> SavedOutput {
        SavedOutput::new(
            name,
            expression,
            SavedOutputCompatibility::AllCompatibleAnalyses,
        )
        .expect("a valid output")
    }

    /// Adding, editing or removing an output leaves what a run keeps as it
    /// was; turning an output's Save tick does not.
    #[test]
    fn only_a_save_tick_changes_what_a_run_keeps() {
        let before = SimulationPlanPayload {
            saved_outputs: vec![output("vout", "V(out)")],
            ..SimulationPlanPayload::default()
        };
        let mut added = before.clone();
        added
            .saved_outputs
            .push(output("phaseMargin", "phaseMargin(V(out)/V(in))"));
        assert!(before.runs_keep_the_same(&added), "adding one");
        assert!(added.runs_keep_the_same(&before), "removing one");
        let mut edited = before.clone();
        edited.saved_outputs[0].name = "out".to_owned();
        edited.saved_outputs[0].source_expression = "V(in)".to_owned();
        assert!(before.runs_keep_the_same(&edited), "editing one");
        let mut unsaved = before.clone();
        unsaved.saved_outputs[0].save = false;
        assert!(!before.runs_keep_the_same(&unsaved), "its Save tick");
    }
}
