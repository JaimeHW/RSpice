//! What a run's Monte Carlo trials drew, through the project results
//! format, result schema v58.
#![cfg(feature = "project-results")]

use rspice_formats::project_results::{
    ProjectSimulationResults, ProjectSimulationResultsData, ProjectSimulationRun,
};
use rspice_results::analysis_result::AnalysisResult;
use rspice_results::analysis_type::AnalysisType;
use rspice_results::monte_carlo_draws::{
    DrawDistribution, DrawnQuantity, MonteCarloDraws, QuantityOwner, SpreadKind, VariationKind,
};
use rspice_results::run::{ExecutionTarget, SimulationRun, SimulationRunLifecycle};
use rspice_results::run_receipt::SimulationRunProvenance;

fn quantity(owner: &str) -> DrawnQuantity {
    DrawnQuantity {
        parameter: "dvth".into(),
        owner: QuantityOwner::Instance(owner.into()),
        kind: VariationKind::Mismatch,
        distribution: DrawDistribution::Gaussian,
        spread_kind: SpreadKind::StandardDeviation,
        spread: 2.5e-3,
        percent: None,
        relative: false,
        nominal: 0.0,
    }
}

/// A trial's analysis holding what trial `trial` drew.
fn trial(trial: usize, label: &str, drawn: [f32; 2]) -> AnalysisResult {
    let mut analysis = AnalysisResult::new(0, AnalysisType::Transient, label, 0.0);
    analysis.monte_carlo_draws = Some(
        MonteCarloDraws::new(
            vec![quantity("X1.M1"), quantity("X1.M2")],
            vec![trial],
            drawn.map(|value| vec![value]),
            0,
        )
        .unwrap(),
    );
    analysis
}

#[test]
fn a_run_keeps_each_trials_draws_and_writes_each_table_and_row_once() {
    let mut run = SimulationRun::new(1, 0.0, ExecutionTarget::LocalDesktop);
    run.add_analysis(AnalysisResult::new(
        0,
        AnalysisType::Transient,
        "Nominal",
        0.0,
    ));
    for (index, drawn) in [[1.0e-3, -2.0e-3], [3.0e-3, 0.5e-3]]
        .into_iter()
        .enumerate()
    {
        // Two analyses of one trial drew one circuit.
        run.add_analysis(trial(index, "Transient", drawn));
        run.add_analysis(trial(index, "AC", drawn));
    }
    let shared = |left: usize, right: usize| {
        let draws = |index: usize| run.analyses[index].monte_carlo_draws.as_ref().unwrap();
        (
            draws(left).shares_quantities(draws(right)),
            draws(left).shares_values(draws(right)),
        )
    };
    assert_eq!(
        shared(1, 2),
        (true, true),
        "a trial's analyses share its row"
    );
    assert_eq!(
        shared(1, 3),
        (true, false),
        "the run's trials share its table"
    );
    run.restore_provenance(SimulationRunProvenance::LegacyUnattributed)
        .unwrap();
    run.lifecycle = SimulationRunLifecycle::Completed;

    let persisted = ProjectSimulationRun::from_run(&run, |_| unreachable!("no waveforms"));
    let file = ProjectSimulationResults::from(ProjectSimulationResultsData {
        runs: vec![persisted].into(),
        next_run_id: 2,
        ..Default::default()
    });
    file.validate().unwrap();
    let json = serde_json::to_string(&file).unwrap();
    assert_eq!(json.matches("X1.M2").count(), 1, "{json}");
    let read: ProjectSimulationResults = serde_json::from_str(&json).unwrap();
    read.validate().unwrap();
    let reopened = read.runs[0].clone().into_run().unwrap();
    assert!(reopened.analyses[0].monte_carlo_draws.is_none());
    for (kept, written) in reopened.analyses.iter().zip(&run.analyses).skip(1) {
        assert_eq!(kept.monte_carlo_draws, written.monte_carlo_draws);
    }
    let draws = |index: usize| reopened.analyses[index].monte_carlo_draws.as_ref().unwrap();
    assert!(draws(1).shares_values(draws(2)));
    assert!(draws(1).shares_quantities(draws(4)) && !draws(1).shares_values(draws(4)));
    assert_eq!(draws(4).value(0, 1), Some(f64::from(0.5e-3_f32)));
}
