//! Application presentation and adoption of exact runtime saved outputs.

use crate::state::{AnalysisResult, RetainedTrace};
use rspice_simulation::output_contract::{PreparedSavedOutput, materialization};

#[cfg(test)]
use crate::product::AnalysisInstanceId;
#[cfg(test)]
use crate::simulation::config::NoiseSweepType;
#[cfg(test)]
use crate::simulation::multi_run::{AnalysisSpec, FrequencySweep};
#[cfg(test)]
use crate::state::{SavedOutput, SavedOutputCompatibility, SavedOutputMaterializationStatus};
#[cfg(test)]
use rspice_simulation::output_contract::{
    SavedOutputSemanticStatus, SavedOutputStorageEstimate, compile_saved_output_contracts,
    preflight_saved_output, retained_engine_source_upper_bound_bytes,
};
#[cfg(test)]
use std::sync::Arc;

pub(in crate::simulation) fn apply_saved_output_policy(
    analysis: &mut AnalysisResult,
    policy: crate::simulation::execution::SavePolicy,
    contracts: &[PreparedSavedOutput],
) {
    materialization::apply_saved_output_policy(&mut analysis.data, policy, contracts);
}

pub(in crate::simulation) fn retain_plan_saved_outputs(
    analysis: &mut AnalysisResult,
    contracts: &[PreparedSavedOutput],
) {
    materialization::retain_plan_saved_outputs(&mut analysis.data, contracts);
}

/// The live preview's outputs, drawn from `analysis` as it is: a segment's rows through the
/// store, or a live history that is already thinned to the plot's columns. Thinning it again by
/// sample count would lose the least and greatest values its columns keep.
pub fn materialize_live_saved_outputs(
    analysis: &AnalysisResult,
    contracts: &[PreparedSavedOutput],
) -> Vec<RetainedTrace> {
    materialization::materialize_live_saved_outputs(&analysis.data, contracts, usize::MAX)
}

#[cfg(test)]
pub(crate) fn materialize_deferred_saved_output(
    analysis: &mut AnalysisResult,
    receipt_index: usize,
) -> Result<(), String> {
    materialization::materialize_deferred_saved_output(&mut analysis.data, receipt_index)
}

#[cfg(test)]
fn materialize_saved_outputs(analysis: &mut AnalysisResult, contracts: &[PreparedSavedOutput]) {
    materialization::materialize_saved_outputs(&mut analysis.data, contracts);
}

#[cfg(test)]
fn resolve_raw_probe(
    expression: &str,
    waveforms: &[RetainedTrace],
    output_name: &str,
    complex_domain: bool,
) -> Result<RetainedTrace, String> {
    materialization::resolve_raw_probe(expression, waveforms, output_name, complex_domain)
}

#[cfg(test)]
pub(crate) mod binding_tests;
#[cfg(test)]
mod complex_tests;
#[cfg(test)]
mod dc_family_tests;
#[cfg(test)]
mod durable_binding_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures;
#[cfg(test)]
mod probe_tests;
#[cfg(test)]
mod quasi_periodic_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AnalysisType;

    #[test]
    fn raw_probes_keep_voltage_and_current_namespaces_separate() {
        for voltage_name in ["V(V1)", "V1", "|V(V1)|"] {
            let voltage = RetainedTrace::new(voltage_name, vec![0.0, 1.0], vec![0.0, 1.0], "#fff");
            let current = RetainedTrace::new("I(V1)", vec![0.0, 1.0], vec![0.0, -0.001], "#fff");
            for traces in [
                vec![current.clone(), voltage.clone()],
                vec![voltage.clone(), current.clone()],
            ] {
                assert_eq!(
                    resolve_raw_probe("v(v1)", &traces, "Voltage", false)
                        .unwrap()
                        .y
                        .in_memory()
                        .unwrap(),
                    &[0.0, 1.0]
                );
                assert_eq!(
                    resolve_raw_probe("i(v1)", &traces, "Current", false)
                        .unwrap()
                        .y
                        .in_memory()
                        .unwrap(),
                    &[0.0, -0.001]
                );
            }
            assert!(resolve_raw_probe("I(V1)", &[voltage], "missing current", false).is_err());
            assert!(resolve_raw_probe("V(V1)", &[current], "missing voltage", false).is_err());
        }
    }

    /// `V(out)`, stored at every point or, when not `save`d, evaluated on
    /// demand.
    fn output(save: bool) -> SavedOutput {
        SavedOutput::new(
            "output_voltage",
            "V(out)",
            SavedOutputCompatibility::AllCompatibleAnalyses,
        )
        .expect("valid output")
        .with_save(save)
    }

    fn transient_spec() -> AnalysisSpec {
        AnalysisSpec::Transient {
            stop_time: 1.0,
            step_time: 0.25,
            start_time: 0.0,
            max_timestep: Some(0.1),
            uic: false,
        }
    }

    #[test]
    fn every_accepted_materializes_exact_source_and_receipt() {
        let contract = PreparedSavedOutput::prepare(
            &output(true),
            AnalysisInstanceId::new(),
            &transient_spec(),
        )
        .expect("prepare")
        .expect("applies");
        let mut analysis =
            AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
                RetainedTrace::new(
                    "out",
                    vec![0.0, 0.1, 0.4, 1.0],
                    vec![0.0, 1.0, 4.0, 10.0],
                    "#fff",
                ),
            ]);
        materialize_saved_outputs(&mut analysis, &[contract]);
        assert_eq!(analysis.waveforms[1].name, "output_voltage");
        assert_eq!(
            analysis.waveforms[1].x.in_memory().unwrap(),
            analysis.waveforms[0].x.in_memory().unwrap()
        );
        assert!(matches!(
            analysis.saved_output_receipts[0].status,
            SavedOutputMaterializationStatus::Materialized {
                sample_count: 4,
                ..
            }
        ));
    }

    /// An output whose expression reads one number keeps that number on its
    /// record and draws nothing: no flat trace beside its source, none in the
    /// live preview, whether it is saved or evaluated on demand.
    #[test]
    fn an_output_that_reads_one_number_draws_no_trace() {
        for save in [true, false] {
            let output = SavedOutput::new(
                "peak",
                "max(V(out))",
                SavedOutputCompatibility::AllCompatibleAnalyses,
            )
            .expect("valid output")
            .with_save(save);
            let contract =
                PreparedSavedOutput::prepare(&output, AnalysisInstanceId::new(), &transient_spec())
                    .expect("prepare")
                    .expect("applies");
            let mut analysis =
                AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
                    RetainedTrace::new("out", vec![0.0, 0.5, 1.0], vec![0.0, 4.0, 2.0], "#fff"),
                ]);
            assert!(
                materialize_live_saved_outputs(&analysis, std::slice::from_ref(&contract))
                    .is_empty(),
                "save = {save}: the live preview draws nothing for one number"
            );
            materialize_saved_outputs(&mut analysis, &[contract]);
            assert_eq!(
                analysis
                    .waveforms
                    .iter()
                    .map(|waveform| waveform.name.as_str())
                    .collect::<Vec<_>>(),
                ["out"],
                "save = {save}: nothing is drawn beside the source"
            );
            let receipt = &analysis.saved_output_receipts[0];
            assert_eq!(receipt.scalar_display_unit(), Some("V"));
            assert_eq!(receipt.scalar_in("mV"), Some(4000.0));
            assert_eq!(receipt.scalar_in("A"), None);
            assert_eq!(
                receipt.status,
                SavedOutputMaterializationStatus::Evaluated {
                    value: rspice_results::saved_output::ScalarOutputValue::new(4.0)
                        .expect("a finite number"),
                },
                "save = {save}: the record keeps the number"
            );
        }
    }

    /// An output of an analysis that did not solve has no value because of
    /// that, not because its signal is missing; of one that kept a part, the
    /// signals it does hold are still read.
    #[test]
    fn an_output_of_a_failed_analysis_gives_the_failure_as_its_reason() {
        let contract = |expression: &str| {
            let output = SavedOutput::new(
                "peak",
                expression,
                SavedOutputCompatibility::AllCompatibleAnalyses,
            )
            .expect("valid output");
            PreparedSavedOutput::prepare(&output, AnalysisInstanceId::new(), &transient_spec())
                .expect("prepare")
                .expect("applies")
        };
        let outputs = [contract("max(V(out))"), contract("max(V(mid))")];
        let failed = |waveforms: Vec<RetainedTrace>| {
            let mut analysis = AnalysisResult::failed(
                1,
                AnalysisType::Transient,
                "TRAN",
                "The circuit did not converge.",
            )
            .with_waveforms(waveforms);
            materialize_saved_outputs(&mut analysis, &outputs);
            analysis
                .saved_output_receipts
                .iter()
                .map(|receipt| match &receipt.status {
                    SavedOutputMaterializationStatus::Unavailable { reason } => Err(reason.clone()),
                    _ => Ok(receipt.value().map(|value| value.value())),
                })
                .collect::<Vec<_>>()
        };
        let ended = || Err("The circuit did not converge".to_owned());
        assert_eq!(failed(Vec::new()), [ended(), ended()]);
        let part = RetainedTrace::new("out", vec![0.0, 0.5], vec![0.0, 4.0], "#fff");
        assert_eq!(failed(vec![part]), [Ok(Some(4.0)), ended()]);
    }

    #[test]
    fn on_demand_is_deferred_then_materializes_from_retained_source() {
        let contract = PreparedSavedOutput::prepare(
            &output(false),
            AnalysisInstanceId::new(),
            &transient_spec(),
        )
        .expect("prepare")
        .expect("applies");
        let mut analysis =
            AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
                RetainedTrace::new("out", vec![0.0, 1.0], vec![0.0, 2.0], "#fff"),
            ]);
        materialize_saved_outputs(&mut analysis, &[contract]);
        assert_eq!(analysis.waveforms.len(), 1);
        assert_eq!(
            analysis.saved_output_receipts[0].status,
            SavedOutputMaterializationStatus::Deferred
        );
        materialize_deferred_saved_output(&mut analysis, 0).expect("deferred materializes");
        assert_eq!(analysis.waveforms.len(), 2);
    }

    #[test]
    fn deferred_materialization_is_atomic_when_the_output_name_collides() {
        let contract = PreparedSavedOutput::prepare(
            &output(false),
            AnalysisInstanceId::new(),
            &transient_spec(),
        )
        .expect("prepare")
        .expect("applies");
        let mut analysis =
            AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
                RetainedTrace::new("out", vec![0.0, 1.0], vec![0.0, 2.0], "#fff"),
                RetainedTrace::new("output_voltage", vec![0.0, 1.0], vec![9.0, 9.0], "#f00"),
            ]);
        materialize_saved_outputs(&mut analysis, &[contract]);
        let before_waveforms = analysis.waveforms.clone();

        let error = materialize_deferred_saved_output(&mut analysis, 0)
            .expect_err("different retained waveform must block materialization");

        assert!(error.contains("collides"));
        assert_eq!(analysis.waveforms, before_waveforms);
        assert_eq!(
            analysis.saved_output_receipts[0].status,
            SavedOutputMaterializationStatus::Deferred
        );
    }

    #[test]
    fn live_output_projection_draws_the_history_as_given_and_does_not_mutate_source_precision() {
        let live_output = SavedOutput::new(
            "output_voltage",
            "V(out)",
            SavedOutputCompatibility::AllCompatibleAnalyses,
        )
        .expect("valid live output");
        let contract = PreparedSavedOutput::prepare(
            &live_output,
            AnalysisInstanceId::new(),
            &transient_spec(),
        )
        .expect("prepare")
        .expect("applies");
        let x = (0..10_000).map(|index| index as f64).collect::<Vec<_>>();
        let y = x
            .iter()
            .map(|value| (value / 17.0).sin())
            .collect::<Vec<_>>();
        let source = AnalysisResult::live_transient_partial(1, AnalysisType::Transient, "TRAN")
            .with_waveforms(vec![RetainedTrace::new("out", x.clone(), y, "#fff")]);

        let projected = materialize_live_saved_outputs(&source, &[contract]);

        assert_eq!(source.waveforms[0].x.len(), 10_000);
        assert_eq!(projected.len(), 1);
        assert_eq!(projected[0].name, "output_voltage");
        // The history is bounded where it is kept, by pixel columns; the projection takes it whole.
        assert_eq!(projected[0].x.len(), 10_000);
        assert!(source.saved_output_receipts.is_empty());
    }

    #[test]
    fn plan_retention_discards_unselected_engine_waveforms() {
        let contract = PreparedSavedOutput::prepare(
            &output(true),
            AnalysisInstanceId::new(),
            &transient_spec(),
        )
        .expect("prepare")
        .expect("applies");
        let mut analysis =
            AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
                RetainedTrace::new("out", vec![0.0, 1.0], vec![0.0, 2.0], "#fff"),
                RetainedTrace::new("internal", vec![0.0, 1.0], vec![4.0, 5.0], "#aaa"),
            ]);

        retain_plan_saved_outputs(&mut analysis, &[contract]);

        assert_eq!(analysis.waveforms.len(), 1);
        assert_eq!(analysis.waveforms[0].name, "output_voltage");
        assert!(matches!(
            analysis.saved_output_receipts[0].status,
            SavedOutputMaterializationStatus::Materialized { .. }
        ));
    }

    #[test]
    fn retained_output_keeps_save_and_initial_display_intent_separate() {
        let saved = output(true)
            .with_display_intent(crate::state::SavedOutputDisplayIntent::DataBrowserOnly);
        let contract =
            PreparedSavedOutput::prepare(&saved, AnalysisInstanceId::new(), &transient_spec())
                .expect("prepare")
                .expect("applies");
        let mut analysis =
            AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
                RetainedTrace::new("out", vec![0.0, 1.0], vec![0.0, 2.0], "#fff"),
            ]);

        retain_plan_saved_outputs(&mut analysis, &[contract]);

        assert_eq!(analysis.waveforms.len(), 1);
        assert!(!analysis.waveforms[0].visible);
        assert_eq!(
            analysis.saved_output_receipts[0].display_intent,
            crate::state::SavedOutputDisplayIntent::DataBrowserOnly
        );
    }

    #[test]
    fn empty_plan_output_registry_retains_no_engine_waveforms() {
        let mut analysis =
            AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
                RetainedTrace::new("out", vec![0.0, 1.0], vec![0.0, 2.0], "#fff"),
            ]);

        retain_plan_saved_outputs(&mut analysis, &[]);

        assert!(analysis.waveforms.is_empty());
        assert!(analysis.saved_output_receipts.is_empty());
    }

    #[test]
    fn on_demand_retention_keeps_source_and_reports_plan_level_source_ownership() {
        let deferred = output(false);
        let analysis_id = AnalysisInstanceId::new();
        let contract = PreparedSavedOutput::prepare(&deferred, analysis_id, &transient_spec())
            .expect("prepare")
            .expect("applies");
        let mut analysis =
            AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_waveforms(vec![
                RetainedTrace::new("out", vec![0.0, 1.0], vec![0.0, 2.0], "#fff"),
            ]);

        retain_plan_saved_outputs(&mut analysis, &[contract]);
        let report = preflight_saved_output(&deferred, [(analysis_id, &transient_spec())]);

        assert_eq!(analysis.waveforms.len(), 1);
        assert_eq!(
            analysis.saved_output_receipts[0].status,
            SavedOutputMaterializationStatus::Deferred
        );
        assert_eq!(
            report.storage_estimate(),
            &SavedOutputStorageEstimate::ExactBytes(0)
        );
        assert_eq!(report.retained_engine_source_analysis_ids(), &[analysis_id]);
        assert_eq!(
            retained_engine_source_upper_bound_bytes(1),
            25_000_000 * std::mem::size_of::<f64>() as u64
        );
    }

    #[test]
    fn sp_port_bounds_and_multi_digit_indices_bind_to_the_retained_circuit() {
        let output = SavedOutput::new(
            "forward_gain",
            "S(10,1)",
            SavedOutputCompatibility::AllCompatibleAnalyses,
        )
        .expect("syntactically valid output");
        let spec = AnalysisSpec::SParameter {
            do_noise: false,
            start_freq: 1.0e6,
            stop_freq: 1.0e9,
            points_per_unit: 10,
            sweep: FrequencySweep::Decade,
            z0: 50.0,
            ports: vec![
                crate::simulation::multi_run::SpPort {
                    node_pos: "in".to_owned(),
                    node_neg: "0".to_owned(),
                    z0: None,
                },
                crate::simulation::multi_run::SpPort {
                    node_pos: "out".to_owned(),
                    node_neg: "0".to_owned(),
                    z0: None,
                },
            ],
        };
        let report = preflight_saved_output(&output, [(AnalysisInstanceId::new(), &spec)]);
        assert!(matches!(
            report.semantic_status(),
            SavedOutputSemanticStatus::RuntimeBound { reason } if reason.contains("elaborated circuit")
        ));
        let contract = PreparedSavedOutput::prepare(&output, AnalysisInstanceId::new(), &spec)
            .unwrap()
            .unwrap();
        let source = RetainedTrace::new("S10_1", vec![1e6], vec![0.5], "#fff")
            .with_complex_components("S10_1", vec![0.5], vec![-0.1]);
        let mut analysis =
            AnalysisResult::new(1, AnalysisType::SParameter, "SP").with_waveforms(vec![source]);
        materialize_saved_outputs(&mut analysis, std::slice::from_ref(&contract));
        assert!(matches!(
            analysis.saved_output_receipts[0].status,
            SavedOutputMaterializationStatus::Materialized {
                sample_count: 1,
                ..
            }
        ));
        assert_eq!(analysis.waveforms[1].name, "forward_gain");
        assert_eq!(
            analysis.waveforms[1]
                .complex
                .as_ref()
                .unwrap()
                .imag
                .in_memory()
                .unwrap(),
            &[-0.1]
        );
        let mut missing = AnalysisResult::new(1, AnalysisType::SParameter, "SP");
        materialize_saved_outputs(&mut missing, &[contract]);
        assert!(matches!(
            missing.saved_output_receipts[0].status,
            SavedOutputMaterializationStatus::Unavailable { .. }
        ));
    }

    #[test]
    fn an_output_chosen_for_two_analyses_is_evaluated_on_both_and_no_other() {
        let stb = AnalysisSpec::Stb {
            probe_node: "loop".to_owned(),
            start_freq: 1.0,
            stop_freq: 1.0e6,
            sweep: FrequencySweep::Decade,
            points_per_decade: 10,
            compute_nyquist: false,
            probe_pair: None,
        };
        let ac = super::fixtures::ac();
        let tran = transient_spec();
        let (ac1, stb1, tran1) = (
            AnalysisInstanceId::new(),
            AnalysisInstanceId::new(),
            AnalysisInstanceId::new(),
        );
        for expression in ["2*V(out)", "bandwidth(V(out))"] {
            let mut output = SavedOutput::new(
                "loop_output",
                expression,
                SavedOutputCompatibility::Chosen {
                    analyses: vec![ac1, stb1],
                },
            )
            .expect("valid output");
            output.origin = crate::state::SavedOutputOrigin::Plan;
            let evaluated_on =
                compile_saved_output_contracts(&output, [(ac1, &ac), (stb1, &stb), (tran1, &tran)])
                    .unwrap()
                    .iter()
                    .map(PreparedSavedOutput::analysis_id)
                    .collect::<Vec<_>>();
            assert_eq!(evaluated_on, [ac1, stb1], "{expression}");
        }
    }
}
