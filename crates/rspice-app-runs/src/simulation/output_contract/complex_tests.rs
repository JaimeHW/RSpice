//! Rectangular and magnitude arithmetic through real AC execution.

use super::binding_tests::{check_value, close, execute};
use super::fixtures::{ac, output};
use super::*;
use crate::io::project_io::ProjectSimulationResults;
use crate::state::{ComplexExpressionPolicy, SimulationState};

const PHASORS: &str =
    "Opposing phasors\nV1 a 0 DC 0 AC 1 0\nV2 b 0 DC 0 AC 1 180\nR1 a 0 1k\nR2 b 0 1k\n.end\n";

#[test]
fn complex_selected_samples_project_magnitude_after_rectangular_interpolation() {
    let source = RetainedTrace::new("difference", vec![0.0, 1.0], vec![1.0; 2], "#fff")
        .with_complex_components("V(out)", vec![1.0, -1.0], vec![0.0; 2]);
    let selected = resample_selected_and_final(
        &source,
        TransientSelectionGrid {
            start: 0.0,
            step: 0.5,
            stop: 1.0,
        },
    )
    .unwrap();
    assert_eq!(selected.x.read_whole().unwrap().as_ref(), &[0.0, 0.5, 1.0]);
    assert_eq!(selected.y.read_whole().unwrap().as_ref(), &[1.0, 0.0, 1.0]);
    assert_eq!(
        selected
            .data
            .complex
            .unwrap()
            .real
            .read_whole()
            .unwrap()
            .as_ref(),
        &[1.0, 0.0, -1.0]
    );
    assert_eq!(source.y.read_whole().unwrap().as_ref(), &[1.0, 1.0]);
}

#[test]
fn complex_derived_storage_estimate_waits_for_the_evaluated_shape() {
    let output = output(
        SavedOutputKind::DerivedExpression,
        "Complex output",
        "complex(V(a),V(b))",
    );
    let report = preflight_saved_output(&output, [(AnalysisInstanceId::new(), &ac())]);
    assert!(
        matches!(report.storage_estimate(), SavedOutputStorageEstimate::Indeterminate { reason } if reason.contains("real or complex"))
    );
}

fn history(policy: ComplexExpressionPolicy, deferred: bool) -> ProjectSimulationResults {
    let mut output = output(
        SavedOutputKind::DerivedExpression,
        "Difference",
        "V(a)-V(b)",
    );
    output.complex_policy = policy;
    if deferred {
        output.save_policy = SavedOutputPolicy::OnDemandFromRetainedState;
    }
    let run = execute(PHASORS, ac(), &[output]);
    assert!(
        run.analyses[0].success,
        "{:?}",
        run.analyses[0].error_message
    );
    let mut state = SimulationState::default();
    state.retained.next_run_id = run.id;
    state.retained.runs = vec![run].into();
    crate::io::capture_simulation_results(&state)
}

#[test]
fn complex_saved_outputs_keep_policy_and_components_after_reload_and_deferred_evaluation() {
    for policy in ComplexExpressionPolicy::ALL {
        for deferred in [false, true] {
            let stored = history(policy, deferred);
            stored.validate().unwrap();
            let json = serde_json::to_vec(&stored).unwrap();
            let reopened: ProjectSimulationResults = serde_json::from_slice(&json).unwrap();
            let mut state = crate::io::simulation_state_from_results(reopened).unwrap();
            let analysis = &mut state.retained.runs[0].analyses[0];
            assert_eq!(analysis.saved_output_receipts[0].complex_policy, policy);
            if deferred {
                materialize_deferred_saved_output(analysis, 0).unwrap();
            }
            let wave = analysis
                .waveforms
                .iter()
                .find(|wave| wave.name == "Difference")
                .unwrap();
            if policy.reads_magnitudes() {
                assert!(wave.complex.is_none());
            } else {
                let complex = wave
                    .complex
                    .as_ref()
                    .expect("rectangular evidence retained");
                for (&real, &imag) in complex
                    .real
                    .read_whole()
                    .unwrap()
                    .iter()
                    .zip(complex.imag.read_whole().unwrap().iter())
                {
                    close(real, 2.0);
                    close(imag, 0.0);
                }
            }
            check_value(
                &state.retained.runs[0],
                0,
                if policy.reads_magnitudes() { 0.0 } else { 2.0 },
            );
            let restorable = crate::io::capture_simulation_results(&state);
            restorable.validate().unwrap();
        }
    }
}

#[test]
fn complex_policy_is_bound_to_prepared_contract_and_retained_digest() {
    let mut output = output(
        SavedOutputKind::DerivedExpression,
        "Difference",
        "V(a)-V(b)",
    );
    let id = AnalysisInstanceId::new();
    let rectangular = PreparedSavedOutput::prepare(&output, id, &ac())
        .unwrap()
        .unwrap();
    output.complex_policy = ComplexExpressionPolicy::Magnitude;
    let magnitudes = PreparedSavedOutput::prepare(&output, id, &ac())
        .unwrap()
        .unwrap();
    assert_ne!(rectangular.digest(), magnitudes.digest());
    assert_eq!(rectangular.rebind_analysis(id, &ac()).unwrap(), rectangular);
    for policy in ComplexExpressionPolicy::ALL {
        let original = history(policy, true);
        let mut corrupt = original.clone();
        corrupt.runs[0].analyses[0].saved_output_receipts[0].complex_policy =
            if policy.reads_magnitudes() {
                ComplexExpressionPolicy::Rectangular
            } else {
                ComplexExpressionPolicy::Magnitude
            };
        assert!(corrupt.validate().unwrap_err().contains("digest"));
    }
}
