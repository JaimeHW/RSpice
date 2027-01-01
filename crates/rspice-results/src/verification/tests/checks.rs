//! The checks table, held to the grade the run's own checks give it.

use rspice_core::analysis::{AssertViolation, AssertionReport};
use rspice_core::config::{HdlOrigin, HdlPoint, HdlSeverity};
use rspice_core::netlist::{AssertAnalysis, AssertLevel, NetlistSourceLocation};
use rspice_core::{ModelFinish, ModelFinishPoint, ModelFinishTask};

use super::*;
use crate::analysis_result::{CheckVerdict, HdlDiagnostic, RunChecks};
use crate::safety::SoaThresholds;
use crate::soa_evidence::{
    SoaDeviceKind, SoaEvaluationEvidence, SoaParameterEvidence, SoaRuleVerdictEvidence,
    SoaUnchecked,
};
use crate::verification::{AssertionOutcome, Check, CheckCounts, CheckStatus, Checks};

/// The rows from each analysis's own checks grade it as
/// [`RunChecks::verdict`] does, so the table cannot call clean a run its
/// checks failed.
fn assert_checks_agree(checks: &Checks, run: &SimulationRun) {
    for (position, analysis) in run.analyses.iter().enumerate() {
        let worst = checks
            .rows
            .iter()
            .filter(|row| row.analysis == position)
            .map(|row| row.status)
            .max()
            .unwrap_or(CheckStatus::Pass);
        let graded = match worst {
            CheckStatus::Pass | CheckStatus::Info => CheckVerdict::Passed,
            CheckStatus::Undecided | CheckStatus::Warning => CheckVerdict::Warned,
            CheckStatus::Error | CheckStatus::Fail => CheckVerdict::Failed,
        };
        assert_eq!(graded, analysis.checks.verdict(), "analysis {position}");
    }
}

fn checked(point: Option<AnalysisResultPvtPoint>, checks: RunChecks) -> AnalysisResult {
    let mut analysis = measured(AnalysisType::Transient, point, &[]);
    analysis.checks = checks;
    analysis
}

fn report(level: AssertLevel, violations: Vec<AssertViolation>) -> AssertionReport {
    AssertionReport {
        name: "out_band".into(),
        analysis: AssertAnalysis::Tran,
        target: "V(out)".into(),
        instance: None,
        level,
        message: Some("out left its band".into()),
        origin: NetlistSourceLocation::in_memory(4),
        violations,
        unknown_stretches: 0,
        error: None,
        after_stop: None,
    }
}

fn violation(start: f64, end: Option<f64>) -> AssertViolation {
    AssertViolation {
        start: Some(start),
        end,
        extreme: Some(1.9),
        at: Some(start),
    }
}

fn record(severity: HdlSeverity, text: &str) -> HdlDiagnostic {
    HdlDiagnostic {
        severity,
        text: text.into(),
        point: HdlPoint::Transient { time: 2e-9 },
        origin: HdlOrigin {
            scope: "xtb".into(),
            file: "tb.v".into(),
            line: 12,
            card: None,
        },
    }
}

fn finish(task: ModelFinishTask) -> ModelFinish {
    ModelFinish {
        instance: "xtb".into(),
        model: "tb".into(),
        site: 1,
        point: ModelFinishPoint::Transient { time: 5e-9 },
        diagnostic_level: 1,
        task,
        source: None,
        message: (task == ModelFinishTask::Fatal).then(|| "supply collapsed".into()),
    }
}

fn soa_rule(
    device: &str,
    parameter: SoaParameterEvidence,
    worst: f64,
    limit: f64,
    verdict: SoaRuleVerdictEvidence,
) -> SoaEvaluationEvidence {
    SoaEvaluationEvidence {
        envelope: None,
        duration: None,
        thresholds: SoaThresholds::default(),
        derating: None,
        device_id: device.into(),
        parameter,
        limit_value: limit,
        worst_actual_value: worst,
        worst_time_s: 1e-6,
        sample_count: 100,
        unit: "V".into(),
        description: format!("{device} rule"),
        verdict,
    }
}

#[test]
fn an_soa_rule_is_a_check_at_its_point() {
    let soa = checked(
        Some(at("SS", 1.62, 125.0, false)),
        RunChecks {
            soa: vec![
                soa_rule(
                    "M1",
                    SoaParameterEvidence::GateSourceVoltage,
                    3.0,
                    5.0,
                    SoaRuleVerdictEvidence::Pass,
                ),
                soa_rule(
                    "M2",
                    SoaParameterEvidence::DrainSourceVoltage,
                    11.0,
                    10.0,
                    SoaRuleVerdictEvidence::Violation,
                ),
            ],
            ..RunChecks::default()
        },
    );
    let run = history(vec![soa]);
    let checks = Checks::of(&run);
    assert_checks_agree(&checks, &run);

    let statuses = checks.rows.iter().map(|row| row.status).collect::<Vec<_>>();
    assert_eq!(statuses, [CheckStatus::Pass, CheckStatus::Fail]);
    let Check::Soa(broken) = &checks.rows[1].check else {
        panic!("an SOA row");
    };
    assert_eq!(broken.device, "M2");
    assert!((broken.margin.expect("a nonzero limit") + 0.1).abs() < 1e-12);
    assert_eq!(checks.rows[1].point, Some(0));
    assert_eq!(checks.points[0].sections.as_deref(), Some("SS"));
}

/// The devices the limits leave out are named once however many analyses ran
/// the circuit, and a run whose limits applied to none of its devices has
/// not passed.
#[test]
fn the_devices_no_soa_limit_applies_to_are_gathered_over_the_run() {
    let group = |kind, devices: &[&str]| SoaUnchecked {
        kind,
        devices: devices.iter().map(|name| (*name).to_owned()).collect(),
    };
    let left_out = |unchecked| {
        checked(
            None,
            RunChecks {
                soa_unchecked: Some(unchecked),
                ..RunChecks::default()
            },
        )
    };
    let run = history(vec![
        left_out(vec![group(SoaDeviceKind::Diode, &["D1", "D2"])]),
        left_out(vec![group(SoaDeviceKind::Diode, &["D1", "D2"])]),
        left_out(vec![
            group(SoaDeviceKind::Diode, &["D0", "D2"]),
            group(SoaDeviceKind::Jfet, &["J1"]),
        ]),
    ]);
    assert_eq!(
        Checks::of(&run).soa_unchecked,
        Some(vec![
            group(SoaDeviceKind::Diode, &["D0", "D1", "D2"]),
            group(SoaDeviceKind::Jfet, &["J1"]),
        ])
    );
    assert_eq!(run.analyses[0].checks.verdict(), CheckVerdict::Warned);
    let without = history(vec![checked(None, RunChecks::default())]);
    assert_eq!(Checks::of(&without).soa_unchecked, None);
    assert_eq!(without.analyses[0].checks.verdict(), CheckVerdict::Passed);
}

#[test]
fn two_assert_violations_give_two_rows() {
    let run = history(vec![checked(
        None,
        RunChecks {
            assertions: vec![report(
                AssertLevel::Error,
                vec![violation(1e-9, Some(3e-9)), violation(5e-9, None)],
            )],
            ..RunChecks::default()
        },
    )]);
    let checks = Checks::of(&run);
    assert_checks_agree(&checks, &run);

    assert_eq!(checks.rows.len(), 2);
    let outcomes = checks
        .rows
        .iter()
        .map(|row| match &row.check {
            Check::Assertion(check) => (row.status, check.outcome.clone()),
            other => panic!("an assertion row, not {other:?}"),
        })
        .collect::<Vec<_>>();
    let AssertionOutcome::Violated { duration, .. } = &outcomes[0].1 else {
        panic!("a violation");
    };
    assert!((duration.expect("a closed stretch") - 2e-9).abs() < 1e-21);
    assert_eq!(outcomes[0].0, CheckStatus::Fail);
    assert_eq!(
        outcomes[1],
        (
            CheckStatus::Fail,
            AssertionOutcome::Violated {
                start: Some(5e-9),
                end: None,
                duration: None,
                extreme: Some(1.9),
                at: Some(5e-9),
            }
        )
    );
    assert_eq!(checks.points[0].label, "Deck");
}

#[test]
fn a_passing_assert_is_one_passing_row() {
    let run = history(vec![checked(
        Some(at("TT", 1.8, 27.0, true)),
        RunChecks {
            assertions: vec![report(AssertLevel::Error, Vec::new())],
            ..RunChecks::default()
        },
    )]);
    let checks = Checks::of(&run);
    assert_checks_agree(&checks, &run);

    assert_eq!(checks.rows.len(), 1);
    assert_eq!(checks.rows[0].status, CheckStatus::Pass);
    assert!(matches!(
        &checks.rows[0].check,
        Check::Assertion(check) if check.outcome == AssertionOutcome::Held
    ));
}

/// A `$warning` is a warning; an `$info` is the run's log, not a check.
#[test]
fn an_hdl_warning_is_a_warning_row() {
    let run = history(vec![checked(
        None,
        RunChecks {
            hdl: vec![
                record(HdlSeverity::Info, "calibrating"),
                record(HdlSeverity::Warning, "trim code saturated"),
            ],
            ..RunChecks::default()
        },
    )]);
    let checks = Checks::of(&run);
    assert_checks_agree(&checks, &run);

    assert_eq!(checks.rows.len(), 1);
    assert_eq!(checks.rows[0].status, CheckStatus::Warning);
    assert!(matches!(
        &checks.rows[0].check,
        Check::Hdl { text, severity: HdlSeverity::Warning, .. } if text == "trim code saturated"
    ));
}

/// A `$fatal` that ended the run fails it; a `$finish` ends a run cleanly.
#[test]
fn a_fatal_finish_fails_the_run() {
    let run = history(vec![
        checked(
            None,
            RunChecks {
                hdl: vec![record(HdlSeverity::Fatal, "supply collapsed")],
                finish: Some(finish(ModelFinishTask::Fatal)),
                ..RunChecks::default()
            },
        ),
        checked(
            Some(at("TT", 1.8, 27.0, true)),
            RunChecks {
                finish: Some(finish(ModelFinishTask::Finish)),
                ..RunChecks::default()
            },
        ),
    ]);
    let checks = Checks::of(&run);
    assert_checks_agree(&checks, &run);

    let rows = checks
        .rows
        .iter()
        .map(|row| {
            (
                row.analysis,
                row.status,
                matches!(row.check, Check::Finish(_)),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [(0, CheckStatus::Fail, false), (0, CheckStatus::Fail, true)]
    );
    assert_eq!(checks.worst(), CheckStatus::Fail);
}

/// Worst first, and rows of one status keep their run order.
#[test]
fn checks_sort_worst_first() {
    let mut unevaluated = report(AssertLevel::Error, Vec::new());
    unevaluated.error = Some("V(nope) names no node".into());
    let run = history(vec![
        checked(
            None,
            RunChecks {
                hdl: vec![record(HdlSeverity::Warning, "first")],
                assertions: vec![
                    report(AssertLevel::Notice, vec![violation(1e-9, None)]),
                    report(AssertLevel::Error, Vec::new()),
                ],
                ..RunChecks::default()
            },
        ),
        checked(
            Some(at("TT", 1.8, 27.0, true)),
            RunChecks {
                hdl: vec![
                    record(HdlSeverity::Warning, "second"),
                    record(HdlSeverity::Error, "out of range"),
                ],
                assertions: vec![unevaluated],
                ..RunChecks::default()
            },
        ),
    ]);
    let mut checks = Checks::of(&run);
    assert_checks_agree(&checks, &run);
    checks.sort_worst_first();

    let order = checks
        .rows
        .iter()
        .map(|row| (row.status, row.analysis))
        .collect::<Vec<_>>();
    assert_eq!(
        order,
        [
            (CheckStatus::Fail, 1),
            (CheckStatus::Error, 1),
            (CheckStatus::Warning, 0),
            (CheckStatus::Warning, 1),
            (CheckStatus::Info, 0),
            (CheckStatus::Pass, 0),
        ]
    );
    let warnings = checks
        .rows
        .iter()
        .filter_map(|row| match &row.check {
            Check::Hdl { text, .. } if row.status == CheckStatus::Warning => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(warnings, ["first", "second"]);
    assert_eq!(checks.worst(), CheckStatus::Fail);
}

/// A failure and a check that could not be evaluated are violations; a
/// warning is counted apart from them, and a notice and a pass only in the
/// total.
#[test]
fn counts_hold_the_warnings_apart_from_the_violations() {
    let mut unevaluated = report(AssertLevel::Error, Vec::new());
    unevaluated.error = Some("V(nope) names no node".into());
    let run = history(vec![checked(
        None,
        RunChecks {
            hdl: vec![
                record(HdlSeverity::Warning, "late"),
                record(HdlSeverity::Warning, "later"),
                record(HdlSeverity::Error, "out of range"),
            ],
            assertions: vec![
                report(AssertLevel::Notice, vec![violation(1e-9, None)]),
                report(AssertLevel::Error, Vec::new()),
                unevaluated,
            ],
            ..RunChecks::default()
        },
    )]);
    let checks = Checks::of(&run);
    assert_eq!(
        checks.counts(),
        CheckCounts {
            violations: 2,
            warnings: 2,
            undecided: 0,
            total: 6,
        }
    );
    assert!(!CheckStatus::Warning.is_violation());
    assert_eq!(Checks::default().counts(), CheckCounts::default());
}

/// A card that held as far as a cut-short run went is not decided; one that
/// was broken there stays broken.
#[test]
fn a_card_that_reads_past_a_cut_short_run_is_undecided() {
    let run = history(vec![checked(
        None,
        RunChecks {
            assertions: vec![
                report(AssertLevel::Error, Vec::new()),
                report(AssertLevel::Error, vec![violation(1.0e-9, None)]),
                report(AssertLevel::Error, Vec::new()),
            ],
            cut_short: Some(crate::cut_short::CutShort {
                last_time: 3.0e-3,
                stop_time: 10.0e-3,
                measurements: Vec::new(),
                assertions: vec![0, 1],
            }),
            ..RunChecks::default()
        },
    )]);

    let checks = Checks::of(&run);
    assert_eq!(
        checks.rows.iter().map(|row| row.status).collect::<Vec<_>>(),
        [CheckStatus::Undecided, CheckStatus::Fail, CheckStatus::Pass]
    );
    let Check::Assertion(card) = &checks.rows[0].check else {
        panic!("an assertion");
    };
    assert_eq!(
        card.outcome,
        AssertionOutcome::Undecided(
            "The transient stopped at 3 ms of 10 ms, because its results had no more room."
                .to_owned()
        )
    );
    let counts = checks.counts();
    assert_eq!((counts.violations, counts.undecided), (1, 1));
}
