//! Persisted, per-plan authored payload independent of the project workspace.

use rspice_vocabulary::product::{AnalysisInstanceId, RunId, SimulationPlanId};
use serde::{Deserialize, Serialize};

use crate::design_variable::DesignVariable;
use crate::regression_policy::RegressionToleranceRule;
use crate::save_blocks::SaveBlockRule;
use crate::saved_output::{SavedOutput, SavedOutputCompatibility};
use rspice_design_model::stimulus::{StimulusChoice, choices_drive_alike};
use rspice_results::provenance::AnalysisResultSourceDomain;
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

    /// What of the test names one of the analyses `gone` answers for.
    #[must_use]
    pub fn naming_analyses(&self, gone: impl Fn(AnalysisInstanceId) -> bool) -> AnalysisNamers {
        AnalysisNamers {
            outputs: self
                .saved_outputs
                .iter()
                .filter(|output| match &output.compatible_analyses {
                    SavedOutputCompatibility::AllCompatibleAnalyses => false,
                    SavedOutputCompatibility::Chosen { analyses } => {
                        analyses.iter().any(|analysis| gone(*analysis))
                    }
                })
                .map(|output| output.name.clone())
                .collect(),
            specifications: self
                .specification_definitions
                .iter()
                .filter(|specification| specification.producing_analysis.is_some_and(&gone))
                .map(|specification| specification.requirement_name.clone())
                .collect(),
            tolerances: self
                .regression_tolerances
                .iter()
                .filter(|rule| tolerance_names(rule, &gone))
                .map(|rule| rule.target.name.clone())
                .collect(),
        }
    }

    /// Take the analyses `gone` answers for, which the test no longer has,
    /// out of everything in it that names one, and return what named them.
    /// An output left with no chosen analysis stays in the test and is not
    /// saved: it never widens to every analysis. A specification is left to
    /// find its value in whichever analysis gives it, and a tolerance, which
    /// is about one signal of the analysis, goes with it.
    pub fn forget_analyses(&mut self, gone: impl Fn(AnalysisInstanceId) -> bool) -> AnalysisNamers {
        let named = self.naming_analyses(&gone);
        for output in &mut self.saved_outputs {
            let SavedOutputCompatibility::Chosen { analyses } = &mut output.compatible_analyses
            else {
                continue;
            };
            let chosen = analyses.len();
            analyses.retain(|analysis| !gone(*analysis));
            if analyses.len() == chosen {
                continue;
            }
            if analyses.is_empty() {
                output.save = false;
            }
            if let Ok(next) = output.revision.next() {
                output.revision = next;
            }
        }
        for specification in &mut self.specification_definitions {
            if specification.producing_analysis.is_some_and(&gone) {
                specification.producing_analysis = None;
            }
        }
        self.regression_tolerances
            .retain(|rule| !tolerance_names(rule, &gone));
        named
    }
}

/// Whether a tolerance is about a signal of one of the test's own analyses
/// that `gone` answers for.
fn tolerance_names(
    rule: &RegressionToleranceRule,
    gone: &impl Fn(AnalysisInstanceId) -> bool,
) -> bool {
    rule.target.source_domain == AnalysisResultSourceDomain::SimulationPlan
        && gone(rule.target.source_instance_id)
}

/// What of a test names an analysis, each by the name its page shows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AnalysisNamers {
    /// The outputs chosen for it.
    pub outputs: Vec<String>,
    /// The specifications that read their value from it.
    pub specifications: Vec<String>,
    /// The signals with a reference tolerance in it.
    pub tolerances: Vec<String>,
}

impl AnalysisNamers {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.outputs.is_empty() && self.specifications.is_empty() && self.tolerances.is_empty()
    }

    /// Everything named, as a sentence lists it: "output vout, 2
    /// specifications (gain and bandwidth) and the tolerance of V(out)".
    #[must_use]
    pub fn listed(&self) -> String {
        let part = |names: &[String], one: &str, several: &str| match names {
            [] => None,
            [name] => Some(format!("{one} {name}")),
            [names @ .., last] => Some(format!(
                "{} {several} ({} and {last})",
                names.len() + 1,
                names.join(", ")
            )),
        };
        let parts = [
            part(&self.outputs, "output", "outputs"),
            part(&self.specifications, "specification", "specifications"),
            part(&self.tolerances, "the tolerance of", "tolerances"),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        match parts.as_slice() {
            [] => String::new(),
            [one] => one.clone(),
            [parts @ .., last] => format!("{} and {last}", parts.join(", ")),
        }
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

    /// An analysis gone from the test goes from everything that names it: an
    /// output chosen for another one too keeps that one, an output chosen
    /// for it alone stays and is not saved, and nothing else is touched.
    #[test]
    fn a_gone_analysis_is_named_by_nothing_and_no_output_widens() {
        let (gone, kept) = (AnalysisInstanceId::new(), AnalysisInstanceId::new());
        let chosen = |name: &str, analyses: Vec<AnalysisInstanceId>| {
            SavedOutput::new(
                name,
                "V(out)",
                SavedOutputCompatibility::Chosen { analyses },
            )
            .expect("a valid output")
        };
        let mut specification = SpecificationDefinition::from_legacy(
            SimulationPlanId::new(),
            0,
            &SpecEntry {
                measurement: "gain".to_owned(),
                expression: String::new(),
                min: Some(1.0),
                max: None,
                unit: String::new(),
                scope: Default::default(),
            },
        );
        specification.producing_analysis = Some(gone);
        let tolerance = |analysis, name: &str| RegressionToleranceRule {
            target: crate::regression_policy::RegressionTargetSelector {
                source_domain: AnalysisResultSourceDomain::SimulationPlan,
                source_instance_id: analysis,
                kind: crate::regression_policy::RegressionTargetKind::Waveform,
                name: name.to_owned(),
                occurrence: 0,
            },
            method: crate::regression_policy::RegressionComparisonMethod::PointwiseRelative,
            absolute_tolerance: 0.0,
            relative_tolerance: 0.01,
            time_skew_allowance: 0.0,
            comparison_window: None,
        };
        let mut payload = SimulationPlanPayload {
            saved_outputs: vec![
                chosen("both", vec![gone, kept]),
                chosen("alone", vec![gone]),
                chosen("other", vec![kept]),
                output("any", "V(in)"),
            ],
            specification_definitions: vec![specification],
            regression_tolerances: vec![tolerance(gone, "V(out)"), tolerance(kept, "V(in)")],
            ..SimulationPlanPayload::default()
        };
        let before = payload.clone();

        let named = payload.forget_analyses(|analysis| analysis == gone);

        assert_eq!(named, before.naming_analyses(|analysis| analysis == gone));
        assert_eq!(named.outputs, ["both", "alone"]);
        assert_eq!(named.specifications.len(), 1);
        assert_eq!(named.tolerances, ["V(out)"]);
        assert!(
            payload
                .naming_analyses(|analysis| analysis == gone)
                .is_empty()
        );
        let chosen = payload
            .saved_outputs
            .iter()
            .map(|output| (output.compatible_analyses.clone(), output.save))
            .collect::<Vec<_>>();
        assert_eq!(
            chosen,
            [
                (SavedOutputCompatibility::only(kept), true),
                (
                    SavedOutputCompatibility::Chosen {
                        analyses: Vec::new()
                    },
                    false
                ),
                (SavedOutputCompatibility::only(kept), true),
                (SavedOutputCompatibility::AllCompatibleAnalyses, true),
            ]
        );
        assert_eq!(payload.saved_outputs[2..], before.saved_outputs[2..]);
        assert_eq!(
            payload.specification_definitions[0].producing_analysis,
            None
        );
        assert_eq!(
            payload.regression_tolerances,
            before.regression_tolerances[1..]
        );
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
