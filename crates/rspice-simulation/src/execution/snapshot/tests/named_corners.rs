//! A named corner's point carries the corner's name into its task and the
//! result attributed to it.

use super::*;
use rspice_simulation_contract::run_set::{RunSetAction, dispatch};

/// The CLOAD axis over 2p and 20p, with the corner `big_load` setting it to
/// 200p.
fn big_load_corner() -> PreparedRunSet {
    let mut run_set = global_parameter_run_set("CLOAD", &["2p", "20p"]);
    let axis = run_set
        .state
        .enabled_dimensions()
        .next()
        .expect("the CLOAD axis is on")
        .id
        .clone();
    let added = dispatch(
        &mut run_set.state,
        RunSetAction::AddCorner {
            name: "big_load".to_owned(),
        },
    );
    assert!(added.was_adopted(), "{:?}", added.refusal);
    let corner = run_set.state.corners[0].id.clone();
    let set = dispatch(
        &mut run_set.state,
        RunSetAction::SetCornerValue {
            id: corner,
            dimension_id: axis,
            text: "200p".to_owned(),
        },
    );
    assert!(set.was_adopted(), "{:?}", set.refusal);
    run_set
}

#[test]
fn a_named_corner_names_its_task_and_its_result() {
    let mut run = parts();
    run.executable_netlist = "parameter axis\n\
.param CLOAD=1p\n\
V1 in 0 1\n\
R1 in out 1k\n\
C1 out 0 {CLOAD}\n\
.op\n\
.end\n"
        .to_owned();
    run.run_set = Some(big_load_corner());

    let snapshot = PreparedRunSnapshot::new(run).expect("the run set prepares");
    let labels = snapshot
        .tasks
        .iter()
        .map(|task| task.label.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        labels,
        [
            "DC Operating Point \u{b7} point 1/3 \u{b7} big_load",
            "DC Operating Point \u{b7} point 2/3 \u{b7} TT \u{b7} 27 \u{b0}C \u{b7} param CLOAD=2p",
            "DC Operating Point \u{b7} point 3/3 \u{b7} TT \u{b7} 27 \u{b0}C \u{b7} param CLOAD=20p",
        ]
    );

    let corner = snapshot.tasks[0]
        .pvt_point()
        .expect("the corner's task is attributed");
    assert_eq!(corner.corner(), Some("big_load"));
    assert_eq!(corner.label(), "big_load");
    assert!(
        !corner.is_nominal(),
        "a corner on the reference process and temperature is still a corner"
    );
    assert_eq!(corner.swept_values()[0].value, "200p");
    assert!(
        snapshot.tasks[0]
            .executable_netlist_override
            .as_deref()
            .is_some_and(|deck| deck.contains(".param CLOAD=200p")),
        "the corner's value reaches its deck"
    );
    for task in &snapshot.tasks[1..] {
        assert_eq!(
            task.pvt_point()
                .expect("each point's task is attributed")
                .corner(),
            None
        );
    }
}

/// A corner whose value does not read stops the run before it is prepared,
/// and the refusal names the corner.
#[test]
fn a_corner_whose_value_does_not_read_is_named_when_the_run_is_checked() {
    let mut run = parts();
    run.executable_netlist = "parameter axis\n\
.param CLOAD=1p\n\
V1 in 0 1\n\
R1 in out 1k\n\
C1 out 0 {CLOAD}\n\
.op\n\
.end\n"
        .to_owned();
    let mut run_set = big_load_corner();
    let mut stored = serde_json::to_value(&run_set.state).expect("serializes");
    stored["corners"][0]["values"][0]["value"] = "lots".into();
    run_set.state = serde_json::from_value(stored).expect("reads back");
    run.run_set = Some(run_set);

    let error = PreparedRunSnapshot::new(run).expect_err("the run set does not run");
    let message = error.to_string();
    assert!(
        message.contains("Corners and sweeps will not run: big_load: "),
        "{message}"
    );
}

/// The lines a Monte Carlo trial's deck carries before its `.end`: from its
/// statistics option to the end card.
fn trial_block(deck: &str) -> &str {
    let start = deck
        .find(".options rspice_statistics")
        .expect("the deck names its trial or its nominal");
    let end = deck.rfind(".end").expect("the deck ends");
    &deck[start..end]
}

/// A Monte Carlo run at the corner `big_load` and the two swept CLOAD
/// points: each point once at its own conditions, then trial 1 at every
/// point, then trial 2, and trial k's deck draws the same lines at each.
#[test]
fn monte_carlo_draws_each_trial_alike_at_every_corner() {
    let mut run = parts();
    run.executable_netlist = "parameter axis\n\
.param CLOAD=1p\n\
.param RT={agauss(1k, 100, 1)}\n\
V1 in 0 1\n\
R1 in out {RT}\n\
C1 out 0 {CLOAD}\n\
.op\n\
.end\n"
        .to_owned();
    let mut run_set = big_load_corner();
    run_set.state.mode = rspice_simulation_contract::run_set::RunMode::MonteCarlo;
    run_set.state.monte_carlo.trials = 2;
    run.run_set = Some(run_set);

    let snapshot = PreparedRunSnapshot::new(run).expect("the run set prepares");
    let points = snapshot
        .tasks
        .iter()
        .map(|task| {
            let point = task.pvt_point().expect("each task is attributed");
            (point.corner(), point.trial().map(|trial| trial.number))
        })
        .collect::<Vec<_>>();
    assert_eq!(
        points,
        [
            (Some("big_load"), None),
            (None, None),
            (None, None),
            (Some("big_load \u{b7} Trial 1"), Some(1)),
            (Some("2p \u{b7} Trial 1"), Some(1)),
            (Some("20p \u{b7} Trial 1"), Some(1)),
            (Some("big_load \u{b7} Trial 2"), Some(2)),
            (Some("2p \u{b7} Trial 2"), Some(2)),
            (Some("20p \u{b7} Trial 2"), Some(2)),
        ]
    );

    let decks = snapshot
        .tasks
        .iter()
        .map(|task| {
            task.executable_netlist_override
                .as_deref()
                .expect("every point's deck is its own")
        })
        .collect::<Vec<_>>();
    assert!(decks[3].contains(".param CLOAD=200p"), "{}", decks[3]);
    assert!(decks[4].contains(".param CLOAD=2p"), "{}", decks[4]);
    for trial in [&decks[3..6], &decks[6..9]] {
        for deck in &trial[1..] {
            assert_eq!(trial_block(deck), trial_block(trial[0]));
        }
    }
    assert_ne!(trial_block(decks[3]), trial_block(decks[6]));
    // The points at their own conditions read the deck's draws at nominal.
    for deck in &decks[..3] {
        assert_eq!(
            trial_block(deck).trim(),
            crate::monte_carlo::NOMINAL_LINES,
            "{deck}"
        );
    }
}
