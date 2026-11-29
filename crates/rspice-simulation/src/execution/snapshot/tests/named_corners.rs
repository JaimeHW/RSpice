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
