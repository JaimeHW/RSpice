//! What the navigator is allowed to claim about a run.
//!
//! Each view's result is counted from what that view draws, and its mark
//! says what the view found; the runs list puts the newest first, marks each
//! run's verdict and the reference.

use super::super::verify::{
    FlowMark, VerificationFlowPresentation, VerifyNavigator, checks_flow, run_flow, run_time,
    short_stamp, verification_flow_presentation, verify,
};
use super::FLOW_ROW_HEIGHT;
use crate::product::{AnalysisInstanceId, ContentDigest, ObjectRevision};
use crate::state::VerificationPage;
use crate::state::{AnalysisResult, AnalysisType, SimulationRun, SimulationState};
use crate::ui::widgets::Problem;
use crate::workbench::app_state::Model;
use crate::workbench::framework::feature::harness::FeatureHarness;
use crate::workbench::simulate::SimulateFeature;
use crate::workbench::simulate::test_host::SimulateTestHost;
use crate::workbench::slots::SimulateState;
use crate::workbench::surfaces::verify::raster::sealed_run;
use crate::workbench::surfaces::verify::set_reference_run;
use rspice_results::yield_analysis::{
    DistributionStats, MonteCarloSamplingMode, YieldAnalysisProvenance, YieldResult, YieldSpec,
};
use rspice_ui_kit::raster::HeadlessContext as _;

fn result(trail: Vec<bool>) -> YieldResult {
    let pass_count = trail.iter().filter(|passes| **passes).count();
    YieldResult {
        spec: YieldSpec::lower("gain", 0.0, ""),
        total_runs: trail.len(),
        pass_count,
        fail_count: trail.len() - pass_count,
        yield_percent: pass_count as f64 / trail.len() as f64 * 100.0,
        stats: DistributionStats::default(),
        samples: vec![1.0; trail.len()],
        trail,
    }
}

/// The Checks row counts the run's checks as the Checks view lists them, and
/// leads with the worst one's mark.
#[test]
fn the_checks_flow_counts_the_checks_the_run_holds() {
    let mut model = Model::session_start();
    let evaluation = crate::state::SoaEvaluationEvidence {
        duration: None,
        thresholds: Default::default(),
        envelope: None,
        derating: None,
        device_id: "M1".to_owned(),
        parameter: crate::state::SoaParameterEvidence::DrainSourceVoltage,
        limit_value: 3.3,
        worst_actual_value: 3.0,
        worst_time_s: 1.0e-9,
        sample_count: 2,
        unit: "V".to_owned(),
        description: "Maximum drain-source voltage".to_owned(),
        verdict: crate::state::SoaRuleVerdictEvidence::Warning,
    };
    let mut analysis = AnalysisResult::new(1, AnalysisType::Transient, "TRAN").with_provenance(
        crate::state::AnalysisResultProvenance::new(
            AnalysisInstanceId::new(),
            ObjectRevision::INITIAL,
            ContentDigest::from_bytes([0x5c; 32]),
            Vec::new(),
        )
        .expect("test provenance is valid"),
    );
    analysis.checks.soa = vec![evaluation];
    let mut run = SimulationRun::new(1);
    run.add_analysis(analysis);
    model.simulation.retained.runs = vec![run].into();
    model.simulation.place_shown_run(Some(0));

    model
        .simulation
        .refresh_verification(&model.sim_setup, &model.workspace.content);
    assert_eq!(model.simulation.verification_checks().rows.len(), 1);

    let flow =
        verification_flow_presentation(&model, &SimulateState::default(), VerificationPage::Checks);
    assert_eq!(flow.result, "1 warning");
    assert_eq!(flow.sentence, "1 warning \u{b7} 1 check");
    assert_eq!(flow.mark, FlowMark::Problem(Problem::Warning));
    assert!(!flow.nothing);
}

/// Before any run every view says so, faint, behind a dash.
#[test]
fn every_view_says_there_is_no_run_yet_before_one() {
    let model = Model::session_start();
    for page in VerificationPage::NAVIGATION {
        let flow = verification_flow_presentation(&model, &SimulateState::default(), page);
        assert_eq!(
            flow,
            VerificationFlowPresentation {
                label: page.label().to_owned(),
                result: "No run yet".to_owned(),
                nothing: true,
                sentence: String::new(),
                mark: FlowMark::Nothing,
            }
        );
    }
}

/// The Checks line counts a failed check and one that could not be evaluated
/// as violations and a warning apart from both, leaves out a part with
/// nothing to count, and says nothing for a run that evaluated no check.
#[test]
fn the_checks_line_counts_violations_and_warnings_apart() {
    use crate::workbench::docks::navigator::verify::checks_line;
    use rspice_results::verification::{CheckStatus, Checks};

    let mut model = Model::session_start();
    crate::workbench::surfaces::verify::raster::seed_soa(&mut model);
    model
        .simulation
        .refresh_verification(&model.sim_setup, &model.workspace.content);
    let row = model
        .simulation
        .verification_checks()
        .rows
        .first()
        .cloned()
        .expect("the SOA fixture evaluates checks");
    let checks = |statuses: &[CheckStatus]| Checks {
        points: Vec::new(),
        rows: statuses
            .iter()
            .map(|status| rspice_results::verification::CheckRow {
                status: *status,
                ..row.clone()
            })
            .collect(),
        soa_unchecked: None,
    };
    use CheckStatus::{Error, Fail, Info, Pass, Warning};
    assert_eq!(
        checks_line(&checks(&[
            Fail, Fail, Fail, Error, Warning, Warning, Pass, Pass, Info
        ])),
        (
            "4 violations \u{b7} 2 warnings \u{b7} 9 checks".to_owned(),
            Some(Problem::Failure)
        )
    );
    assert_eq!(
        checks_line(&checks(&[Error, Pass])),
        (
            "1 violation \u{b7} 2 checks".to_owned(),
            Some(Problem::Failure)
        )
    );
    assert_eq!(
        checks_line(&checks(&[Warning, Warning])),
        (
            "2 warnings \u{b7} 2 checks".to_owned(),
            Some(Problem::Warning)
        )
    );
    assert_eq!(
        checks_line(&checks(&[Pass, Info, Pass])),
        ("3 checks".to_owned(), None)
    );
    assert_eq!(checks_line(&Checks::default()), (String::new(), None));

    // The row says the worst part short and leads with what it found: a
    // failure, a warning, a pass, or nothing to judge.
    let flow = |statuses: &[CheckStatus]| {
        let flow = checks_flow("Checks", &checks(statuses));
        (flow.result, flow.mark, flow.nothing)
    };
    assert_eq!(
        flow(&[Fail, Error, Warning, Pass]),
        (
            "2 violations".to_owned(),
            FlowMark::Problem(Problem::Failure),
            false
        )
    );
    assert_eq!(
        flow(&[Warning, Pass]),
        (
            "1 warning".to_owned(),
            FlowMark::Problem(Problem::Warning),
            false
        )
    );
    assert_eq!(
        flow(&[Pass, Info, Pass]),
        ("3 checks".to_owned(), FlowMark::Passed, false)
    );
    assert_eq!(
        flow(&[]),
        ("None in this run".to_owned(), FlowMark::Nothing, true)
    );
    assert_eq!(
        checks_flow("Checks", &checks(&[Fail, Pass])).sentence,
        "1 violation \u{b7} 2 checks"
    );
}

/// A run's start, short: the day and month, the year only when it is not
/// this one, and the time to the minute.
#[test]
fn a_run_says_when_it_started_short() {
    assert_eq!(
        short_stamp((2026, 12, 1), (14, 37), Some(2026)),
        "1 Dec, 2:37 PM"
    );
    assert_eq!(
        short_stamp((2025, 3, 9), (0, 5), Some(2026)),
        "9 Mar 2025, 12:05 AM"
    );
    assert_eq!(
        short_stamp((2026, 7, 21), (12, 0), None),
        "21 Jul 2026, 12:00 PM"
    );
}

/// A run's row leads with its verdict: a failure's mark when it failed, the
/// running indicator while it runs, a dash once it stopped before it was
/// judged, and a tick when it completed with nothing failing. Its result is
/// when it started, after "Failed" or "Stopped" for a run that did not
/// finish and "Reference" for the plan's reference; hovering it says its full
/// label and how it ended.
#[test]
fn a_run_row_leads_with_its_verdict_and_says_when_it_started() {
    use crate::state::SimulationRunLifecycle::{Aborted, Completed, Failed, Interrupted};
    let ended = |lifecycle: crate::state::SimulationRunLifecycle| {
        let mut run = SimulationRun::new(3);
        run.restore_lifecycle(lifecycle, 1.0)
            .expect("a finite elapsed time");
        run
    };
    let completed = ended(Completed);
    let time = run_time(&completed).expect("the clock places a run started now");
    let flow = run_flow(&completed, false, None, None);
    assert_eq!(flow.label, "Run 3");
    assert_eq!(flow.result, time);
    assert_eq!(flow.mark, FlowMark::Passed);
    assert_eq!(
        flow.sentence,
        format!("{} \u{b7} completed", completed.label)
    );
    let reference = run_flow(&completed, true, None, None);
    assert_eq!(reference.result, format!("Reference \u{b7} {time}"));
    assert_eq!(
        reference.sentence,
        format!("{} \u{b7} completed \u{b7} reference", completed.label)
    );

    // A run something has changed since passes nothing of the design as it is.
    let changed = run_flow(
        &completed,
        false,
        None,
        Some("The circuit has changed since Run 3."),
    );
    assert_eq!(changed.result, format!("Out of date \u{b7} {time}"));
    let changed_reference = run_flow(
        &completed,
        true,
        None,
        Some("The circuit has changed since Run 3."),
    );
    assert_eq!(changed_reference.result, "Reference \u{b7} Out of date");
    assert_eq!(changed.mark, FlowMark::Nothing);
    assert_eq!(
        changed.sentence,
        format!(
            "{} \u{b7} completed \u{b7} The circuit has changed since Run 3",
            completed.label
        )
    );

    let failed = run_flow(&ended(Failed), false, None, None);
    assert_eq!(failed.result, format!("Failed \u{b7} {time}"));
    assert_eq!(failed.mark, FlowMark::Problem(Problem::Failure));
    for stopped in [Aborted, Interrupted] {
        let flow = run_flow(&ended(stopped), false, None, None);
        assert_eq!(flow.result, format!("Stopped \u{b7} {time}"));
        assert_eq!(flow.mark, FlowMark::Nothing);
    }
    let running = SimulationRun::new(4);
    assert_eq!(run_flow(&running, false, None, None).mark, FlowMark::Busy);
}

/// The longest Monte Carlo sample trail the active dataset's yield evidence
/// holds, or none when the evidence is another dataset's.
fn active_mc_sample_trail(simulation: &SimulationState) -> usize {
    simulation
        .yield_results_for_active_dataset()
        .unwrap_or(&[])
        .iter()
        .map(|result| result.trail.len())
        .max()
        .unwrap_or(0)
}

#[test]
fn mc_sample_trail_is_visible_only_for_its_active_provenance_dataset() {
    let source = SimulationRun::new(1);
    let source_run_id = source.run_id;
    let source_dataset_id = source.dataset_id;
    let other = SimulationRun::new(2);
    let mut simulation = SimulationState {
        retained: crate::state::RetainedSimulationState {
            runs: vec![source, other].into(),
            ..Default::default()
        },
        ..SimulationState::default()
    };
    simulation.place_shown_run(Some(0));
    simulation.replace_yield_evidence(
        vec![result(vec![true, false, true])],
        Some(YieldAnalysisProvenance {
            source_run_id,
            source_dataset_id,
            seed: 7,
            runs_requested: 3,
            runs_completed: 3,
            sampling_mode: MonteCarloSamplingMode::PseudoRandom,
        }),
    );

    assert_eq!(active_mc_sample_trail(&simulation), 3);
    simulation.place_shown_run(Some(1));
    assert_eq!(active_mc_sample_trail(&simulation), 0);
    simulation.place_shown_run(None);
    assert_eq!(active_mc_sample_trail(&simulation), 0);
}

/// One pass of the Verify navigator over `harness`, with `events` arriving,
/// and what the reader asked of it.
fn navigator_pass(
    ctx: &egui::Context,
    harness: &mut FeatureHarness<SimulateFeature>,
    events: Vec<egui::Event>,
) -> (egui::FullOutput, super::super::verify::VerifyNavigatorAsk) {
    let model = &mut harness.model;
    model
        .simulation
        .refresh_verification(&model.sim_setup, &model.workspace.content);
    let mut ask = None;
    let output = ctx.run_headless(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(320.0, 900.0),
            )),
            events,
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ask = Some(verify(
                    ui,
                    &VerifyNavigator {
                        model: &harness.model,
                        simulate: &harness.state,
                    },
                ));
            });
        },
    );
    (output, ask.expect("the navigator drew"))
}

/// The run rows the navigator announced, top to bottom, as (what it says,
/// where it is).
fn run_rows(output: egui::FullOutput) -> Vec<(String, egui::Rect)> {
    let mut rows = output
        .platform_output
        .accesskit_update
        .expect("AccessKit tree update")
        .nodes
        .into_iter()
        .filter_map(|(_, node)| {
            let label = node.label()?.to_string();
            let bounds = node.bounds()?;
            // A run's row, behind its problem's announcement when it has one;
            // not the Reference view's row, which names a run after its own.
            let named = ["Error: ", "Warning: "]
                .iter()
                .find_map(|said| label.strip_prefix(said))
                .unwrap_or(&label);
            named.starts_with("Run ").then(|| {
                (
                    label,
                    egui::Rect::from_min_max(
                        egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                        egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                    ),
                )
            })
        })
        .collect::<Vec<_>>();
    rows.sort_by(|left, right| left.1.top().total_cmp(&right.1.top()));
    rows
}

/// Of many runs only the rows in view are drawn, and the list keeps the
/// height of them all, so it scrolls down to the oldest.
#[test]
fn only_the_runs_in_view_are_drawn_and_the_list_keeps_its_height() {
    const KEPT: u64 = 200;
    const HEIGHT: f32 = 400.0;
    let mut harness = SimulateTestHost::harness();
    let plan_id = harness
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("default plan")
        .id();
    let source = AnalysisInstanceId::new();
    harness.model.simulation.retained.runs = (1..=KEPT)
        .map(|id| {
            let result = AnalysisResult::new(1, AnalysisType::Ac, "AC");
            sealed_run(id, plan_id, source, 2, result)
        })
        .collect::<Vec<_>>()
        .into();
    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let pass = |offset: f32| {
        let mut tall = 0.0;
        let output = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(320.0, HEIGHT),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let shown = egui::ScrollArea::vertical()
                        .vertical_scroll_offset(offset)
                        .show(ui, |ui| {
                            verify(
                                ui,
                                &VerifyNavigator {
                                    model: &harness.model,
                                    simulate: &harness.state,
                                },
                            );
                        });
                    tall = shown.content_size.y;
                });
            },
        );
        let said = run_rows(output)
            .into_iter()
            .map(|(said, _)| said)
            .collect::<Vec<_>>();
        (said, tall)
    };
    let run = |said: &str, id: u64| said.contains(&format!("Run {id}."));
    let most = (HEIGHT / FLOW_ROW_HEIGHT).ceil() as usize + 1;

    let (newest, tall) = pass(0.0);
    assert!(tall >= KEPT as f32 * FLOW_ROW_HEIGHT, "{tall}");
    assert!((1..=most).contains(&newest.len()), "{newest:?}");
    assert!(run(&newest[0], KEPT), "{newest:?}");

    let _ = pass(tall);
    let (oldest, _) = pass(tall - HEIGHT);
    assert!((1..=most).contains(&oldest.len()), "{oldest:?}");
    assert!(oldest.last().is_some_and(|said| run(said, 1)), "{oldest:?}");
}

/// The runs list holds the plan's runs newest first, each row one line that
/// states when its run started whether or not Verify judges it, the
/// reference marked on that line, and picking one asks for it to be the run
/// Verify judges.
#[test]
fn the_runs_list_is_newest_first_marks_the_reference_and_picks_a_run() {
    let mut harness = SimulateTestHost::harness();
    let plan_id = harness
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("default plan")
        .id();
    let source = AnalysisInstanceId::new();
    let measured = |label: &str| {
        AnalysisResult::new(1, AnalysisType::Ac, label)
            .with_measurements(vec![rspice_core::MeasureResult::success("gain", 1.0)])
    };
    let completed = |mut run: SimulationRun| {
        run.restore_lifecycle(crate::state::SimulationRunLifecycle::Completed, 1.0)
            .expect("a finite elapsed time");
        run
    };
    let older = completed(sealed_run(1, plan_id, source, 2, measured("older")));
    let newer = completed(sealed_run(2, plan_id, source, 2, measured("newer")));
    let older_id = older.run_id;
    harness.model.simulation.retained.runs = vec![older, newer].into();
    assert!(harness.model.simulation.select_run(1));
    set_reference_run(&mut harness.cx(), older_id).expect("the older run can be the reference");

    let ctx = egui::Context::default();
    crate::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let (output, ask) = navigator_pass(&ctx, &mut harness, Vec::new());
    assert_eq!(ask, Default::default());
    let rows = run_rows(output);
    assert_eq!(rows.len(), 2, "{rows:?}");
    let said = |index: usize, reference: bool| {
        let simulation = &harness.model.simulation;
        let judged = (simulation.active_run_index() == Some(index))
            .then(|| simulation.verification_sheet())
            .flatten();
        let flow = run_flow(&simulation.retained.runs[index], reference, judged, None);
        let words = format!("{}. {}", flow.label, flow.result);
        match flow.mark {
            FlowMark::Problem(problem) => problem.announce(&words),
            _ => words,
        }
    };
    // Both runs ended alike, so the selected one reads as the other does,
    // and the reference mark joins the same line.
    assert_eq!(rows[0].0, said(1, false), "{rows:?}");
    assert_eq!(rows[1].0, said(0, true), "{rows:?}");
    assert!(rows[1].0.contains("Run 1. Reference \u{b7} "), "{rows:?}");
    assert_eq!(rows[0].1.height(), FLOW_ROW_HEIGHT, "a run row is one line");
    assert_eq!(rows[1].1.height(), rows[0].1.height(), "{rows:?}");

    // Selecting the other run changes neither row's words.
    assert!(harness.model.simulation.select_run(0));
    let (output, _) = navigator_pass(&ctx, &mut harness, Vec::new());
    assert_eq!(
        run_rows(output)
            .into_iter()
            .map(|(said, _)| said)
            .collect::<Vec<_>>(),
        rows.iter()
            .map(|(said, _)| said.clone())
            .collect::<Vec<_>>()
    );
    assert!(harness.model.simulation.select_run(1));

    let at = rows[1].1.center();
    let (_, ask) = navigator_pass(
        &ctx,
        &mut harness,
        vec![
            egui::Event::PointerMoved(at),
            egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::default(),
            },
            egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::default(),
            },
        ],
    );
    assert_eq!(ask.run, Some(0), "the older run is the first retained");
}
