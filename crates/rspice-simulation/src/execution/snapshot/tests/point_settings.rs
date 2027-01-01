//! The tasks a run set's points run where a row moves a field of their
//! analyses.

use super::super::point_settings::{CardLines, PointSettings};
use super::*;
use crate::point_values::PointValues;
use rspice_simulation_contract::analysis_draft::AnalysisDraft;
use rspice_simulation_contract::analysis_kind::AnalysisKind;
use rspice_simulation_contract::design_variable::DesignVariable;
use rspice_simulation_contract::design_variable_quantity::DesignVariableQuantity;
use rspice_simulation_contract::effective_variables::EffectiveDesignVariables;
use rspice_simulation_contract::plan_model::SimulationPlan;
use rspice_simulation_contract::run_set::{
    AxisTarget, NominalPoint, RunSetDimension, RunSetDimensionKind, RunSetState, resolve,
};

fn with_card(mut task: QueuedAnalysis, card: &str) -> QueuedAnalysis {
    card.clone_into(&mut task.analysis_line);
    task
}

/// A frequency sweep of `points` samples.
fn sweep_of(points: usize) -> QueuedAnalysis {
    QueuedAnalysis {
        numeric_override: None,
        spec: AnalysisSpec::Ac {
            start_freq: 1.0,
            stop_freq: 1e3,
            points_per_unit: points,
            sweep: rspice_simulation_contract::config::FrequencySweep::Linear,
        },
        config: None,
        spec_options: SpecExecutionOptions::default(),
        analysis_line: format!(".ac lin {points} 1 1k"),
    }
}

/// A test of one frequency sweep of `{n}` points.
struct Sweep {
    plan: SimulationPlan,
    ac: AnalysisInstanceId,
    variables: EffectiveDesignVariables,
    run_set: RunSetState,
}

/// A row that sets `name` to each of `values`.
fn row(name: &str, values: &[&str]) -> RunSetDimension {
    let mut row = RunSetDimension::new(
        format!("row-{name}"),
        RunSetDimensionKind::Parameter,
        values,
    );
    name.clone_into(&mut row.name);
    row.target = AxisTarget::Variable {
        name: Some(name.to_owned()),
    };
    row
}

fn sweep_under(rows: Vec<RunSetDimension>) -> Sweep {
    let mut plan = SimulationPlan::new();
    let fresh = plan.instances()[0].id();
    let (ac, _) = plan.insert(AnalysisKind::Ac).expect("an AC inserts");
    plan.set_enabled(fresh, false)
        .expect("the transient is off");
    plan.edit(ac, |draft| {
        let AnalysisDraft::Ac(draft) = draft else {
            unreachable!("an AC's draft is an AC's")
        };
        draft.points = "{n}".to_owned();
    })
    .expect("its settings");
    let own = [("n", "10"), ("w", "1u")].map(|(name, expression)| {
        DesignVariable::new(
            name,
            expression,
            DesignVariableQuantity::Dimensionless,
            "",
            None,
            false,
        )
        .expect("a well-formed variable")
    });
    Sweep {
        plan,
        ac,
        variables: EffectiveDesignVariables::of(&[], &own),
        run_set: RunSetState {
            dimensions: rows,
            ..RunSetState::default()
        },
    }
}

impl Sweep {
    fn task(&self, points: usize) -> PreparedTask {
        PreparedTask::new(
            self.ac,
            ObjectRevision::INITIAL,
            Vec::new(),
            "AC",
            sweep_of(points),
        )
    }

    /// The settings of its points, and how many plans were prepared for them.
    fn settings(&self) -> (Result<PointSettings, PreparationError>, usize) {
        let values = PointValues::of(&self.plan, &self.run_set, &self.variables, &[], 27.0)
            .expect("a row moves the points");
        let mut prepared = 0;
        let settings = PointSettings::of(
            &values,
            &self.run_set,
            &[self.task(10)],
            &mut |plan, analyses| {
                prepared += 1;
                assert!(analyses.contains(&self.ac));
                let held = plan.instance(self.ac).expect("the sweep");
                let AnalysisDraft::Ac(draft) = held.draft() else {
                    unreachable!("an AC's draft is an AC's")
                };
                match draft.points.parse() {
                    Ok(points) if points > 1 => Ok(vec![self.task(points)]),
                    _ => Err(vec![format!(
                        "AC: {} is not a number of points",
                        draft.points
                    )]),
                }
            },
            &rspice_core::NoAbort,
        );
        (settings, prepared)
    }
}

/// Each point runs the task its value makes, worked out once for every point
/// of that value, and its size is its own.
#[test]
fn a_points_tasks_are_worked_out_once_for_each_value_and_priced_by_it() {
    let sweep = sweep_under(vec![row("n", &["10", "50"]), row("w", &["1u", "2u", "3u"])]);
    let (settings, prepared) = sweep.settings();
    let settings = settings.expect("every point runs");
    assert_eq!(prepared, 2, "six points, two values of n");

    let points = resolve(&sweep.run_set).expect("six points");
    for point in &points {
        let samples = point.coordinates[0].1.canonical.expect("a number") as usize;
        let own = settings
            .at(Some(&point.point_key()))
            .expect("the row moves every point");
        let [Some(own)] = own else {
            panic!("the run has one task: {own:?}");
        };
        assert_eq!(own.task.analysis_line, format!(".ac lin {samples} 1 1k"));
    }
    assert!(settings.at(None).is_none());

    let tasks = [sweep.task(10)];
    let sizes = settings
        .by_size(
            &tasks,
            &sweep.run_set,
            &NominalPoint::default(),
            Default::default(),
        )
        .into_iter()
        .map(|points| {
            let AnalysisSpec::Ac {
                points_per_unit, ..
            } = points.specs[0]
            else {
                unreachable!("the task is a frequency sweep")
            };
            (*points_per_unit, points.workload.points_for(sweep.ac))
        })
        .collect::<Vec<_>>();
    assert_eq!(sizes, [(10, 3), (50, 3)]);
}

/// A value that leaves an analysis nothing to run refuses the run before it
/// starts, by the row that gives it and the point it is.
#[test]
fn a_value_that_stops_a_point_is_refused_by_its_row() {
    let sweep = sweep_under(vec![row("n", &["10", "0"])]);
    let (settings, _) = sweep.settings();
    let refused = settings.expect_err("no points to sweep");
    assert_eq!(
        refused.message(),
        "The row n cannot run 0: AC: 0 is not a number of points"
    );
    assert_eq!(
        refused.subject(),
        Some(&crate::preparation::PreparationSubject::RunSet {
            dimension_id: Some("row-n".to_owned())
        })
    );
}

/// A point's card stands where the run's own stands, behind a note of the
/// drawing's that reads the same, and the other cards stay.
#[test]
fn a_points_card_is_written_in_place_of_the_runs_own() {
    let run = "kit
R1 out 0 1k
.tran 1n 1u
* Analysis commands
.op
.tran 1n 1u
.end
";
    let tasks = [
        prepared("op", "Operating point", task()),
        prepared("tran", "Transient", transient_task()),
    ];
    let own = [
        None,
        Some(prepared(
            "tran",
            "Transient",
            with_card(transient_task(), ".tran 1n 2u"),
        )),
    ];
    let mut deck = TaskDeck::whole(run);
    CardLines::of(&deck, &tasks)
        .write(&mut deck, &tasks, &own)
        .expect("both cards are in the deck");
    assert_eq!(
        deck.text(),
        "kit
R1 out 0 1k
.tran 1n 1u
* Analysis commands
.op
.tran 1n 2u
.end
"
    );
}
