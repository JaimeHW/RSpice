//! A run's checks (HDL severity-task records and `.ASSERT` reports) through
//! the project results format, result schema v45.
#![cfg(feature = "project-results")]

use rspice_core::analysis::{AssertViolation, AssertionReport, SamplesAfterStop};
use rspice_core::config::{HdlOrigin, HdlPoint, HdlSeverity};
use rspice_core::netlist::{AssertAnalysis, AssertLevel, NetlistSourceLocation};
use rspice_formats::project_results::{
    ProjectSimulationResults, ProjectSimulationResultsData, ProjectSimulationRun,
};
use rspice_results::analysis_result::{AnalysisResult, HdlDiagnostic, RunChecks};
use rspice_results::analysis_type::AnalysisType;
use rspice_results::run::{ExecutionTarget, SimulationRun, SimulationRunLifecycle};
use rspice_results::run_receipt::SimulationRunProvenance;

fn checks() -> RunChecks {
    RunChecks {
        hdl: vec![HdlDiagnostic {
            severity: HdlSeverity::Error,
            text: "code 3: step 0.0091 V is outside [5 mV, 7 mV]".into(),
            point: HdlPoint::Transient { time: 3.99e-4 },
            origin: HdlOrigin {
                scope: "xtb".into(),
                file: "tb_ldo_fail.vams".into(),
                line: 40,
                card: None,
            },
        }],
        assertions: vec![
            AssertionReport {
                name: "a".into(),
                analysis: AssertAnalysis::Tran,
                target: "V(out)".into(),
                instance: None,
                level: AssertLevel::Error,
                message: Some("over half".into()),
                origin: NetlistSourceLocation::in_file("rc.cir", 5),
                violations: vec![AssertViolation {
                    start: Some(6.931_477_04e-7),
                    end: None,
                    extreme: Some(0.993),
                    at: Some(5e-6),
                }],
                unknown_stretches: 2,
                error: None,
                after_stop: None,
            },
            AssertionReport {
                name: "mpsat".into(),
                analysis: AssertAnalysis::Op,
                target: "@mp[vds]".into(),
                instance: Some("mp".into()),
                level: AssertLevel::Notice,
                message: None,
                origin: NetlistSourceLocation::in_memory(9),
                violations: Vec::new(),
                unknown_stretches: 0,
                error: Some("@mp[vds] is not in the result".into()),
                after_stop: None,
            },
            AssertionReport {
                name: "late.vec".into(),
                analysis: AssertAnalysis::Tran,
                target: "late.vec".into(),
                instance: None,
                level: AssertLevel::Warning,
                message: Some(
                    "2 expected-output samples after the transient's stop time 2e-8 s are not \
                     checked; the first is on the row at late.vec:11"
                        .into(),
                ),
                origin: NetlistSourceLocation::in_file("late.vec", 11),
                violations: Vec::new(),
                unknown_stretches: 0,
                error: None,
                after_stop: Some(SamplesAfterStop {
                    count: 2,
                    first_time: 2.5e-8,
                }),
            },
        ],
        finish: None,
        soa: vec![rspice_results::soa_evidence::SoaEvaluationEvidence {
            envelope: None,
            duration: None,
            thresholds: Default::default(),
            derating: None,
            device_id: "M1".into(),
            parameter: rspice_results::soa_evidence::SoaParameterEvidence::GateSourceVoltage,
            limit_value: 1.0,
            worst_actual_value: 1.1,
            worst_time_s: 2e-9,
            sample_count: 101,
            unit: "V".into(),
            description: "Vgs".into(),
            verdict: rspice_results::soa_evidence::SoaRuleVerdictEvidence::Violation,
        }],
        soa_unchecked: Some(vec![rspice_results::soa_evidence::SoaUnchecked {
            kind: rspice_results::soa_evidence::SoaDeviceKind::VerilogModule("ganfet".into()),
            devices: vec!["XQ1".into()],
        }]),
        cut_short: Some(rspice_results::cut_short::CutShort {
            last_time: 1.0e-6,
            stop_time: 2.0e-6,
            measurements: vec!["peak".into()],
            assertions: vec![0],
        }),
    }
}

fn persisted(checks: RunChecks) -> ProjectSimulationRun {
    let mut analysis: AnalysisResult =
        AnalysisResult::new(1, AnalysisType::Transient, "Transient", 0.0);
    analysis.checks = checks;
    let mut run = SimulationRun::new(1, 0.0, ExecutionTarget::LocalDesktop);
    run.add_analysis(analysis);
    run.restore_provenance(SimulationRunProvenance::LegacyUnattributed)
        .unwrap();
    run.lifecycle = SimulationRunLifecycle::Completed;
    ProjectSimulationRun::from_run(&run, |_| unreachable!("no waveforms"))
}

#[test]
fn run_checks_survive_the_project_file_and_are_sealed_into_the_result_digest() {
    let with = persisted(checks());
    let without = persisted(RunChecks::default());
    assert!(without.analyses[0].checks.is_missing());
    assert_ne!(
        with.analyses[0].result_data_digest, without.analyses[0].result_data_digest,
        "the checks are part of the result's identity"
    );
    let judged = persisted(RunChecks {
        soa: checks().soa,
        ..RunChecks::default()
    });
    assert_ne!(
        judged.analyses[0].result_data_digest, without.analyses[0].result_data_digest,
        "a transient's SOA verdicts are part of its identity"
    );
    let left_out = persisted(RunChecks {
        soa_unchecked: checks().soa_unchecked,
        ..RunChecks::default()
    });
    let cut_short = persisted(RunChecks {
        cut_short: checks().cut_short,
        ..RunChecks::default()
    });
    assert_ne!(
        cut_short.analyses[0].result_data_digest, without.analyses[0].result_data_digest,
        "so is what a transient cut short left undecided"
    );
    assert_ne!(
        left_out.analyses[0].result_data_digest, without.analyses[0].result_data_digest,
        "so are the devices its limits leave out"
    );
    let current = ProjectSimulationResults::from(ProjectSimulationResultsData {
        runs: vec![with].into(),
        next_run_id: 1,
        ..Default::default()
    });
    current.validate().unwrap();
    assert_eq!(current.schema_version, 65);
    let json = serde_json::to_string(&current).unwrap();
    assert!(json.contains("\"checks\":"), "{json}");
    let restored: ProjectSimulationResults = serde_json::from_str(&json).unwrap();
    restored.validate().unwrap();
    assert_eq!(restored.runs, current.runs);
    let analysis = restored.runs[0].analyses[0]
        .clone()
        .into_analysis()
        .unwrap();
    assert_eq!(analysis.checks, checks());

    // A result without checks writes no field.
    let json = serde_json::to_string(&without).unwrap();
    assert!(!json.contains("\"checks\":"), "{json}");
}

#[test]
fn an_unknown_assertion_level_or_a_non_finite_violation_is_refused() {
    let mut run = persisted(checks());
    let mut bad_level = run.clone();
    if let Some(checks) = bad_level.analyses[0].checks.as_mut() {
        checks.assertions[0].level = "fatal".into();
    }
    let project = ProjectSimulationResults::from(ProjectSimulationResultsData {
        runs: vec![bad_level].into(),
        next_run_id: 1,
        ..Default::default()
    });
    let error = project.validate().unwrap_err();
    assert!(error.contains("unknown assertion level"), "{error}");

    if let Some(checks) = run.analyses[0].checks.as_mut() {
        checks.assertions[0].violations[0].extreme = Some(f64::NAN);
    }
    let project = ProjectSimulationResults::from(ProjectSimulationResultsData {
        runs: vec![run].into(),
        next_run_id: 1,
        ..Default::default()
    });
    assert!(project.validate().is_err());
}

fn fatal() -> rspice_core::ModelFinish {
    rspice_core::ModelFinish {
        instance: "xtb".into(),
        model: "tb_ldo_fail".into(),
        site: 6,
        point: rspice_core::ModelFinishPoint::Transient { time: 4e-4 },
        diagnostic_level: 1,
        task: rspice_core::ModelFinishTask::Fatal,
        source: Some(rspice_core::ModelFinishSource {
            file: "tb_ldo_fail.vams".into(),
            line: 41,
        }),
        message: Some("regulator never settled".into()),
    }
}

/// The task that ended a run is saved with its checks: which task, where,
/// when, and a `$fatal`'s message, and it is part of the result's identity.
#[test]
fn the_task_that_ended_the_run_survives_the_project_file() {
    let finished = persisted(RunChecks {
        finish: Some(fatal()),
        ..RunChecks::default()
    });
    let without = persisted(RunChecks::default());
    assert_ne!(
        finished.analyses[0].result_data_digest, without.analyses[0].result_data_digest,
        "the finish is part of the result's identity"
    );
    let stopped = persisted(RunChecks {
        finish: Some(rspice_core::ModelFinish {
            task: rspice_core::ModelFinishTask::Stop,
            message: None,
            ..fatal()
        }),
        ..RunChecks::default()
    });
    assert_ne!(
        finished.analyses[0].result_data_digest, stopped.analyses[0].result_data_digest,
        "the task is part of the result's identity"
    );
    let current = ProjectSimulationResults::from(ProjectSimulationResultsData {
        runs: vec![finished].into(),
        next_run_id: 1,
        ..Default::default()
    });
    current.validate().unwrap();
    let json = serde_json::to_string(&current).unwrap();
    assert!(json.contains("\"finish\":"), "{json}");
    let restored: ProjectSimulationResults = serde_json::from_str(&json).unwrap();
    restored.validate().unwrap();
    let analysis = restored.runs[0].analyses[0]
        .clone()
        .into_analysis()
        .unwrap();
    assert_eq!(analysis.checks.finish, Some(fatal()));
    assert_eq!(
        analysis.checks.verdict(),
        rspice_results::analysis_result::CheckVerdict::Failed,
        "a run a $fatal ended is never a clean pass"
    );

    // A `$stop` carries no message.
    let mut run = persisted(RunChecks {
        finish: Some(fatal()),
        ..RunChecks::default()
    });
    if let Some(checks) = run.analyses[0].checks.as_mut()
        && let Some(finish) = checks.finish.as_mut()
    {
        finish.task = rspice_core::ModelFinishTask::Stop;
    }
    let project = ProjectSimulationResults::from(ProjectSimulationResultsData {
        runs: vec![run].into(),
        next_run_id: 1,
        ..Default::default()
    });
    let error = project.validate().unwrap_err();
    assert!(
        error.contains("only a $fatal finish carries a message"),
        "{error}"
    );
}
