//! Diodes whose saturation current outgrows the rest of the circuit when hot.
//!
//! With N=0.1 a saturation current of 1e-15 A at 27 C is 3e7 A at 65 C and
//! 1e15 A at 80 C, so a junction at rest conducts 1e10 S and 4e17 S beside
//! resistors of ohms. TI's LM317-N model holds two of them. Every such diode
//! is a short circuit to the solver's resolution, so each answer below is the
//! resistors' alone.

use rspice_core::engine::{Engine, SimulationConfig, SpiceDialect};
use rspice_core::netlist::Netlist;
use rspice_core::{SimulationError, SimulationResult};

/// 1 V through `source` ohms into two hot diodes, one to each end of a
/// 432.9 kohm resistor, and `load` if there is one.
fn deck(temp: f64, source: f64, load: &str, drive: &str, analysis: &str) -> String {
    format!(
        "* two hot diodes\nV1 y 0 {drive}\nR1 y ii {source}\nD1 ii c DD1\nR8 c n 432.9k\n\
         D2 n ii DD1\n{load}\n.model DD1 D(IS=1e-15 N=0.1)\n.temp {temp}\n{analysis}\n.end\n"
    )
}

fn operating_point(deck: &str) -> Result<SimulationResult, SimulationError> {
    let netlist = Netlist::parse(deck).expect("deck parses");
    Engine::new(SimulationConfig::default()).run_dc_op(&netlist)
}

/// Every node behind the source resistance stands at `expected`, to the
/// tolerance of the node test itself.
fn assert_nodes(label: &str, voltage: impl Fn(&str) -> Option<f64>, expected: f64) {
    let tolerances = SimulationConfig::default().convergence_config;
    let allowed = tolerances.voltage_reltol * expected + tolerances.voltage_abstol;
    for node in ["ii", "c", "n"] {
        let voltage = voltage(node).unwrap_or_else(|| panic!("{label}: no node {node}"));
        assert!(
            (voltage - expected).abs() <= allowed,
            "{label}: V({node}) = {voltage:.9}, expected {expected:.9}"
        );
    }
}

/// The limiter took the logarithm of zero for a junction at rest once the
/// saturation current passed VT/sqrt(2), and no aid could start.
#[test]
fn hot_diodes_that_carry_no_current_leave_every_node_at_the_supply() {
    for temp in [27.0, 50.0, 60.0, 65.0, 70.0, 75.0, 80.0, 90.0, 100.0] {
        let result = operating_point(&deck(temp, 1.0, "", "1", ".op"))
            .unwrap_or_else(|error| panic!("{temp} C: {error}"));
        assert_nodes(
            &format!("{temp} C"),
            |node| result.try_voltage_named(node),
            1.0,
        );
    }
}

/// Past 1e12 S the pivot that ties the diodes to the resistors is rounding,
/// the refined solve stops anywhere between the rails, and it stops there
/// every time: at 71 C with 1 kohm and 2.2 kohm it read 0.317 V as a
/// converged 0.6875 V.
#[test]
fn hot_diodes_under_load_divide_the_supply_by_the_resistors() {
    for temp in (60..=90).map(f64::from) {
        for (source, load) in [(1.0, 1.0), (1.3, 0.7), (3.3, 7.1), (1e3, 2.2e3)] {
            for node in ["c", "n"] {
                let label = format!("{temp} C, {source} ohm, {load} ohm at {node}");
                let load_line = format!("RL {node} 0 {load}");
                let result = operating_point(&deck(temp, source, &load_line, "1", ".op"))
                    .unwrap_or_else(|error| panic!("{label}: {error}"));
                assert_nodes(
                    &label,
                    |node| result.try_voltage_named(node),
                    load / (source + load),
                );
            }
        }
    }
}

/// The Xyce dialect returns Circuit LU's own answer and the faer backend its
/// own, neither refined. Both may refuse the circuit; neither may answer it
/// wrong.
#[test]
fn no_dialect_or_backend_accepts_a_wrong_divider() {
    let mut solved = 0;
    for (dialect, options) in [
        (SpiceDialect::Xyce, ""),
        (SpiceDialect::BestAvailable, ".options solver=faer"),
    ] {
        for temp in (60..=90).map(f64::from) {
            for (source, load) in [(1.0, 1.0), (1.3, 0.7), (3.3, 7.1), (1e3, 2.2e3)] {
                let label = format!("{dialect:?} {options} {temp} C, {source} ohm, {load} ohm");
                let load_line = format!("RL c 0 {load}\n{options}");
                let netlist = Netlist::parse(&deck(temp, source, &load_line, "1", ".op"))
                    .expect("deck parses");
                let config = SimulationConfig {
                    spice_dialect: dialect,
                    ..SimulationConfig::default()
                };
                if let Ok(result) = Engine::new(config).run_dc_op(&netlist) {
                    solved += 1;
                    assert_nodes(
                        &label,
                        |node| result.try_voltage_named(node),
                        load / (source + load),
                    );
                }
            }
        }
    }
    assert!(solved > 0, "no run solved");
}

/// A transient starts from the same operating point and keeps to it, also
/// where the diodes store charge and its quiet steps are tried apart.
#[test]
fn hot_diodes_follow_a_ramped_supply() {
    let cases = [65.0, 71.0, 72.0, 80.0]
        .into_iter()
        .flat_map(|temp| [(temp, false), (temp, true)]);
    for (temp, charged) in cases {
        let mut deck = deck(
            temp,
            1e3,
            if charged {
                "RL c 0 2.2k\nC1 c 0 50p"
            } else {
                "RL c 0 2.2k"
            },
            "PWL(0 0.5 1u 0.5 2u 1)",
            ".tran 0.1u 3u",
        );
        if charged {
            deck = deck.replace("N=0.1)", "N=0.1 CJO=2p)");
        }
        let netlist = Netlist::parse(&deck).expect("deck parses");
        let result = Engine::new(SimulationConfig::default())
            .run_tran(&netlist, 3e-6, 1e-7)
            .unwrap_or_else(|error| panic!("{temp} C: {error}"));
        let waveform = |node: &str| result.try_voltage_waveform_named(node);
        let first = |node: &str| waveform(node)?.first().copied();
        let last = |node: &str| waveform(node)?.last().copied();
        assert_nodes(&format!("{temp} C at the start"), first, 0.34375);
        assert_nodes(&format!("{temp} C at 3 us"), last, 0.6875);
    }
}

/// At 100 C the junctions conduct 1e26 S and at 125 C 1e37 S, and a load of
/// millisiemens, then any load, is lost even from the exact sums of the node
/// equations. The run is refused, and the refusal names the conductance it
/// found and never the wiring, which is sound: the transient's linear seed
/// used to report every row it left out.
#[test]
fn a_conductance_past_all_precision_is_refused_by_name() {
    let refused = |temp, source, load| {
        operating_point(&deck(temp, source, load, "1", ".op"))
            .expect_err("the load is lost from the node equations")
            .to_string()
    };
    let messages = [
        refused(100.0, 1e3, "RL c 0 2.2k"),
        refused(125.0, 1.0, "RL c 0 1"),
    ];
    let netlist = Netlist::parse(&deck(
        125.0,
        1.0,
        "RL c 0 1\nEX x 0 VALUE={V(c)*2}\nRX x 0 1k",
        "PWL(0 0.5 1u 1)",
        ".tran 0.1u 3u",
    ))
    .expect("deck parses");
    let transient = Engine::new(SimulationConfig::default())
        .run_tran(&netlist, 3e-6, 1e-7)
        .expect_err("no starting point is known at 125 C")
        .to_string();
    for message in messages.iter().chain([&transient]) {
        assert!(
            message.contains("the conductance between nodes '"),
            "{message}"
        );
        assert!(
            ["wiring", "floating", "loops of ideal"]
                .iter()
                .all(|wrong| !message.contains(wrong)),
            "{message}"
        );
    }
}
