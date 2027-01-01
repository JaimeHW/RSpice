//! The refusals a prepared run states are the engine's own, read off the
//! decks it dispatches, and nothing the engine accepts.

use super::*;

fn refusals_of(deck: &str, tasks: Vec<PreparedTask>) -> Vec<EngineRefusal> {
    let mut run = parts();
    run.executable_netlist = deck.to_owned();
    run.tasks = tasks;
    PreparedRunSnapshot::new(run)
        .expect("the deck prepares")
        .engine_refusals(&rspice_core::NoAbort)
}

/// A value of a row that leaves a part without one is refused on the row, by
/// the value the row sets and the part: the design builds without it. What
/// the design itself cannot build is not.
#[test]
fn a_part_value_a_row_makes_impossible_is_refused_on_the_row() {
    let of = |part: &str, own: &str| {
        let mut run = parts();
        run.executable_netlist = format!(
            "a divider\n.param N={own}\nV1 in 0 1\nR1 in out 1k\n\
             {part} out 0 {{1m/(N-1)}}\n.op\n.end\n"
        );
        run.tasks = vec![prepared("op", "DC Operating Point", task())];
        let run_set = global_parameter_run_set("N", &["1", "2", "3"]);
        let row = run_set
            .state
            .enabled_dimensions()
            .next()
            .expect("the run set has its row")
            .clone();
        run.run_set = Some(run_set);
        let refusals = PreparedRunSnapshot::new(run)
            .expect("the decks read")
            .engine_refusals(&rspice_core::NoAbort);
        (refusals, row)
    };

    for part in ["R2", "C2", "L2"] {
        let (refusals, row) = of(part, "2");
        assert_eq!(refusals.len(), 1, "{refusals:?}");
        let EngineRefusalKind::PointValues {
            message,
            dimension_id,
        } = &refusals[0].kind
        else {
            panic!("{refusals:?}");
        };
        assert_eq!(dimension_id.as_deref(), Some(row.id.as_str()));
        assert_eq!(
            *message,
            format!("N = 1 cannot run: the value of {part} divides by zero.")
        );

        let (refusals, _) = of(part, "1");
        assert!(
            matches!(refusals[0].kind, EngineRefusalKind::Build { .. }),
            "the design's own value is at fault: {refusals:?}"
        );
    }
}

const FORCED_ISLAND: &str = "forced island\n\
V1 in 0 1\n\
R1 in 0 1k\n\
I1 0 out dc 1m\n\
C1 out 0 1u\n\
.op\n\
.end\n";

/// Current forced into a capacitor island is refused by the operating point,
/// before it solves. A transient is not claimed: its refusal is decided from
/// the `t = 0` waveform after startup recovery, which a build does not see.
#[test]
fn a_forced_capacitor_island_is_refused_by_the_operating_point_only() {
    let refusals = refusals_of(
        FORCED_ISLAND,
        vec![
            prepared("op", "DC Operating Point", task()),
            prepared("tran", "Transient", transient_task()),
        ],
    );

    assert_eq!(refusals.len(), 1, "{refusals:?}");
    let EngineRefusalKind::NoDcPath { nodes } = &refusals[0].kind else {
        panic!("{refusals:?}");
    };
    assert_eq!(nodes.len(), 1);
    assert!(nodes[0].eq_ignore_ascii_case("out"), "{nodes:?}");
    assert_eq!(
        refusals[0].tasks,
        [RefusedTask {
            analysis: instance_id("op"),
            label: "DC Operating Point".to_owned(),
        }]
    );
}

/// A coupling capacitor's island has no DC path either, but nothing forces a
/// current into it and the engine solves it. It is not refused.
#[test]
fn an_unforced_coupling_capacitor_island_is_not_refused() {
    let refusals = refusals_of(
        "coupling island\nV1 in 0 1\nR1 in 0 1k\nC1 in mid 1u\nC2 mid 0 1u\n.op\n.end\n",
        vec![prepared("op", "DC Operating Point", task())],
    );
    assert!(refusals.is_empty(), "{refusals:?}");
}

/// `.OPTIONS RSHUNT` is a real path from every node to ground, so the engine
/// solves the forced island and there is nothing to refuse.
#[test]
fn rshunt_in_the_deck_clears_the_forced_island() {
    let shunted = FORCED_ISLAND.replace(".op\n", ".options rshunt=1e9\n.op\n");
    let refusals = refusals_of(&shunted, vec![prepared("op", "DC Operating Point", task())]);
    assert!(refusals.is_empty(), "{refusals:?}");
}

/// The shunt stated for one analysis, as the solver catalogue authors it,
/// rides that analysis's own deck and clears the refusal for it alone.
#[test]
fn a_node_shunt_stated_for_one_analysis_clears_that_analysis_alone() {
    use rspice_simulation_contract::analysis_kind::AnalysisKind;
    use rspice_simulation_contract::numeric_override::{
        AnalysisNumericOverride, NumericOverrideOption, SolverOwnership,
    };

    let mut record = AnalysisNumericOverride::default();
    record
        .set_for_instance(
            AnalysisKind::OperatingPoint,
            SolverOwnership::NONE,
            NumericOverrideOption::Rshunt,
            "1e9",
        )
        .expect("an operating point carries a node shunt");
    let mut shunted = task();
    shunted.numeric_override = Some(record);

    let refusals = refusals_of(
        FORCED_ISLAND,
        vec![
            prepared("op", "DC Operating Point", task()),
            prepared("shunted", "Shunted Operating Point", shunted),
        ],
    );

    assert_eq!(refusals.len(), 1, "{refusals:?}");
    assert_eq!(
        refusals[0].tasks,
        [RefusedTask {
            analysis: instance_id("op"),
            label: "DC Operating Point".to_owned(),
        }]
    );
}

/// A source across a winding solves at DC, as it does in QSPICE, whose DC
/// solve gives every inductor 1 pOhm: the engine gives that resistance to a
/// winding that closes a loop of fixed branch voltages and warns naming it,
/// so preparation refuses neither analysis.
#[test]
fn a_source_across_a_winding_is_not_refused() {
    let refusals = refusals_of(
        "source across winding\nV1 a 0 1\nL1 a 0 1u\nR1 a 0 1k\n.op\n.end\n",
        vec![
            prepared("op", "DC Operating Point", task()),
            prepared("tran", "Transient", transient_task()),
        ],
    );

    assert!(refusals.is_empty(), "{refusals:?}");
}

/// Two sources across one node pair are the same singular DC solve, stated
/// with the same scope; the loop says it holds no winding.
#[test]
fn a_loop_of_voltage_sources_alone_is_refused_where_a_dc_point_is_solved() {
    let refusals = refusals_of(
        "source across source\nV1 a 0 1\nV2 a 0 2\nR1 a 0 1k\n.op\n.end\n",
        vec![
            prepared("op", "DC Operating Point", task()),
            prepared("tran", "Transient", transient_task()),
        ],
    );

    assert_eq!(refusals.len(), 1, "{refusals:?}");
    let EngineRefusalKind::BranchVoltageLoop(branch_loop) = &refusals[0].kind else {
        panic!("{refusals:?}");
    };
    assert!(!branch_loop.through_inductor);
    assert_eq!(
        refusals[0].tasks,
        [RefusedTask {
            analysis: instance_id("op"),
            label: "DC Operating Point".to_owned(),
        }]
    );
}

/// A run of many swept values is checked before it starts by the deck of its
/// nominal point alone, however many values it runs at: building each value's
/// deck first would hold the first result back for as long as they all take.
/// A value the engine refuses is refused as its own point is run, by the
/// instance it refuses, and the task's name gives the value.
///
/// The device sits in a cell, as a drawn transistor does below the root, and
/// its geometry is evaluated when the cell is placed, against the deck's
/// parameters as the point's override card leaves them.
#[test]
fn a_swept_value_outside_its_bins_is_refused_as_its_point_is_run() {
    let mut run = parts();
    run.executable_netlist = "binned at all but one point\n\
.param LVAL=0.5u\n\
.subckt cell d\n\
M1 d d 0 0 NCH W=1u L={LVAL}\n\
.ends cell\n\
V1 d 0 1\n\
X1 d cell\n\
.model NCH.0 NMOS LEVEL=1 LMIN=0.28u LMAX=0.5u WMIN=0.5u WMAX=2u VTO=0.4\n\
.model NCH.1 NMOS LEVEL=1 LMIN=0.5u LMAX=1.2u WMIN=0.5u WMAX=2u VTO=0.9\n\
.op\n\
.end\n"
        .to_owned();
    run.run_set = Some(global_parameter_run_set(
        "LVAL",
        &["0.5u", "0.45u", "0.4u", "0.35u", "0.3u", "0.1u"],
    ));
    let snapshot = PreparedRunSnapshot::new(run).expect("the reference deck is covered");

    let builds = std::cell::Cell::new(0);
    let check = snapshot.engine_check_reporting(&rspice_core::NoAbort, &|progress| {
        builds.set(progress.total);
    });

    assert_eq!(check.refusals, []);
    assert_eq!(builds.get(), 1);
    assert_eq!(snapshot.tasks.len(), 6);
    for task in &snapshot.tasks {
        let ran = crate::engine_bridge::EngineBridge::new()
            .run_with_abort_and_source_path_and_environment(
                task.task
                    .config
                    .as_ref()
                    .expect("an operating point runs through its configuration"),
                &task.deck(&snapshot.executable_netlist).text(),
                None,
                task.execution_environment.clone(),
                &rspice_core::NoAbort,
            );
        let outside = task.label.contains("param LVAL=0.1u");
        assert_eq!(ran.is_err(), outside, "{}: {:?}", task.label, ran.err());
        if let Err(refusal) = ran {
            let refusal = refusal.to_string().to_ascii_lowercase();
            assert!(refusal.contains("m1"), "{refusal}");
        }
    }
}

/// A Run Set point's deck is built at the temperature the runner writes into
/// it before parsing, so `.if (TEMP > 50)` selects as the run will. The deck
/// at its own temperature takes a length its bins cover; at 75 °C it takes
/// one below every bin. The pass refuses the hot point alone, and the runner,
/// given each point as it dispatches it, refuses exactly the points the pass
/// refused.
#[test]
fn a_run_set_point_is_built_at_the_temperature_the_runner_writes_into_its_deck() {
    let mut run = parts();
    run.executable_netlist = "temperature selects the length\n\
.if (TEMP > 50)\n\
.param lval=0.1u\n\
.else\n\
.param lval=0.5u\n\
.endif\n\
M1 d d 0 0 NCH W=1u L={lval}\n\
V1 d 0 1\n\
.model NCH.0 NMOS LEVEL=1 LMIN=0.28u LMAX=0.5u WMIN=0.5u WMAX=2u VTO=0.4\n\
.tran 1n 1u\n\
.end\n"
        .to_owned();
    run.tasks = vec![prepared("tran", "Transient", transient_task())];
    run.run_set = Some(global_temperature_run_set(&["27", "75"]));
    let snapshot = PreparedRunSnapshot::new(run).expect("the deck's own length is covered");

    let refusals = snapshot.engine_refusals(&rspice_core::NoAbort);

    assert_eq!(refusals.len(), 1, "{refusals:?}");
    let EngineRefusalKind::UncoveredModelBin(gap) = &refusals[0].kind else {
        panic!("{refusals:?}");
    };
    assert!(
        gap.length
            .is_some_and(|length| (length - 0.1e-6).abs() < 1e-15),
        "{gap:?}"
    );
    assert_eq!(refusals[0].tasks.len(), 1, "{refusals:?}");
    assert!(refusals[0].tasks[0].label.contains("75"), "{refusals:?}");
    for task in &snapshot.tasks {
        let ran = crate::engine_bridge::EngineBridge::new()
            .run_with_abort_and_source_path_and_environment(
                task.task
                    .config
                    .as_ref()
                    .expect("a transient runs through its configuration"),
                &task.deck(&snapshot.executable_netlist).text(),
                None,
                task.execution_environment.clone(),
                &rspice_core::NoAbort,
            );
        let refused = refusals[0]
            .tasks
            .iter()
            .any(|refused| refused.label == task.label);
        assert_eq!(ran.is_err(), refused, "{}: {:?}", task.label, ran.err());
    }
}

/// A Stop raised anywhere in the pass, the scan that names the instances no
/// bin covers included, leaves no refusal: the pass states what the engine
/// refuses of a run it finished checking, and a stopped pass finished none.
#[test]
fn a_pass_stopped_at_any_poll_states_no_refusal() {
    use rspice_core::abort_signal::CountingAbort;

    let mut run = parts();
    run.executable_netlist = "binned at one point\n\
.param LVAL=0.5u\n\
M1 d d 0 0 NCH W=1u L={LVAL}\n\
V1 d 0 1\n\
.model NCH.0 NMOS LEVEL=1 LMIN=0.28u LMAX=0.5u WMIN=0.5u WMAX=2u VTO=0.4\n\
.op\n\
.end\n"
        .to_owned();
    // Preparation checks the nominal parameter point. Put the uncovered length there.
    run.run_set = Some(global_parameter_run_set("LVAL", &["0.1u"]));
    let snapshot = PreparedRunSnapshot::new(run).expect("the reference deck is covered");
    let unstopped = CountingAbort::new(usize::MAX);
    assert_eq!(snapshot.engine_refusals(&unstopped).len(), 1);

    for threshold in 0..unstopped.count() {
        let refusals = snapshot.engine_refusals(&CountingAbort::new(threshold));
        assert!(
            refusals.is_empty(),
            "a Stop at poll {}: {refusals:?}",
            threshold + 1
        );
    }
}

/// A mixed-discipline connection is bridged by the connect module the builder
/// inserts, so drawing none is normal. Connect rules that cannot settle the
/// boundary are the builder's refusal, and that is what is stated.
#[test]
fn a_boundary_the_connect_rules_cannot_bridge_is_the_builders_refusal() {
    let (sources, deck) = crate::veriloga::tests::standalone_connection_fixture();
    let bridged = || {
        let mut input = parts();
        input.tasks = vec![prepared("tran", "Transient", transient_task())];
        input.executable_netlist = deck.replace(".tran 0.2n 2n", ".tran 1n 1u");
        input.project_veriloga_runtimes = sources.clone();
        input
    };
    let accepted = PreparedRunSnapshot::new(bridged())
        .expect("the fixture prepares")
        .engine_refusals(&rspice_core::NoAbort);
    assert!(accepted.is_empty(), "{accepted:?}");

    let mut unbridged = bridged();
    unbridged.executable_netlist = unbridged
        .executable_netlist
        .replace("connectrules=Low", "connectrules=NotThere");
    let refusals = PreparedRunSnapshot::new(unbridged)
        .expect("selection is the builder's, not preparation's")
        .engine_refusals(&rspice_core::NoAbort);

    assert_eq!(refusals.len(), 1, "{refusals:?}");
    let EngineRefusalKind::ConnectRules { message, instance } = &refusals[0].kind else {
        panic!("a connect-rule refusal is told apart from other builds: {refusals:?}");
    };
    assert!(message.contains("NotThere"), "{message}");
    assert_eq!(instance, &None, "an unknown block is no instance's");
}

/// Two tones 10 MHz apart are solved. Two ten hertz apart need more harmonics
/// than any run holds, which is said before the run with the tones and what
/// they share.
#[test]
fn close_tones_are_refused_only_where_their_harmonics_do_not_fit() {
    let refusals_at = |second: &str, others: &str| {
        let deck = format!(
            "close tones\nV1 a 0 SIN(0 1 1G)\nV2 b a SIN(0 1 {second})\nR1 b 0 50\n\
             .HB 1G {second} {others} HARMS=3\n.end\n"
        );
        let balance = crate::manual_deck::build_manual_deck_queue(&deck)
            .expect("the deck's card is queued")
            .into_iter()
            .find(|task| matches!(task.spec, AnalysisSpec::HarmonicBalance { .. }))
            .expect("a harmonic balance");
        refusals_of(&deck, vec![prepared("hb", "Harmonic Balance", balance)])
    };
    assert_eq!(refusals_at("1.01G", ""), []);

    let refusals = refusals_at("1.00000001G", "");
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    let EngineRefusalKind::HarmonicBalance { message, remedy } = &refusals[0].kind else {
        panic!("{refusals:?}");
    };
    assert_eq!(
        message,
        "Tones at 1 GHz and 1.00000001 GHz are both multiples of 10 Hz and of no higher \
         frequency, so the harmonic balance solves 300000003 harmonics of 10 Hz. That is more \
         than fits here"
    );
    assert!(remedy.is_some());

    let refusals = refusals_at("1.00000001G", "1.5G");
    let EngineRefusalKind::HarmonicBalance { message, .. } = &refusals[0].kind else {
        panic!("{refusals:?}");
    };
    assert!(
        message
            .starts_with("Tones at 1 GHz, 1.00000001 GHz and 1.5 GHz are all multiples of 10 Hz"),
        "{message}"
    );
}

/// A Touchstone file with another number of ports than its block connects is
/// the block's own refusal, so it is shown on the block. A file that is not
/// there refuses the run before a deck is built.
#[test]
fn a_block_its_touchstone_file_does_not_fit_is_refused_by_its_name() {
    let folder = std::env::temp_dir().join(format!("rspice-refused-amp-{}", std::process::id()));
    std::fs::create_dir_all(&folder).expect("a folder for the test's file");
    std::fs::write(
        folder.join("refused-amp.s2p"),
        "# GHz S RI R 50\n1 0 0 1 0 0 0 0 0\n2 0 0 1 0 0 0 0 0\n",
    )
    .expect("the test's file");
    let deck = "block\nV1 a 0 1\nR1 a 0 1k\nR2 b 0 1k\nR3 c 0 1k\nR4 d 0 1k\n\
         S1 a b c d 0 amp\n.model amp S TSTONEFILE=refused-amp.s2p\n.op\n.end\n";
    let mut run = parts();
    run.executable_netlist = deck.to_owned();
    run.data_files = crate::data_files::PreparedDataFiles::capture(
        deck,
        Some(&folder),
        run.execution_limits,
        &rspice_core::NoAbort,
    )
    .expect("the file is kept with the run");
    let refusals = PreparedRunSnapshot::new(run)
        .expect("the deck prepares")
        .engine_refusals(&rspice_core::NoAbort);
    let _ = std::fs::remove_dir_all(&folder);

    assert_eq!(refusals.len(), 1, "{refusals:?}");
    let EngineRefusalKind::NPort { message, instance } = &refusals[0].kind else {
        panic!("{refusals:?}");
    };
    assert!(instance.eq_ignore_ascii_case("S1"), "{instance}");
    assert_eq!(
        message,
        "'refused-amp.s2p' describes 2 ports, so S1 needs 2 or 3 nodes (ports to ground, or \
         with a shared return); it has 5"
    );
}
