//! Persisted, per-plan authored payload independent of the project workspace.

use rspice_vocabulary::product::{RunId, SimulationPlanId};
use serde::{Deserialize, Serialize};

use crate::design_variable::DesignVariable;
use crate::regression_policy::RegressionToleranceRule;
use crate::save_blocks::SaveBlockRule;
use crate::saved_output::SavedOutput;
use rspice_design_model::stimulus::{StimulusChoice, choices_drive_alike};
use rspice_results::specification::{SpecEntry, SpecificationDefinition, SpecificationPolicy};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimulationPlanPayload {
    #[serde(default)]
    pub design_variables: Vec<DesignVariable>,
    #[serde(default)]
    pub saved_outputs: Vec<SavedOutput>,
    /// The blocks a run keeps every signal inside, and the blocks it skips.
    #[serde(default)]
    pub save_blocks: Vec<SaveBlockRule>,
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
    /// The stimulus the test drives each of these sources on its testbench
    /// with, in place of what is drawn. One choice per source.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stimulus_choices: Vec<StimulusChoice>,
}

impl SimulationPlanPayload {
    /// Whether a run under `after` computes and keeps what one under this
    /// payload would: the same design variables, block rules and stimulus
    /// choices, and the same Save tick on every output both hold. Everything
    /// else here is read from a run once it has run (an output's name,
    /// expression, analyses and plot tick, the limits, the regression
    /// baseline), so adding, editing or removing it changes nothing a run
    /// computes or keeps. A Save tick turned does, since a rerun would keep
    /// other signals.
    #[must_use]
    pub fn runs_keep_the_same(&self, after: &Self) -> bool {
        self.design_variables == after.design_variables
            && self.save_blocks == after.save_blocks
            && choices_drive_alike(&self.stimulus_choices, &after.stimulus_choices)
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

    /// A block rule changes what a run keeps.
    #[test]
    fn a_block_rule_changes_what_a_run_keeps() {
        use crate::save_blocks::{SaveBlockKeep, SaveBlockTarget};
        let before = SimulationPlanPayload::default();
        let mut skipped = before.clone();
        skipped.save_blocks.push(SaveBlockRule {
            target: SaveBlockTarget::Cell("slice".to_owned()),
            keep: SaveBlockKeep::Skip,
        });
        assert!(!before.runs_keep_the_same(&skipped));
        assert!(skipped.runs_keep_the_same(&skipped.clone()));
    }

    /// Choosing a stimulus for a source, or another one, changes what a run
    /// computes; the name a choice was made under does not.
    #[test]
    fn a_stimulus_choice_changes_what_a_run_keeps() {
        use rspice_design_model::cell_view::CellViewRef;
        use rspice_design_model::stimulus::{StimulusId, TestbenchSource};
        let chosen = |stimulus: StimulusId, name: &str| StimulusChoice {
            source: TestbenchSource {
                cell_view: CellViewRef::default_top(),
                component: 4,
            },
            stimulus,
            source_name: "VIN".to_owned(),
            stimulus_name: name.to_owned(),
        };
        let step = StimulusId::new();
        let before = SimulationPlanPayload::default();
        let mut choosing = before.clone();
        choosing.stimulus_choices.push(chosen(step, "vin_step"));
        assert!(!before.runs_keep_the_same(&choosing), "a choice made");
        assert!(!choosing.runs_keep_the_same(&before), "a choice removed");
        let mut other = before.clone();
        other
            .stimulus_choices
            .push(chosen(StimulusId::new(), "vin_chirp"));
        assert!(!choosing.runs_keep_the_same(&other), "another stimulus");
        let mut renamed = before.clone();
        renamed.stimulus_choices.push(chosen(step, "vin_step2"));
        assert!(choosing.runs_keep_the_same(&renamed), "a name only");
    }
}
