//! Numbers on a subcircuit's cards that each instance gives a value of its
//! own.
//!
//! Every expected value is worked out by hand from the card with the
//! instance's numbers written in it, and stands beside the assertion.

use num_complex::Complex64;
use rspice_core::engine::{Engine, SimulationConfig};
use rspice_core::netlist::Netlist;

fn operating_point(deck: &str) -> rspice_core::solver::SimulationResult {
    let netlist = Netlist::parse(deck).expect("the deck parses");
    Engine::new(SimulationConfig::default())
        .run_dc_op(&netlist)
        .expect("the operating point solves")
}

fn at(names: &[String], node: &str) -> usize {
    names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("{node} is missing from {names:?}"))
}

/// Instances of `cell`, one with each of `settings`, each into 1 kohm from
/// the node `n1`, `n2` and so on, with `V1` holding `in` at 2 V.
fn loaded(settings: &[&str], cards: &str) -> String {
    let mut deck = String::from("instances with values\nV1 in 0 2\n");
    for (index, setting) in settings.iter().enumerate() {
        let n = index + 1;
        deck.push_str(&format!("X{n} in n{n} cell {setting}\nR{n} n{n} 0 1k\n"));
    }
    deck + cards + ".op\n.end\n"
}

fn assert_voltages(cases: &[(&str, f64)], cards: &str) {
    let settings = cases
        .iter()
        .map(|(setting, _)| *setting)
        .collect::<Vec<_>>();
    let result = operating_point(&loaded(&settings, cards));
    for (index, (setting, expected)) in cases.iter().enumerate() {
        let got = result.node_voltages[at(&result.node_names, &format!("n{}", index + 1))];
        assert!(
            (got - expected).abs() < 1e-6 * expected.abs().max(1.0),
            "`{setting}` gives {got} V, not {expected} V"
        );
    }
}

fn refusal(deck: &str) -> String {
    let refused = Netlist::parse(deck).and_then(|netlist| {
        Engine::new(SimulationConfig::default())
            .run_dc_op(&netlist)
            .map_err(|error| rspice_core::netlist::ParseError::InvalidValue(error.to_string()))
    });
    refused.expect_err("the deck is refused").to_string()
}

/// `Rser` divides 1 V with the 1 kohm load; without one the load has it all.
#[test]
fn a_voltage_sources_series_resistance_is_the_instances() {
    assert_voltages(
        &[("RS=1k", 0.5), ("RS=3k", 0.25), ("RS=0", 1.0), ("", 0.2)],
        ".subckt cell p q RS=4k\nV1 q 0 1 Rser={RS}\n.ends\n",
    );
}

/// `Cpar` and `Rser` make the source a low-pass filter whose corner is
/// `1/(2 pi Rser Cpar)`: 1 kHz for one instance, 500 Hz by default.
#[test]
fn a_voltage_sources_parallel_capacitance_is_the_instances() {
    let deck = "corner\nX1 b cell FC=1k\nX2 c cell\n\
                .subckt cell q FC=500\n\
                V1 q 0 AC 1 Rser=1k Cpar={1/(2*pi*1k*FC)}\n.ends\n.end\n";
    let netlist = Netlist::parse(deck).expect("the deck parses");
    let results = Engine::new(SimulationConfig::default())
        .run_ac(&netlist, &[1e3])
        .expect("the sweep solves");
    for (node, corner) in [("b", 1e3), ("c", 500.0)] {
        let got = results[0].voltages[at(&results[0].node_names, node)];
        let want = Complex64::new(1.0, 1e3 / corner).inv();
        assert!((got - want).norm() < 1e-9, "V({node}) is {got}, not {want}");
    }
}

#[test]
fn a_negative_series_resistance_is_refused_for_the_instance_that_gives_it() {
    let deck = loaded(
        &["RS=1", "RS=-1"],
        ".subckt cell p q RS=1\nV1 q 0 1 Rser={RS}\n.ends\n",
    );
    let error = refusal(&deck);
    for part in [
        "line 8",
        "in subcircuit instance 'X2'",
        "RSER=-1 must be finite and non-negative",
    ] {
        assert!(error.contains(part), "{part} is missing from: {error}");
    }
}

/// `Rpar=0` says there is no parallel resistance, so the 2 V input reaches
/// the load through 1 kohm; `Rpar=1k` takes half of the current again.
#[test]
fn a_parallel_resistance_of_zero_is_none_in_the_instance_that_gives_it() {
    assert_voltages(
        &[("RP=0", 1.0), ("RP=1k", 2.0 / 3.0)],
        ".subckt cell p q RP=0\nR1 p q 1k\nC1 q 0 1u Rpar={RP}\n.ends\n",
    );
}

/// LTspice's square law `1m*(V(p) - VTO)^2` with 2 V at `p`, into 1 kohm.
/// `DIR=-1` conducts below the threshold instead, the other way, and a
/// `DIR` whose integer part is zero leaves the source linear.
#[test]
fn a_square_law_sources_threshold_and_direction_are_the_instances() {
    assert_voltages(
        &[
            ("VT=1", 1.0),
            ("VT=0.5", 2.25),
            ("VT=-1", 9.0),
            ("VT=3", 0.0),
            ("VT=3 DR=-1", -1.0),
            ("VT=1 DR=0", 2.0),
            ("VT=1 DR=-0.5", 2.0),
            ("", 4.0),
        ],
        ".subckt cell p q VT=0 DR=1\nG1 0 q p 0 1m vto={VT} dir={DR}\n.ends\n",
    );
}

/// 1 mA (or 1 V) times `1 + TC1*dT + TC2*dT^2` with `dT` = 100 degrees.
#[test]
fn a_behavioral_sources_temperature_coefficients_are_the_instances() {
    for source in ["B1 0 q I=1m", "B1 q 0 V=1"] {
        assert_voltages(
            &[
                ("TA=0.01", 2.0),
                ("TA=0.01 TB=1e-4", 3.0),
                ("TB=2e-4", 3.0),
                ("", 1.0),
            ],
            &format!(
                ".subckt cell p q TA=0 TB=0\n{source} tc1={{TA}} tc2={{TB}}\n.ends\n\
                 .options temp=127\n"
            ),
        );
    }
}
