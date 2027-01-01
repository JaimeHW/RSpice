//! Tests for regression export and tolerance contracts.
//!
//! The cases are fail-closed: an empty matrix still exports a blocked case,
//! XML control characters are refused rather than escaped away, and a row that
//! could not be compared is never a pass.

use super::raster::{VerifyStage, sealed_run, seed_corner};
use super::reference_rows::{
    Found, ReferenceRow, RegressionVerdict, Runs, Values, compare_waveforms, measurement_verdict,
    reference_rows, waveform_verdict,
};
use super::reference_signals::Signals;
use super::*;
use crate::product::{AnalysisInstanceId, ContentDigest, ObjectRevision};
use crate::state::{AnalysisResult, AnalysisType, RetainedTrace, SimulationRun};
use crate::workbench::framework::feature::harness::FeatureHarness;
use crate::workbench::simulate::test_host::SimulateTestHost;

fn attributed_with_id(
    analysis: AnalysisResult,
    source_instance_id: AnalysisInstanceId,
) -> AnalysisResult {
    analysis.with_provenance(
        crate::state::AnalysisResultProvenance::new(
            source_instance_id,
            ObjectRevision::INITIAL,
            ContentDigest::from_bytes([0x5a; 32]),
            Vec::new(),
        )
        .expect("test provenance is internally valid"),
    )
}

#[test]
fn golden_regression_authority_is_scoped_to_the_active_plan() {
    let owner = crate::product::SimulationPlanId::new();
    let other = crate::product::SimulationPlanId::new();
    let run = sealed_run(
        1,
        owner,
        AnalysisInstanceId::new(),
        2,
        AnalysisResult::new(1, AnalysisType::Ac, "AC"),
    );

    assert!(validate_regression_run_for_plan(&run, owner).is_ok());
    let error = validate_regression_run_for_plan(&run, other).unwrap_err();
    assert!(error.contains("another test"), "{error}");
    assert!(
        !error.contains(&owner.to_string()) && !error.contains(&other.to_string()),
        "the refusal names the tests, not their keys: {error}"
    );
}

/// Every page says when its run was made before the test, the circuit or its
/// models changed, and the navigator ticks nothing such a run passed.
#[test]
fn every_page_says_that_its_run_is_out_of_date() {
    use super::raster::{
        VerifyStage, page_input, page_pass, seed_monte_carlo, seed_reference, seed_soa,
    };
    use crate::workbench::docks::navigator::verify::{FlowMark, verification_flow_presentation};
    use rspice_simulation_contract::run_setup::TestSetup;

    fn painted(shape: &egui::Shape, words: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(text) => words.push(text.galley.text().to_owned()),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| painted(shape, words)),
            _ => {}
        }
    }

    type Seed = fn(&mut Model);
    let pages: [(VerificationPage, Seed); 5] = [
        (VerificationPage::Specifications, seed_corner),
        (VerificationPage::Corners, seed_corner),
        (VerificationPage::MonteCarlo, seed_monte_carlo),
        (VerificationPage::Checks, seed_soa),
        (VerificationPage::Reference, seed_reference),
    ];
    for (page, seed) in pages {
        let mut harness = SimulateTestHost::harness();
        seed(&mut harness.model);
        let model = &mut harness.model;
        let test = model.sim_setup.stable_analysis_plan().expect("a test").id();
        let kept = TestSetup::of(
            &model.sim_setup,
            &model.workspace.content.simulation_plan_payloads,
            test,
        )
        .and_then(|setup| setup.kept(None, Vec::new(), Vec::new()))
        .expect("the test is kept");
        let shown = model.simulation.active_run_index().expect("a run is shown");
        let number = model.simulation.retained.runs[shown].id;
        model.simulation.retained.runs[shown].setup = Some(kept);

        let ctx = egui::Context::default();
        crate::ui::Theme::default().apply(&ctx);
        let said = |harness: &mut FeatureHarness<SimulateFeature>| {
            harness.model.refresh_kept_setups();
            harness.open(page);
            let mut words = Vec::new();
            for _ in 0..3 {
                let (output, _) = page_pass(&ctx, page_input(Vec::new()), |ui| harness.draw(ui));
                words.clear();
                for clipped in &output.shapes {
                    painted(&clipped.shape, &mut words);
                }
            }
            let since = format!("The test has changed since Run {number}");
            let mark = verification_flow_presentation(&harness.model, &harness.state, page).mark;
            (words.iter().any(|words| words.starts_with(&since)), mark)
        };
        let (changed, _) = said(&mut harness);
        assert!(!changed, "{page:?}: nothing has changed yet");
        harness
            .model
            .sim_setup
            .stable_analysis_plan_mut()
            .expect("a test")
            .insert(rspice_simulation_contract::analysis_kind::AnalysisKind::Noise)
            .expect("the test takes another analysis");
        let (changed, mark) = said(&mut harness);
        assert!(changed, "{page:?}: the test has changed");
        assert_ne!(mark, FlowMark::Passed, "{page:?}");
    }
}

/// Every page's export asks in the same picker, and the status bar names the
/// file it wrote, or the page says why it wrote none.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn an_export_says_which_file_it_wrote_or_why_it_wrote_none() {
    use super::raster::{page_input, page_pass};
    use crate::io::file_exchange::{ScriptedChoice, script_next_choice, take_pickers_opened};

    let folder =
        std::env::temp_dir().join(format!("rspice-verify-export-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&folder).expect("the scratch directory is made");
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    let _ = take_pickers_opened();
    for (page, kind) in [
        (VerificationPage::Corners, export::CORNERS),
        (VerificationPage::Reference, export::REFERENCE),
    ] {
        let mut harness = SimulateTestHost::harness();
        harness.open(page);
        let frame = |harness: &mut FeatureHarness<SimulateFeature>| {
            let _ = page_pass(&ctx, page_input(Vec::new()), |ui| harness.draw(ui));
        };
        frame(&mut harness);
        let path = folder.join(kind.fallback_name);
        script_next_choice(ScriptedChoice::Chose(path.clone()));
        let session = &mut harness.state.verification;
        export::save(&ctx, session, kind, b"1,2".to_vec());
        frame(&mut harness);
        assert_eq!(std::fs::read(&path).expect("the file is written"), b"1,2");
        assert_eq!(
            harness.wb.prompt.as_ref().map(|said| said.text.clone()),
            Some(format!("Saved {}.", kind.fallback_name))
        );

        let taken = folder.join(format!("taken.{}", kind.extensions[0]));
        std::fs::create_dir(&taken).expect("a folder has the name");
        script_next_choice(ScriptedChoice::Chose(taken));
        let session = &mut harness.state.verification;
        export::save(&ctx, session, kind, b"1,2".to_vec());
        frame(&mut harness);
        let problem = harness.state.verification.action_problem.as_deref();
        assert!(
            problem.is_some_and(|problem| problem.starts_with(kind.subject)),
            "{problem:?}"
        );
        assert_eq!(take_pickers_opened(), [kind.label, kind.label]);
    }
    let _ = std::fs::remove_dir_all(&folder);
}

#[test]
fn selecting_a_golden_regression_baseline_pins_its_dataset_atomically() {
    let mut harness = SimulateTestHost::harness();
    let plan_id = harness
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("default plan")
        .id();
    let source_id = AnalysisInstanceId::new();
    let baseline = sealed_run(
        1,
        plan_id,
        source_id,
        2,
        AnalysisResult::new(1, AnalysisType::Ac, "baseline")
            .with_measurements(vec![rspice_core::MeasureResult::success("gain", 1.0)]),
    );
    let baseline_id = baseline.run_id;
    let candidate = sealed_run(
        2,
        plan_id,
        source_id,
        2,
        AnalysisResult::new(1, AnalysisType::Ac, "candidate")
            .with_measurements(vec![rspice_core::MeasureResult::success("gain", 1.0)]),
    );
    harness.model.simulation.retained.runs = vec![candidate, baseline].into();
    assert!(harness.model.simulation.select_run(0));

    commit_regression_baseline(&mut harness.cx(), baseline_id).expect("baseline commits");

    assert!(
        harness
            .model
            .simulation
            .retained
            .run_by_stable_id(baseline_id)
            .expect("baseline remains retained")
            .retention()
            .is_pinned()
    );
    assert_eq!(
        harness
            .model
            .workspace
            .content
            .plan_data(plan_id)
            .and_then(|payload| payload.regression_baseline_run),
        Some(baseline_id)
    );
}

#[test]
fn verification_requires_an_explicit_active_run_selection() {
    let mut harness = SimulateTestHost::harness();
    harness
        .model
        .simulation
        .retained
        .runs
        .push(SimulationRun::new(1));
    harness.model.simulation.place_shown_run(None);

    assert!(verification_run(&harness.model).is_none());
}

const RUNS: Runs = Runs {
    reference: 38,
    current: 41,
};

/// The rows of `current` against `reference`, with waveforms and no
/// tolerance.
fn rows(reference: &SimulationRun, current: &SimulationRun) -> Vec<ReferenceRow> {
    reference_rows(
        reference,
        current,
        &[],
        crate::state::RegressionSpecificationPolicy::LimitAndWaveform,
    )
}

/// The rows that compare measurements, by name and value.
fn measured(rows: &[ReferenceRow]) -> Vec<(&str, f64, f64)> {
    rows.iter()
        .filter_map(|row| match row.values {
            Values::Measurement { reference, current } => {
                Some((row.name.as_str(), reference, current))
            }
            _ => None,
        })
        .collect()
}

/// What the rows that could not be compared say, by name.
fn gaps(rows: &[ReferenceRow]) -> Vec<(&str, &str)> {
    rows.iter()
        .filter_map(|row| match &row.values {
            Values::Gap { detail, .. } => Some((row.name.as_str(), detail.as_str())),
            _ => None,
        })
        .collect()
}

#[test]
fn regression_evidence_uses_only_aligned_finite_measurements() {
    let source_instance_id = AnalysisInstanceId::new();
    let mut baseline = SimulationRun::new(38);
    baseline.add_analysis(attributed_with_id(
        AnalysisResult::new(1, AnalysisType::Ac, "baseline").with_measurements(vec![
            rspice_core::MeasureResult::success("gain", 40.0),
            rspice_core::MeasureResult::success("bandwidth", 100.0),
            rspice_core::MeasureResult::success("baseline_only", 1.0),
        ]),
        source_instance_id,
    ));
    let mut current = SimulationRun::new(41);
    current.add_analysis(attributed_with_id(
        AnalysisResult::new(1, AnalysisType::Ac, "candidate").with_measurements(vec![
            rspice_core::MeasureResult::success("GAIN", 40.4),
            rspice_core::MeasureResult::success("bandwidth", 103.0),
            rspice_core::MeasureResult::success("candidate_only", 2.0),
        ]),
        source_instance_id,
    ));

    let rows = rows(&baseline, &current);
    assert_eq!(
        measured(&rows),
        [("bandwidth", 100.0, 103.0), ("gain", 40.0, 40.4)]
    );
    assert_eq!(
        gaps(&rows),
        [
            ("candidate_only", "Run 38 did not measure it."),
            ("baseline_only", "Run 41 did not measure it."),
        ]
    );
    assert_eq!(Signals::of(&rows).tally().differ, 2);
}

#[test]
fn regression_evidence_retains_finite_goal_misses() {
    let source_instance_id = AnalysisInstanceId::new();
    let missed = |value: f64| {
        let mut measurement = rspice_core::MeasureResult::success("gain", value);
        measurement.expected = Some(41.0);
        measurement.tolerance = Some(0.1);
        measurement.passed = false;
        measurement.error = Some("value misses GOAL".to_owned());
        measurement
    };
    let run = |number: u64, value: f64| {
        let mut run = SimulationRun::new(number);
        run.add_analysis(attributed_with_id(
            AnalysisResult::new(1, AnalysisType::Ac, "AC").with_measurements(vec![missed(value)]),
            source_instance_id,
        ));
        run
    };
    let rows = rows(&run(38, 40.0), &run(41, 40.2));
    assert_eq!(measured(&rows), [("gain", 40.0, 40.2)]);
}

#[test]
fn regression_waveforms_align_by_stable_source_and_signal_identity() {
    let source_instance_id = AnalysisInstanceId::new();
    let trace = |name: &str| RetainedTrace::new(name, vec![0.0, 1.0], vec![0.0, 1.0], "#ffffff");
    let mut baseline = SimulationRun::new(38);
    baseline.add_analysis(attributed_with_id(
        AnalysisResult::new(9, AnalysisType::Transient, "unrelated transient")
            .with_waveforms(vec![trace("v(OUT)")]),
        AnalysisInstanceId::new(),
    ));
    baseline.add_analysis(attributed_with_id(
        AnalysisResult::new(1, AnalysisType::Transient, "baseline")
            .with_waveforms(vec![trace("V(in)"), trace("V(out)")]),
        source_instance_id,
    ));
    let mut current = SimulationRun::new(41);
    current.add_analysis(attributed_with_id(
        AnalysisResult::new(1, AnalysisType::Transient, "candidate")
            .with_waveforms(vec![trace("v(OUT)"), trace("V(other)")]),
        source_instance_id,
    ));

    let rows = rows(&baseline, &current);
    let compared = rows
        .iter()
        .filter_map(|row| match row.values {
            Values::Waveform {
                reference, current, ..
            } => Some((reference, current)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(compared.len(), 1);
    let (reference, own) = compared[0];
    assert_eq!((reference.analysis, reference.waveform), (1, 1));
    assert_eq!((own.analysis, own.waveform), (0, 0));
    assert_eq!(
        gaps(&rows),
        [
            ("V(other)", "Run 38 has no such waveform."),
            ("V(in)", "Run 41 has no such waveform."),
            (
                "unrelated transient",
                "Run 41 has no result of this analysis."
            ),
        ]
    );
}

fn tolerance_rule(
    target: crate::state::RegressionTargetSelector,
    method: crate::state::RegressionComparisonMethod,
) -> crate::state::RegressionToleranceRule {
    crate::state::RegressionToleranceRule {
        target,
        method,
        absolute_tolerance: 0.0,
        relative_tolerance: 0.0,
        time_skew_allowance: 0.0,
        comparison_window: None,
    }
}

fn plan_target(
    kind: crate::state::RegressionTargetKind,
    name: &str,
) -> crate::state::RegressionTargetSelector {
    crate::state::RegressionTargetSelector {
        source_domain: crate::state::AnalysisResultSourceDomain::SimulationPlan,
        source_instance_id: AnalysisInstanceId::new(),
        kind,
        name: name.to_owned(),
        occurrence: 0,
    }
}

#[test]
fn scalar_regression_verdict_uses_persisted_absolute_and_relative_contract() {
    let judged = |rule: &crate::state::RegressionToleranceRule| match measurement_verdict(
        100.0,
        101.5,
        Some(rule),
    ) {
        RegressionVerdict::Pass { .. } => true,
        RegressionVerdict::Fail { .. } => false,
        other => panic!("{other:?}"),
    };
    let mut rule = tolerance_rule(
        plan_target(crate::state::RegressionTargetKind::Measurement, "gain"),
        crate::state::RegressionComparisonMethod::AbsoluteRelativeEnvelope,
    );
    rule.absolute_tolerance = 0.5;
    rule.relative_tolerance = 0.01;
    assert!(judged(&rule));

    rule.relative_tolerance = 0.005;
    assert!(!judged(&rule));

    rule.method = crate::state::RegressionComparisonMethod::PointwiseRelative;
    rule.absolute_tolerance = 2.0;
    rule.relative_tolerance = 0.01;
    assert!(judged(&rule));

    rule.absolute_tolerance = 0.4;
    rule.relative_tolerance = 0.01;
    assert!(!judged(&rule));

    assert_eq!(
        measurement_verdict(100.0, 101.5, None),
        RegressionVerdict::NotConfigured
    );
}

/// How `current` is judged against `reference`, both over seconds.
fn judged(
    reference: (&[f64], &[f64]),
    current: (&[f64], &[f64]),
    rule: &crate::state::RegressionToleranceRule,
) -> (Result<Found, String>, RegressionVerdict) {
    let trace = |(x, y): (&[f64], &[f64])| RetainedTrace::new("V(out)", x.to_vec(), y.to_vec(), "");
    let found = compare_waveforms(
        &trace(reference),
        &trace(current),
        Some(rule),
        ("V", "s"),
        RUNS,
    );
    let verdict = waveform_verdict(&found, Some(rule), "s", RUNS);
    (found, verdict)
}

fn waveform_rule() -> crate::state::RegressionToleranceRule {
    tolerance_rule(
        plan_target(crate::state::RegressionTargetKind::Waveform, "v(out)"),
        crate::state::RegressionComparisonMethod::AbsoluteRelativeEnvelope,
    )
}

#[test]
fn waveform_envelope_interpolates_within_skew_and_window() {
    let baseline = (&[0.0, 1.0, 2.0][..], &[0.0, 1.0, 0.0][..]);
    let candidate = (&[0.1, 1.1, 2.1][..], &[0.0, 1.0, 0.0][..]);
    let mut rule = waveform_rule();
    rule.time_skew_allowance = 0.100_000_1;
    rule.comparison_window = Some(crate::state::RegressionComparisonWindow {
        start: 0.5,
        end: 1.5,
    });
    let (_, verdict) = judged(baseline, candidate, &rule);
    assert!(
        matches!(verdict, RegressionVerdict::Pass { .. }),
        "{verdict:?}"
    );

    rule.time_skew_allowance = 0.01;
    let (_, verdict) = judged(baseline, candidate, &rule);
    assert!(
        matches!(verdict, RegressionVerdict::Fail { .. }),
        "{verdict:?}"
    );
}

#[test]
fn symmetric_waveform_envelope_rejects_candidate_only_spike_and_missing_coverage() {
    let baseline = (&[0.0, 1.0, 2.0][..], &[0.0, 0.0, 0.0][..]);
    let mut rule = waveform_rule();
    rule.absolute_tolerance = 0.1;
    rule.time_skew_allowance = 0.6;
    let spike = (
        &[0.0, 0.5, 1.0, 1.5, 2.0][..],
        &[0.0, 0.0, 10.0, 0.0, 0.0][..],
    );
    let (_, verdict) = judged(baseline, spike, &rule);
    assert_eq!(
        verdict,
        RegressionVerdict::Fail {
            delta: Some((10.0, 0.1)),
            detail: "It leaves the tolerance furthest at 1 s.".to_owned(),
        }
    );

    // The current run stops short of the reference at both ends.
    rule.time_skew_allowance = 0.1;
    let truncated = (&[0.5, 1.0, 1.5][..], &[0.0, 0.0, 0.0][..]);
    let (_, verdict) = judged(baseline, truncated, &rule);
    assert_eq!(
        verdict,
        RegressionVerdict::Fail {
            delta: Some((0.0, 0.1)),
            detail: "Run 41 covers 500 ms to 1.5 s of 0 s to 2 s.".to_owned(),
        }
    );
}

#[test]
fn waveform_window_evaluates_interpolated_inclusive_boundaries() {
    let baseline = (&[0.0, 1.0, 2.0][..], &[0.0, 0.0, 0.0][..]);
    let candidate = (&[0.0, 1.0, 2.0][..], &[2.0, 0.0, 2.0][..]);
    let mut rule = waveform_rule();
    rule.comparison_window = Some(crate::state::RegressionComparisonWindow {
        start: 0.5,
        end: 1.5,
    });
    let (_, verdict) = judged(baseline, candidate, &rule);
    assert!(
        matches!(verdict, RegressionVerdict::Fail { .. }),
        "equal stored interior knots must not hide different interpolated window boundaries"
    );

    // A window past the end of a run judges nothing.
    rule.comparison_window = Some(crate::state::RegressionComparisonWindow {
        start: 0.5,
        end: 2.5,
    });
    let (_, verdict) = judged(baseline, candidate, &rule);
    assert_eq!(
        verdict,
        RegressionVerdict::NotEvaluated(
            "Run 38 has no value at 2.5 s, where the comparison window ends.".to_owned()
        )
    );
}

/// A waveform that drifts by a little early on and by far more later states
/// the larger, and where it is.
#[test]
fn a_failing_waveform_states_its_largest_change() {
    let mut rule = waveform_rule();
    rule.absolute_tolerance = 1.0e-3;
    let x = &[0.0, 1.0, 2.0, 3.0, 4.0][..];
    let (found, verdict) = judged((x, &[0.0; 5]), (x, &[0.0, 1.1e-3, 0.0, 2.0, 0.0]), &rule);
    let largest = found.expect("compared").envelope.largest.expect("a change");
    assert_eq!((largest.x, largest.difference), (3.0, 2.0));
    assert_eq!(
        verdict,
        RegressionVerdict::Fail {
            delta: Some((2.0, 1.0e-3)),
            detail: "It leaves the tolerance furthest at 3 s.".to_owned(),
        }
    );
}

#[test]
fn coverage_union_blocks_dropped_measurement_waveform_analysis_and_orphan_rule() {
    use crate::state::RegressionSpecificationPolicy;

    let source_id = AnalysisInstanceId::new();
    let mut baseline = SimulationRun::new(1);
    baseline.add_analysis(attributed_with_id(
        AnalysisResult::new(1, AnalysisType::Transient, "baseline")
            .with_measurements(vec![rspice_core::MeasureResult::success("gain", 10.0)])
            .with_waveforms(vec![RetainedTrace::new(
                "V(out)",
                vec![0.0, 1.0],
                vec![0.0, 1.0],
                "#fff",
            )]),
        source_id,
    ));
    baseline.add_analysis(attributed_with_id(
        AnalysisResult::new(2, AnalysisType::DcOp, "dropped empty analysis"),
        AnalysisInstanceId::new(),
    ));
    let mut candidate = SimulationRun::new(2);
    candidate.add_analysis(attributed_with_id(
        AnalysisResult::new(1, AnalysisType::Transient, "candidate"),
        source_id,
    ));
    let orphan = plan_target(crate::state::RegressionTargetKind::Measurement, "orphan");
    let rules = vec![tolerance_rule(
        orphan.clone(),
        crate::state::RegressionComparisonMethod::AbsoluteRelativeEnvelope,
    )];

    let rows = |policy| reference_rows(&baseline, &candidate, &rules, policy);
    let all = rows(RegressionSpecificationPolicy::LimitAndWaveform);
    assert_eq!(
        gaps(&all),
        [
            ("gain", "Run 2 did not measure it."),
            ("V(out)", "Run 2 has no such waveform."),
            (
                "dropped empty analysis",
                "Run 2 has no result of this analysis."
            ),
            ("orphan", "Neither run holds this rule's target."),
        ]
    );
    let orphans = all
        .iter()
        .filter(|row| row.orphan())
        .map(|row| row.target.clone())
        .collect::<Vec<_>>();
    assert_eq!(orphans, [Some(orphan)]);
    let tally = Signals::of(&all).tally();
    assert_eq!(tally.not_compared, 4);
    assert!(!tally.holds());

    let limits = rows(RegressionSpecificationPolicy::LimitOnly);
    assert_eq!(limits.len(), 3);
    assert!(limits.iter().all(|row| row.name != "V(out)"));
}

#[test]
fn every_supported_waveform_method_rejects_nonfinite_and_nonmonotonic_samples() {
    assert_eq!(crate::state::RegressionComparisonMethod::ALL.len(), 2);
    assert!(
        serde_json::from_str::<crate::state::RegressionComparisonMethod>("\"feature_landmarks\"")
            .is_err()
    );
    let baseline = (&[0.0, 1.0, 2.0][..], &[0.0, 1.0, 0.0][..]);
    for method in crate::state::RegressionComparisonMethod::ALL {
        let mut rule = waveform_rule();
        rule.method = method;
        for (invalid, why) in [
            (
                (&[0.0, 2.0, 1.0][..], &[0.0, 0.0, 0.0][..]),
                "The waveform of Run 41 does not run forward along its axis.",
            ),
            (
                (&[0.0, 1.0, 2.0][..], &[0.0, f64::NAN, 0.0][..]),
                "The waveform of Run 41 holds a value that is not finite.",
            ),
        ] {
            let (_, verdict) = judged(baseline, invalid, &rule);
            assert_eq!(verdict, RegressionVerdict::NotEvaluated(why.to_owned()));
        }
    }
}

#[test]
fn legacy_and_incomplete_runs_are_not_eligible_regression_datasets() {
    let source_id = AnalysisInstanceId::new();
    let mut legacy = SimulationRun::new(1);
    legacy.add_analysis(
        AnalysisResult::new(1, AnalysisType::Ac, "legacy").with_provenance(
            crate::state::AnalysisResultProvenance::new_with_source_domain(
                crate::state::AnalysisResultSourceDomain::LegacyUnclassified,
                source_id,
                ObjectRevision::INITIAL,
                ContentDigest::from_bytes([0x31; 32]),
                Vec::new(),
            )
            .unwrap(),
        ),
    );
    legacy
        .restore_provenance(crate::state::SimulationRunProvenance::LegacyPreparedUnclassified)
        .unwrap();
    assert!(regression_run_seal(&legacy).is_err());

    let plan_id = crate::product::SimulationPlanId::new();
    let complete = sealed_run(
        2,
        plan_id,
        AnalysisInstanceId::new(),
        2,
        AnalysisResult::new(1, AnalysisType::Ac, "complete"),
    );
    let mut incomplete = complete.clone();
    incomplete.analyses.clear();
    assert_eq!(
        regression_run_seal(&incomplete).unwrap_err(),
        "Run 2 has not finished."
    );
    incomplete
        .restore_lifecycle(crate::state::SimulationRunLifecycle::Aborted, 1.0)
        .expect("a finite elapsed time");
    assert_eq!(
        regression_run_seal(&incomplete).unwrap_err(),
        "Run 2 is incomplete: it has 0 of its 1 results."
    );
}

fn receipt() -> RegressionReceipt {
    let digest = |byte| ContentDigest::from_bytes([byte; 32]);
    RegressionReceipt {
        plan_id: crate::product::SimulationPlanId::new(),
        plan_revision: ObjectRevision::INITIAL,
        tolerance_digest: digest(1),
        baseline_run: crate::product::RunId::new(),
        candidate_run: crate::product::RunId::new(),
        baseline_dataset: crate::product::DatasetId::new(),
        candidate_dataset: crate::product::DatasetId::new(),
        baseline: RegressionRunSeal {
            content_digest: digest(2),
            authority_digest: digest(4),
        },
        candidate: RegressionRunSeal {
            content_digest: digest(3),
            authority_digest: digest(5),
        },
    }
}

#[test]
fn ci_documents_are_deterministic_receipt_bound_and_cover_the_full_matrix() {
    let receipt = receipt();
    let cases = vec![
        RegressionExportCase {
            name: "measurement::gain".to_owned(),
            detail: "worst_delta=0".to_owned(),
            disposition: RegressionExportDisposition::Pass,
        },
        RegressionExportCase {
            name: "waveform::v(out)".to_owned(),
            detail: "envelope exceeded <limit>".to_owned(),
            disposition: RegressionExportDisposition::Failure,
        },
        RegressionExportCase {
            name: "coverage::analysis".to_owned(),
            detail: "candidate missing".to_owned(),
            disposition: RegressionExportDisposition::Blocked,
        },
    ];
    let first = regression_ci_documents(&receipt, &cases).unwrap();
    let second = regression_ci_documents(&receipt, &cases).unwrap();
    assert_eq!(first, second);
    assert_eq!(first.0.matches("<testcase ").count(), 3);
    assert!(first.0.contains("tests=\"3\" failures=\"1\" errors=\"1\""));
    assert!(
        first
            .0
            .contains(&receipt.candidate.content_digest.to_string())
    );
    assert!(first.0.contains("envelope exceeded &lt;limit&gt;"));
    assert!(first.1.contains("1..3"));
    assert!(first.1.contains("not ok 2 - waveform::v(out)"));
    assert!(
        first
            .1
            .contains(&receipt.baseline.authority_digest.to_string())
    );
}

#[test]
fn empty_regression_matrix_exports_one_blocked_case_and_xml_controls_fail_closed() {
    let cases = regression_export_cases(&[], false);
    assert_eq!(cases.len(), 1);
    assert_eq!(cases[0].name, "coverage::no_comparable_targets");
    assert_eq!(cases[0].disposition, RegressionExportDisposition::Blocked);
    let receipt = receipt();
    let (junit, tap) = regression_ci_documents(&receipt, &cases).unwrap();
    assert!(junit.contains("tests=\"1\" failures=\"0\" errors=\"1\""));
    assert!(tap.contains("not ok 1 - coverage::no_comparable_targets"));
    assert!(xml_escape("illegal\u{1}control").is_err());
    assert_eq!(xml_escape("safe < value").unwrap(), "safe &lt; value");

    // A run of several points names the point of each case.
    let source = AnalysisInstanceId::new();
    let target = crate::state::RegressionTargetSelector {
        source_domain: crate::state::AnalysisResultSourceDomain::ManualDeck,
        source_instance_id: source,
        kind: crate::state::RegressionTargetKind::Measurement,
        name: "gain".to_owned(),
        occurrence: 2,
    };
    let row = ReferenceRow {
        target: Some(target),
        point: Some(rspice_results::point_readings::PointPlace {
            name: Some("SS_hot".to_owned()),
            kind: rspice_results::point_readings::PointKind::Corner,
        }),
        name: "gain".to_owned(),
        values: Values::Measurement {
            reference: 1.0,
            current: 1.0,
        },
        unit: String::new(),
        rule: None,
        verdict: Some(RegressionVerdict::Pass {
            worst_delta: 0.0,
            allowed_delta: 0.0,
        }),
    };
    let name = |points: bool| {
        regression_export_cases(std::slice::from_ref(&row), points)[0]
            .name
            .clone()
    };
    assert_eq!(
        name(false),
        format!("measurement::manual_deck::{source}::gain[2]")
    );
    assert_eq!(
        name(true),
        format!("measurement::manual_deck::{source}::gain[2]::SS_hot")
    );
}

#[test]
fn comparison_window_parser_is_unit_safe_and_fail_closed() {
    assert_eq!(
        parse_regression_window("1m … 20m").unwrap(),
        Some(crate::state::RegressionComparisonWindow {
            start: 1e-3,
            end: 20e-3,
        })
    );
    assert_eq!(parse_regression_window("full domain").unwrap(), None);
    assert!(parse_regression_window("20m … 1m").is_err());
    assert!(parse_regression_window("not a window").is_err());
}

#[test]
fn tolerance_digest_is_order_independent_and_a_receipt_names_what_a_run_holds() {
    let target = |name: &str| crate::state::RegressionTargetSelector {
        source_domain: crate::state::AnalysisResultSourceDomain::SimulationPlan,
        source_instance_id: AnalysisInstanceId::from_namespace(
            uuid::Uuid::NAMESPACE_OID,
            name.as_bytes(),
        ),
        kind: crate::state::RegressionTargetKind::Measurement,
        name: name.to_owned(),
        occurrence: 0,
    };
    let mut first = tolerance_rule(
        target("gain"),
        crate::state::RegressionComparisonMethod::AbsoluteRelativeEnvelope,
    );
    first.absolute_tolerance = 0.1;
    let mut second = tolerance_rule(
        target("settling"),
        crate::state::RegressionComparisonMethod::PointwiseRelative,
    );
    second.relative_tolerance = 0.02;
    let digest = regression_tolerance_digest(&[first.clone(), second.clone()]);
    assert_eq!(
        digest,
        regression_tolerance_digest(&[second.clone(), first.clone()])
    );
    second.relative_tolerance = 0.03;
    let changed_digest = regression_tolerance_digest(&[first, second]);
    assert_ne!(digest, changed_digest);

    let mut run = sealed_run(
        2,
        crate::product::SimulationPlanId::new(),
        AnalysisInstanceId::new(),
        2,
        AnalysisResult::new(1, AnalysisType::Ac, "candidate")
            .with_measurements(vec![rspice_core::MeasureResult::success("gain", 1.0)]),
    );
    let before = regression_run_seal(&run).unwrap();
    assert_eq!(before, regression_run_seal(&run).unwrap());
    run.analyses[0].measurements[0].value = Some(1.25);
    let after = regression_run_seal(&run).unwrap();
    assert_ne!(before.content_digest, after.content_digest);
    assert_eq!(before.authority_digest, after.authority_digest);
}

/// Verify must not judge a dataset the studio refuses.
///
/// The run's own measured values stay on the page — it did measure them — but
/// a run another plan owns answers none of this plan's limits, so no limit
/// reaches the table and nothing in it is judged.
#[test]
fn verify_refuses_the_datasets_the_studio_refuses_and_names_why() {
    use crate::state::EvidenceDomain;

    assert!(EvidenceDomain::ThisPlan.answers_a_plan_limit());
    assert!(EvidenceDomain::Legacy.answers_a_plan_limit());
    for refused in [
        EvidenceDomain::AnotherPlan,
        EvidenceDomain::ManualDeck,
        EvidenceDomain::NoDataset,
    ] {
        assert!(
            !refused.answers_a_plan_limit(),
            "{refused:?} must not answer a plan's limit"
        );
        assert!(
            refused.refusal().is_some(),
            "{refused:?} must state why it cannot, or the surface goes silently blank"
        );
    }

    let mut harness = corner_app();
    let refresh = |harness: &mut FeatureHarness<SimulateFeature>| {
        let model = &mut harness.model;
        model
            .simulation
            .refresh_verification(&model.sim_setup, &model.workspace.content);
    };
    refresh(&mut harness);
    assert_eq!(
        verification_evidence_domain(&harness.model),
        EvidenceDomain::Legacy,
        "the corner fixture's run predates receipts, which Verify reads"
    );
    let sheet = harness
        .model
        .simulation
        .verification_sheet()
        .expect("a sheet");
    assert!(
        sheet.is_judged() && sheet.rows.len() == 4,
        "and its four limits are this plan's"
    );

    // The same run, now owned by a plan that is not the one being read.
    let plan_id = harness
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("default plan")
        .id();
    let other = crate::product::SimulationPlanId::new();
    let analysis = harness.model.simulation.retained.runs[0].analyses[0].clone();
    let source = analysis
        .provenance()
        .expect("the fixture attributes its analysis")
        .source_instance_id();
    harness.model.simulation.retained.runs =
        vec![super::raster::sealed_run(3, other, source, 19, analysis)].into();
    harness.model.simulation.place_shown_run(Some(0));
    refresh(&mut harness);

    assert_ne!(other, plan_id);
    assert_eq!(
        verification_evidence_domain(&harness.model),
        EvidenceDomain::AnotherPlan
    );
    let sheet = harness
        .model
        .simulation
        .verification_sheet()
        .expect("the test's limits");
    assert!(
        !sheet.is_judged(),
        "another plan's dataset answers none of this plan's limits"
    );
    assert!(
        sheet.rows.len() == 4
            && sheet
                .rows
                .iter()
                .flat_map(|row| &row.cells)
                .all(|cell| cell.value.is_none()),
        "its limits stand without a value of the other test's run"
    );
    assert!(verification_run(&harness.model).is_none());
}

/// Verify states the open test: opened on another test's run it shows that
/// test's own newest, and never a reference another test set.
#[test]
fn verify_opens_on_the_open_tests_own_newest_run() {
    let mut harness = corner_app();
    let plan = harness
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("default plan")
        .id();
    let other = crate::product::SimulationPlanId::new();
    let run = |number: u64, plan| {
        super::raster::sealed_run(
            number,
            plan,
            crate::product::AnalysisInstanceId::new(),
            19,
            AnalysisResult::new(1, AnalysisType::Transient, "TRAN"),
        )
    };
    let runs = vec![run(36, other), run(35, plan), run(34, plan)];
    let others = runs[0].run_id;
    harness.model.simulation.retained.runs = runs.into();
    harness.model.simulation.place_shown_run(Some(0));
    harness.state.verification.regression_baseline_run = Some(others);
    assert_eq!(reference_run(&harness.model, &harness.state), None);

    let shown = |harness: &FeatureHarness<SimulateFeature>| {
        harness.model.simulation.active_run().map(|run| run.id)
    };
    harness.model.simulation.show_own_run_of(plan);
    assert_eq!(shown(&harness), Some(35));

    // The reader's own choice among the test's runs stays, and so does the
    // run shown where the test has none.
    assert!(harness.model.simulation.select_run(2));
    harness.model.simulation.show_own_run_of(plan);
    assert_eq!(shown(&harness), Some(34));
    let empty = crate::product::SimulationPlanId::new();
    harness.model.simulation.show_own_run_of(empty);
    assert_eq!(shown(&harness), Some(34));
}

// ---------------------------------------------------------------------------
// The page grammar: corners and SOA
// ---------------------------------------------------------------------------

/// A seven-corner run of four limited outputs and two node voltages: gain
/// fails at SS 125 °C, and phase margin and supply current sit near their
/// limits at FF 125 °C.
fn corner_app() -> FeatureHarness<SimulateFeature> {
    let mut harness = SimulateTestHost::harness();
    seed_corner(&mut harness.model);
    harness
}
