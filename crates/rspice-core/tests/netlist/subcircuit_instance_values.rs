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

#[test]
fn negative_parasitics_are_refused_on_the_card_that_supplies_them() {
    for (card, key) in [
        ("R1 p q 1k", "RSER"),
        ("R1 p q 1k", "RPAR"),
        ("C1 p q 1u", "LSER"),
        ("L1 p q 1m", "CPAR"),
        ("B1 p q I=1m", "RPAR"),
    ] {
        for (value, parameter) in [("-1", ""), ("{bad}", ".param bad=-1\n")] {
            let deck = format!(
                "* literal or forward parameter\nV1 p 0 1\n{card} {key}={value}\nR2 q 0 1k\n{parameter}.op\n.end\n"
            );
            let error = refusal(&deck);
            assert!(error.contains("line 3"), "{deck}{error}");
            assert!(error.to_ascii_uppercase().contains(key), "{deck}{error}");
        }
        let deck = loaded(
            &["bad=1", "bad=-1"],
            &format!(".subckt cell p q bad=1\n{card} {key}={{bad}}\n.ends\n"),
        );
        let error = refusal(&deck);
        for part in [
            "line 8",
            "in subcircuit instance 'X2'",
            key,
            "finite and non-negative",
        ] {
            assert!(error.contains(part), "{deck}{error}");
        }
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

/// A URC line's resistance from end to end is its length times `RPERL`, so
/// 1 mA through it drops one volt for each unit of length. An instance's `M`
/// puts that many lines side by side.
#[test]
fn a_distributed_rc_lines_length_is_the_instances() {
    let deck = "lines\nX1 a cell LEN=2\nX2 b cell LEN=3 N=5\nX3 c cell\nX4 d cell LEN=2 M=4\n\
                I1 0 a 1m\nI2 0 b 1m\nI3 0 c 1m\nI4 0 d 1m\n\
                .model line urc (k=2 fmax=1g rperl=1k cperl=1p)\n\
                .subckt cell p LEN=1 N=3\nU1 p 0 0 line l={LEN} n={N}\n.ends\n.op\n.end\n";
    let result = operating_point(deck);
    for (node, expected) in [("a", 2.0), ("b", 3.0), ("c", 1.0), ("d", 0.5)] {
        let got = result.node_voltages[at(&result.node_names, node)];
        assert!((got - expected).abs() < 1e-6, "V({node}) is {got}");
    }
    let sections = |instance: &str| {
        result
            .node_names
            .iter()
            .filter(|name| {
                name.to_ascii_uppercase()
                    .starts_with(&format!("{instance}.U1#HI"))
            })
            .count()
    };
    assert_eq!((sections("X1"), sections("X2")), (3, 5));
}

/// ngspice picks the section count from the length when the line gives none:
/// `ln(w ((k-1)/k)^2)/ln(k)` with `w = 2 pi fmax rperl cperl L^2`. With k=2
/// and `w = 6.283 L^2` that is 3 for L=1, where `w` is below 35, and
/// ln(157.08)/ln(2) = 7.29, so 7, for L=10.
#[test]
fn a_distributed_rc_lines_section_count_follows_the_instances_length() {
    let deck = "lines\nX1 a cell\nX2 b cell LEN=10\nI1 0 a 1m\nI2 0 b 1m\n\
                .model line urc (k=2 fmax=1g rperl=1k cperl=1p)\n\
                .subckt cell p LEN=1\nU1 p 0 0 line l={LEN}\n.ends\n.op\n.end\n";
    let result = operating_point(deck);
    let has = |node: &str| {
        result
            .node_names
            .iter()
            .any(|name| name.eq_ignore_ascii_case(node))
    };
    assert!(has("X1.U1#HI3") && !has("X1.U1#HI4"));
    assert!(has("X2.U1#HI7") && !has("X2.U1#HI8"));
}

/// With `ISPERL` the shunts are diodes whose saturation currents add up to
/// `ISPERL*L`: k sums of the section scales are what `urcsetup.c` divides
/// by. The line is held at -1 V, where each diode carries its saturation
/// current, so its two ends together take `ISPERL*L` = 2 nA for L=2.
#[test]
fn a_distributed_rc_lines_diodes_are_the_instances() {
    let deck = "lines\nV1 a 0 -1\nV2 b 0 -1\nX1 a cell LEN=2\nX2 b cell\n\
                .model line urc (k=2 fmax=1g rperl=1 cperl=1p isperl=1n)\n\
                .subckt cell p LEN=1\nU1 p p 0 line l={LEN} n=3\n.ends\n.op\n.end\n";
    let result = operating_point(deck);
    let current = |source: &str| result.branch_currents[at(&result.branch_names, source)].abs();
    for (source, expected) in [("V1", 2e-9), ("V2", 1e-9)] {
        let got = current(source);
        assert!(
            (got - expected).abs() < 1e-2 * expected,
            "{source} carries {got}, not {expected}"
        );
    }
}

#[test]
fn a_distributed_rc_line_without_a_length_is_refused_for_its_instance() {
    let deck = "lines\nX1 a cell LEN=1\nX2 a cell LEN=0\nI1 0 a 1m\n\
                .model line urc (k=2)\n\
                .subckt cell p LEN=1\nU1 p 0 0 line l={LEN}\n.ends\n.op\n.end\n";
    let error = refusal(deck);
    for part in [
        "line 7",
        "in subcircuit instance 'X2'",
        "URC line 'U1' needs a positive length L",
    ] {
        assert!(error.contains(part), "{part} is missing from: {error}");
    }
}
