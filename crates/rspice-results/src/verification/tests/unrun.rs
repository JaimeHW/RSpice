//! A run that failed at some of its points, or was stopped before them, is
//! judged over every point it was to solve.

use super::*;
use crate::analysis_result::STOPPED_BY_USER_MESSAGE;
use crate::provenance::AnalysisResultTrial;
use crate::run::PointsRan;
use crate::run_facts::RunFacts;
use crate::verification::CellStatus;

/// What became of one solve.
#[derive(Debug, Clone, Copy)]
enum Solve {
    Gain(f64),
    Failed,
    /// Stopped by the reader with this much of a gain.
    Stopped(f64),
    NotRun,
}

const REFUSAL: &str = "The operating point did not converge";

/// A run of one operating point analysis over `solves`, each at its point.
fn over(
    specifications: &[PreparedSpecification],
    solves: &[(AnalysisResultPvtPoint, Solve)],
) -> SimulationRun {
    let authored = AnalysisInstanceId::new();
    let digest = ContentDigest::from_bytes([0x5a; 32]);
    let mut analyses = Vec::new();
    let mut tasks = Vec::new();
    for (index, (point, solve)) in solves.iter().enumerate() {
        let identity = DerivedAnalysisIdentity::new(authored, format!("point/{index}"))
            .expect("a point's identity");
        let mut analysis = AnalysisResult::new(1, AnalysisType::DcOp, "OP", 0.0).with_provenance(
            AnalysisResultProvenance::new_with_authored_source_domain(
                AnalysisResultSourceDomain::SimulationPlan,
                identity.instance_id(),
                authored,
                ObjectRevision::INITIAL,
                digest,
                Vec::new(),
            )
            .expect("a point's provenance")
            .with_pvt_point(Some(point.clone())),
        );
        tasks.push(
            PreparedRunTaskReceipt::new_derived(
                identity,
                ObjectRevision::INITIAL,
                Vec::new(),
                tag_of(AnalysisType::DcOp),
                digest,
            )
            .expect("a task receipt")
            .at_pvt_point(Some(point.clone())),
        );
        match solve {
            Solve::Gain(gain) => {
                analysis = analysis
                    .with_measurements(vec![rspice_core::MeasureResult::success("gain", *gain)]);
            }
            Solve::Failed => {
                analysis.success = false;
                analysis.error_message = Some(REFUSAL.to_owned());
            }
            Solve::Stopped(gain) => {
                analysis = analysis
                    .with_measurements(vec![rspice_core::MeasureResult::success("gain", *gain)]);
                analysis.success = false;
                analysis.error_message = Some(STOPPED_BY_USER_MESSAGE.to_owned());
            }
            Solve::NotRun => continue,
        }
        analyses.push(analysis);
    }
    sealed_tasks(
        SimulationPlanId::new(),
        specifications,
        &SpecificationPolicy::default(),
        tasks,
        analyses,
    )
}

fn sheet_of(specifications: &[PreparedSpecification], run: &SimulationRun) -> Sheet {
    let plan = run
        .prepared_receipt()
        .and_then(PreparedRunReceipt::simulation_plan_id);
    build(specifications, &SpecificationPolicy::default(), run, plan)
}

fn temperature(celsius: f64) -> AnalysisResultPvtPoint {
    at("", 1.8, celsius, celsius == 27.0)
}

fn trial(number: u64) -> AnalysisResultPvtPoint {
    at("", 1.8, 27.0, false).with_trial(Some(AnalysisResultTrial { number, seed: 1 }))
}

fn gain_floor() -> Vec<PreparedSpecification> {
    vec![limit("gain", Some(40.0), None, "dB")]
}

/// A corner that did not converge is an error at that corner and in the
/// row, with what the solver said, however the others passed.
#[test]
fn a_point_that_failed_makes_the_specification_an_error() {
    let specifications = gain_floor();
    let run = over(
        &specifications,
        &[
            (temperature(27.0), Solve::Gain(45.0)),
            (temperature(-40.0), Solve::Failed),
            (temperature(125.0), Solve::Gain(50.0)),
        ],
    );
    let sheet = sheet_of(&specifications, &run);
    let row = &sheet.rows[0];
    assert_eq!(row.status, Some(RowStatus::Error));
    assert_eq!(row.failure.as_deref(), Some(REFUSAL));
    assert_eq!(row.points_ran, None, "every point ran");
    assert_eq!(
        row.cells.iter().map(|cell| cell.status).collect::<Vec<_>>(),
        [CellStatus::Pass, CellStatus::Error, CellStatus::Pass]
    );
    assert!(sheet.summary.acceptance.expect("judged").blocked);
}

/// A run stopped after two of its four points has not met the limit, and
/// says how far it got. A failure it had already found is still one.
#[test]
fn a_run_that_was_stopped_is_not_a_pass() {
    let specifications = gain_floor();
    let stopped = |second: f64| {
        over(
            &specifications,
            &[
                (temperature(27.0), Solve::Gain(45.0)),
                (temperature(-40.0), Solve::Gain(second)),
                (temperature(85.0), Solve::NotRun),
                (temperature(125.0), Solve::NotRun),
            ],
        )
    };
    let two_of_four = Some(PointsRan {
        ran: 2,
        planned: 4,
        ended: false,
    });
    let sheet = sheet_of(&specifications, &stopped(50.0));
    let row = &sheet.rows[0];
    assert_eq!(row.status, Some(RowStatus::NotMeasured));
    assert_eq!(row.points_ran, two_of_four);
    assert_eq!(sheet.summary.points_ran, two_of_four);
    assert_eq!(
        row.worst.as_ref().and_then(|worst| worst.value),
        Some(45.0),
        "the worst so far"
    );
    assert_eq!(
        row.cells.iter().map(|cell| cell.status).collect::<Vec<_>>(),
        [
            CellStatus::Pass,
            CellStatus::Pass,
            CellStatus::NotRun,
            CellStatus::NotRun
        ]
    );
    let verdict = row.verdict.as_ref().expect("judged");
    assert_eq!((verdict.evidence_count(), verdict.missing_count()), (2, 2));
    assert!(sheet.summary.acceptance.expect("judged").blocked);

    let sheet = sheet_of(&specifications, &stopped(39.0));
    assert_eq!(sheet.rows[0].status, Some(RowStatus::Fail));
    assert_eq!(sheet.rows[0].points_ran, two_of_four);
}

/// The solves a run was in the middle of when it was stopped are as if they
/// had never started: neither failed nor judged by the part they had solved.
/// What had finished counts.
#[test]
fn a_solve_that_was_stopped_is_not_measured() {
    use crate::point_readings::{PointValue, measured_by_point};

    let specifications = gain_floor();
    let stopped = |second: Solve| {
        over(
            &specifications,
            &[
                (temperature(27.0), Solve::Gain(45.0)),
                (temperature(-40.0), second),
                (temperature(85.0), Solve::Stopped(12.0)),
                (temperature(125.0), Solve::NotRun),
            ],
        )
    };
    let run = stopped(Solve::Stopped(50.0));
    let sheet = sheet_of(&specifications, &run);
    let row = &sheet.rows[0];
    assert_eq!(row.status, Some(RowStatus::NotMeasured));
    assert_eq!(row.failure, None);
    assert_eq!(
        row.cells.iter().map(|cell| cell.status).collect::<Vec<_>>(),
        [
            CellStatus::Pass,
            CellStatus::NotRun,
            CellStatus::NotRun,
            CellStatus::NotRun
        ]
    );
    let count = row.points_ran.expect("three points are left");
    assert_eq!((count.ran, count.planned), (1, 4));
    let verdict = row.verdict.as_ref().expect("judged");
    assert_eq!((verdict.evidence_count(), verdict.missing_count()), (1, 3));
    let readings = measured_by_point(&run, "gain");
    assert_eq!(readings.len(), 4);
    assert_eq!(readings[0].number(), Some(45.0));
    assert!(
        readings[1..]
            .iter()
            .all(|reading| reading.value == PointValue::NotRun)
    );

    let sheet = sheet_of(&specifications, &stopped(Solve::Gain(39.0)));
    assert_eq!(sheet.rows[0].status, Some(RowStatus::Fail));
    assert_eq!(
        sheet.rows[0].worst.as_ref().and_then(|worst| worst.value),
        Some(39.0)
    );

    // A trial it stopped is no failed trial.
    let trials = over(
        &specifications,
        &[
            (trial(1), Solve::Gain(45.0)),
            (trial(2), Solve::Gain(44.0)),
            (trial(3), Solve::Stopped(12.0)),
        ],
    );
    let sheet = sheet_of(&specifications, &trials);
    let statistics = sheet.rows[0].statistics.as_ref().expect("trials");
    let count = statistics.yield_count.expect("a yield");
    assert_eq!((count.passing, count.total), (2, 2));
    assert_eq!((statistics.draws, statistics.planned), (2, 3));
}

/// A trial that did not converge is one that did not hold: 8 good trials of
/// 10 are 80 %.
#[test]
fn a_trial_that_failed_counts_against_the_yield() {
    let specifications = gain_floor();
    let solves = (1..=10)
        .map(|number| {
            let solve = match number {
                3 | 7 => Solve::Failed,
                number => Solve::Gain(40.0 + number as f64),
            };
            (trial(number), solve)
        })
        .collect::<Vec<_>>();
    let sheet = sheet_of(&specifications, &over(&specifications, &solves));
    let statistics = sheet.rows[0].statistics.as_ref().expect("trials");
    let count = statistics.yield_count.expect("a yield");
    assert_eq!((count.passing, count.total), (8, 10));
    assert_eq!(statistics.distribution.count, 8);
    assert_eq!(statistics.failing_trials().count(), 2);
}

/// A trial that never started is in no yield, and the row says how many
/// ran. A run that ended itself once its yield was known missed none.
#[test]
fn a_trial_that_never_started_is_in_no_yield() {
    let specifications = gain_floor();
    let solves = (1..=10)
        .map(|number| {
            let solve = if number <= 4 {
                Solve::Gain(45.0)
            } else {
                Solve::NotRun
            };
            (trial(number), solve)
        })
        .collect::<Vec<_>>();
    let mut run = over(&specifications, &solves);
    let sheet = sheet_of(&specifications, &run);
    let row = &sheet.rows[0];
    let statistics = row.statistics.as_ref().expect("trials");
    let count = statistics.yield_count.expect("a yield");
    assert_eq!((count.passing, count.total), (4, 4));
    assert_eq!((statistics.draws, statistics.planned), (4, 10));
    assert_eq!(row.status, Some(RowStatus::NotMeasured));

    run.facts = Some(RunFacts {
        enough_trials: Some(4),
        ..RunFacts::default()
    });
    let sheet = sheet_of(&specifications, &run);
    assert_eq!(sheet.rows[0].status, Some(RowStatus::Pass));
    assert_eq!(sheet.summary.points_ran, None);
}

/// A trial taken to several corners and stopped part way says nothing of
/// the yield, unless it had already failed at one of them.
#[test]
fn a_trial_stopped_part_way_counts_only_once_it_has_failed() {
    let specifications = gain_floor();
    let drawn = |number: u64, celsius: f64| {
        at("", 1.8, celsius, false).with_trial(Some(AnalysisResultTrial { number, seed: 1 }))
    };
    let run = over(
        &specifications,
        &[
            (drawn(1, -40.0), Solve::Gain(45.0)),
            (drawn(1, 125.0), Solve::Gain(45.0)),
            (drawn(2, -40.0), Solve::Gain(39.0)),
            (drawn(2, 125.0), Solve::NotRun),
            (drawn(3, -40.0), Solve::Gain(45.0)),
            (drawn(3, 125.0), Solve::NotRun),
        ],
    );
    let sheet = sheet_of(&specifications, &run);
    let statistics = sheet.rows[0].statistics.as_ref().expect("trials");
    let count = statistics.yield_count.expect("a yield");
    assert_eq!((count.passing, count.total), (1, 2));
    assert_eq!(statistics.planned, 3);
}

/// An analysis that failed takes nothing from a specification another
/// analysis is read from.
#[test]
fn another_analysis_that_failed_leaves_the_specification_alone() {
    let specifications = gain_floor();
    let mut run = history(vec![
        measured(
            AnalysisType::DcOp,
            Some(temperature(27.0)),
            &[("gain", 45.0)],
        ),
        measured(AnalysisType::Ac, Some(temperature(27.0)), &[]),
    ]);
    run.analyses[1].success = false;
    let sheet = build(&specifications, &SpecificationPolicy::default(), &run, None);
    assert_eq!(sheet.rows[0].status, Some(RowStatus::Pass));

    // Nothing gives the measurement, and what the failed analysis would have
    // given is not known.
    run.analyses.remove(0);
    let sheet = build(&specifications, &SpecificationPolicy::default(), &run, None);
    assert_eq!(sheet.rows[0].status, Some(RowStatus::Error));
}

/// A measurement's readings are of every point of the run: the least and the
/// greatest with their points, and how many points failed or never ran.
#[test]
fn a_measurement_is_read_at_every_point_the_run_was_to_solve() {
    use crate::point_readings::{PointValue, measured_by_point, spread};

    let run = over(
        &gain_floor(),
        &[
            (temperature(-40.0), Solve::Failed),
            (temperature(27.0), Solve::Gain(45.0)),
            (temperature(85.0), Solve::Gain(39.0)),
            (temperature(105.0), Solve::Gain(51.0)),
            (temperature(125.0), Solve::NotRun),
        ],
    );
    let readings = measured_by_point(&run, "gain");
    assert_eq!(
        readings
            .iter()
            .map(|reading| reading.number())
            .collect::<Vec<_>>(),
        [None, Some(45.0), Some(39.0), Some(51.0), None]
    );
    assert_eq!(readings[0].value, PointValue::Failed(REFUSAL.to_owned()));
    assert_eq!(readings[4].value, PointValue::NotRun);

    let spread = spread(&readings).expect("three points read a number");
    assert_eq!(spread.least.point, readings[2].point);
    assert_eq!(spread.greatest.point, readings[3].point);
    assert_eq!(spread.nominal, Some(&readings[1]));
    assert_eq!((spread.failed, spread.not_run), (1, 1));
    assert!(measured_by_point(&run, "bandwidth").is_empty());
}
