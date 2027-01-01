//! Independent panes retain their geometry within one model generation.
use super::*;
use crate::derived::DerivedSeries;
use crate::waves::ProjectionOptions;
use rspice_results::{
    analysis_result::AnalysisResult, analysis_type::AnalysisType, waveform::RetainedTrace,
};
use rspice_ui_kit::tokens::Tokens;

#[test]
fn each_pane_of_a_two_unit_strip_keeps_its_own_envelope() {
    let mut run = rspice_results::run::SimulationRun::new(
        1,
        0.0,
        rspice_results::run::ExecutionTarget::LocalDesktop,
    );
    run.analyses.push(
        AnalysisResult::new(1, AnalysisType::Transient, "Tran", 0.0).with_waveforms(vec![
            RetainedTrace::new("V(out)", vec![0.0, 1.0, 2.0], vec![0.0, 1.0, 2.0], "#fff"),
            RetainedTrace::new(
                "I(R1)",
                vec![0.0, 1.0, 2.0],
                vec![0.0, 1.0e-3, 2.0e-3],
                "#0af",
            ),
        ]),
    );
    let models = super::super::build_models(
        &[&run],
        &mut DerivedSeries::default(),
        &Tokens::default(),
        ProjectionOptions {
            phase_continuous: false,
            complex_display: Default::default(),
            ac: Default::default(),
            selection: None,
            hidden_family_traces: &Default::default(),
            waveform_visibility: &Default::default(),
            signals: None,
        },
        |_| None,
    );
    let mut cache = FamilyEnvelopeCache::default();
    let model = &models[0];
    let panes = model.unit_panes();
    assert_eq!(
        panes.len(),
        2,
        "the fixture must produce a two-unit strip: {:?}",
        panes.iter().map(|pane| pane.unit).collect::<Vec<_>>()
    );

    let generation = 3;
    let first: Vec<_> = panes
        .iter()
        .map(|pane| family_envelopes(&mut cache, generation, model, pane))
        .collect();

    let baseline = ExtentWork::reset();
    for _ in 0..5 {
        for (index, pane) in panes.iter().enumerate() {
            let again = family_envelopes(&mut cache, generation, model, pane);
            assert!(
                std::sync::Arc::ptr_eq(&first[index], &again),
                "pane {index} ({}) was rebuilt by a sibling pane's question",
                pane.unit
            );
        }
    }
    assert_eq!(
        ExtentWork::read().envelopes - baseline.envelopes,
        0,
        "the panes of one strip evicted each other's envelopes"
    );

    // A new generation of models reads its own: the envelope is a memo of
    // the models, never of the pane identity alone. Once no view holds the
    // previous generation, as the models cache says, its envelopes go.
    let next = family_envelopes(&mut cache, generation + 1, model, &panes[0]);
    assert!(!std::sync::Arc::ptr_eq(&first[0], &next));
    cache.keep_generations(|held| held == generation + 1);
    assert_eq!(
        cache.entry_count(),
        1,
        "the previous generation's envelopes were kept alongside the new one"
    );
}

/// A result at one frequency has an axis the reader can zoom on, whatever the
/// frequency; one swept over two hertz at 2.4 GHz is drawn over those two.
#[test]
fn a_result_at_one_frequency_is_given_room_in_proportion() {
    let range = |frequency: Vec<f64>| {
        let mut run = rspice_results::run::SimulationRun::new(
            1,
            0.0,
            rspice_results::run::ExecutionTarget::LocalDesktop,
        );
        let level = vec![1.0; frequency.len()];
        run.analyses.push(
            AnalysisResult::new(1, AnalysisType::Noise, "Noise", 0.0)
                .with_waveforms(vec![RetainedTrace::new("onoise", frequency, level, "#fff")]),
        );
        let mut models = super::super::build_models(
            &[&run],
            &mut DerivedSeries::default(),
            &Tokens::default(),
            ProjectionOptions {
                phase_continuous: false,
                complex_display: Default::default(),
                ac: Default::default(),
                selection: None,
                hidden_family_traces: &Default::default(),
                waveform_visibility: &Default::default(),
                signals: None,
            },
            |_| None,
        );
        for model in &mut models {
            model.x_scale = XScale::Linear;
        }
        resolve_x_ranges(&mut models, &mut DerivedSeries::default());
        models[0].x_range.expect("an extent")
    };
    let (low, high) = range(vec![2.4e9]);
    assert!((low - 2.28e9).abs() < 1.0 && (high - 2.52e9).abs() < 1.0);
    assert_eq!(range(vec![2.4e9, 2.4e9 + 2.0]), (2.4e9, 2.4e9 + 2.0));
}
