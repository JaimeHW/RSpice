//! A Monte Carlo run at the run set's corners, through the real controller,
//! store and engine: every trial at every corner, each trial drawing alike
//! at each.

use super::*;
use rspice_simulation_contract::run_set::{
    AxisTarget, RunSetAction, RunSetDimension, RunSetDimensionKind, dispatch,
};

/// The divider's campaign of `trials` trials, every trial passing, at the
/// corners `low` (VDD at 0.9 V) and `high` (1.1 V) and the swept 1 V point.
fn divider_at_corners(trials: u32) -> RunTestHost {
    let mut state = divider_trials();
    let run_set = &mut state.model.sim_setup.run_set;
    run_set.monte_carlo.trials = trials;
    let mut supply = RunSetDimension::new("fixture-supply", RunSetDimensionKind::Supply, &["1"]);
    supply.target = AxisTarget::Supply {
        sources: vec!["VDD".to_owned()],
    };
    run_set.dimensions = vec![supply];
    for (name, volts) in [("low", "0.9"), ("high", "1.1")] {
        let added = dispatch(
            run_set,
            RunSetAction::AddCorner {
                name: name.to_owned(),
            },
        );
        assert!(added.was_adopted(), "{:?}", added.refusal);
        let id = run_set.corners.last().expect("the corner").id.clone();
        let set = dispatch(
            run_set,
            RunSetAction::SetCornerValue {
                id,
                dimension_id: "fixture-supply".to_owned(),
                text: volts.to_owned(),
            },
        );
        assert!(set.was_adopted(), "{:?}", set.refusal);
    }
    state
}

/// Each member of `run` in order: the point its trial was drawn at, its
/// trial, its supply, and V(out) there.
fn at_corners(run: &SimulationRun) -> Vec<(Option<String>, Option<u64>, f64, f64)> {
    let values = members(run);
    run.analyses
        .iter()
        .zip(values)
        .map(|(analysis, (trial, _, value))| {
            let point = analysis
                .provenance()
                .and_then(|provenance| provenance.pvt_point())
                .expect("every member is attributed");
            let supply = point.supply_voltage().expect("the run sets the supply");
            (point.drawn_at().map(str::to_owned), trial, supply, value)
        })
        .collect()
}

/// Two corners and the swept point, five trials: each point at its own
/// conditions first, then trial 1 at every point, trial 2 at every point,
/// and so on. Trial k draws the same RB at each point, so V(out) moves from
/// the point's own nominal by the same ratio there; the trials differ from
/// one another.
#[test]
fn monte_carlo_runs_every_trial_at_every_corner_drawing_it_alike() {
    let mut state = divider_at_corners(5);
    state.model.sim_setup.run_set.monte_carlo.stop_when_known = false;
    run(&mut state);
    let runs = &state.model.simulation.retained.runs;
    assert_eq!(runs.len(), 1, "{}", state.model.simulation.execution.status);
    let kept = at_corners(&runs[0]);
    assert_eq!(kept.len(), 18, "three points, each nominal and five trials");

    let order: Vec<(Option<&str>, Option<u64>, f64)> = kept
        .iter()
        .map(|(at, trial, supply, _)| (at.as_deref(), *trial, *supply))
        .collect();
    let mut expected = vec![
        (Some("low"), None, 0.9),
        (Some("high"), None, 1.1),
        (None, None, 1.0),
    ];
    for trial in 1..=5 {
        expected.extend([
            (Some("low"), Some(trial), 0.9),
            (Some("high"), Some(trial), 1.1),
            (Some("1 V"), Some(trial), 1.0),
        ]);
    }
    assert_eq!(order, expected);

    let nominal: Vec<f64> = kept[..3].iter().map(|member| member.3).collect();
    assert!(
        nominal[0] < nominal[2] && nominal[2] < nominal[1],
        "each point solves at its own supply: {nominal:?}"
    );
    let shares: Vec<f64> = kept[3..]
        .chunks(3)
        .map(|trial| {
            let ratios: Vec<f64> = trial
                .iter()
                .zip(&nominal)
                .map(|(member, nominal)| member.3 / nominal)
                .collect();
            for ratio in &ratios[1..] {
                assert!(
                    (ratio - ratios[0]).abs() < 1e-12,
                    "trial {:?} draws alike at every corner: {ratios:?}",
                    trial[0].1
                );
            }
            ratios[0]
        })
        .collect();
    assert!(
        shares.windows(2).all(|pair| pair[0] != pair[1]),
        "{shares:?}"
    );
}

/// A run that stops once its yield is known stops between trials, with
/// every corner holding the same trials: every trial passes at every point,
/// so a 90 % yield is known after 36 trials, as at one point.
#[test]
fn monte_carlo_at_corners_stops_between_trials_with_every_corner_alike() {
    let mut state = divider_at_corners(100);
    run(&mut state);
    let run = &state.model.simulation.retained.runs[0];
    let kept = at_corners(run);
    assert_eq!(kept.len(), 3 + 36 * 3);
    for at in ["low", "high", "1 V"] {
        let trials: Vec<u64> = kept
            .iter()
            .filter(|(point, trial, _, _)| point.as_deref() == Some(at) && trial.is_some())
            .filter_map(|(_, trial, _, _)| *trial)
            .collect();
        assert_eq!(trials, (1..=36).collect::<Vec<_>>(), "{at}");
    }
    let lines = log_of(run);
    assert!(
        lines.iter().any(|line| line
            == "Monte Carlo stopped after 36 of 100 trials: at 95 % confidence, every \
                specification's yield is known to lie above or below 90 %."),
        "{lines:#?}"
    );
}
