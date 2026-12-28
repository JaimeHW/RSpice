//! A part of a circuit that no element connects to ground solves as the same
//! circuit with one of its nodes grounded, in every analysis.

use rspice_core::analysis::pac::{PacConfig, PacSweepType};
use rspice_core::analysis::{HbConfig, PssConfig};
use rspice_core::engine::{Engine, SimulationConfig, TransientResult};
use rspice_core::netlist::Netlist;

use super::log_capture;

fn engine() -> Engine {
    Engine::new(SimulationConfig::default())
}

fn parse(deck: &str) -> Netlist {
    Netlist::parse(deck).unwrap_or_else(|error| panic!("{error}\n{deck}"))
}

/// `deck` with its `{ground}` line left out, and with it grounding `node`.
fn isolated_and_grounded(deck: &str, node: &str) -> [Netlist; 2] {
    [String::new(), format!("vground {node} 0 0")]
        .map(|card| parse(&deck.replace("{ground}", &card)))
}

/// Compare one named series of two runs, by the tolerance the runs converge
/// to: `reltol` of its largest value above `floor`.
fn assert_same(label: &str, name: &str, isolated: &[f64], grounded: &[f64], floor: f64) {
    let reltol = SimulationConfig::default()
        .convergence_config
        .voltage_reltol;
    let largest = grounded
        .iter()
        .fold(0.0_f64, |most, value| most.max(value.abs()));
    assert_eq!(isolated.len(), grounded.len(), "{label}: {name}");
    for (index, (one, other)) in isolated.iter().zip(grounded).enumerate() {
        assert!(
            (one - other).abs() <= reltol * largest + floor,
            "{label}: {name}[{index}] is {one:e} isolated and {other:e} grounded"
        );
    }
}

const VOLTS: f64 = 1e-6;
const AMPERES: f64 = 1e-12;

/// Run `deck` both ways in time. Every voltage and every current must agree,
/// `reference` must stay at 0 V, and the isolated run must report nothing
/// the deck does not have.
fn assert_transient_as_grounded(label: &str, deck: &str, reference: &str, stop: f64, step: f64) {
    let [isolated, grounded] = isolated_and_grounded(deck, reference).map(|netlist| {
        engine()
            .run_tran(&netlist, stop, step)
            .unwrap_or_else(|error| panic!("{label}: {error}"))
    });
    assert_eq!(isolated.time.len(), grounded.time.len(), "{label}: points");
    assert_same(label, "time", &isolated.time, &grounded.time, 0.0);
    assert_eq!(isolated.node_names, grounded.node_names, "{label}");
    for name in &isolated.node_names {
        let [one, other] = [&isolated, &grounded].map(|run| voltage(run, name));
        assert_same(label, &format!("V({name})"), one, other, VOLTS);
    }
    assert!(
        voltage(&isolated, reference)
            .iter()
            .all(|level| level.abs() <= VOLTS),
        "{label}: V({reference}) moves"
    );
    let own: Vec<&String> = grounded
        .branch_names
        .iter()
        .filter(|name| !name.eq_ignore_ascii_case("vground"))
        .collect();
    assert_eq!(
        isolated.branch_names.iter().collect::<Vec<_>>(),
        own,
        "{label}: a current the deck does not have"
    );
    for name in own {
        let [one, other] = [&isolated, &grounded].map(|run| current(run, name));
        assert_same(label, &format!("I({name})"), one, other, AMPERES);
    }
}

fn voltage<'a>(run: &'a TransientResult, node: &str) -> &'a [f64] {
    let index = run
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("no V({node})"));
    &run.voltages[index]
}

fn current<'a>(run: &'a TransientResult, branch: &str) -> &'a [f64] {
    let index = run
        .branch_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(branch))
        .unwrap_or_else(|| panic!("no I({branch})"));
    &run.branch_currents[index]
}

/// The rectifier on an isolated winding, with the coupling `k`.
fn rectifier(k: f64) -> String {
    format!(
        "* rectifier on an isolated winding\n\
         v1 in 0 dc 0 ac 1 sin(0 325 50)\nl1 in 0 1\nl2 a c 10m\nk1 l1 l2 {k}\n\
         d1 a b dm\nc1 b c 100u\nrl b c 100\n{{ground}}\n.model dm d\n.end\n"
    )
}

#[test]
fn a_rectifier_on_an_isolated_winding_runs() {
    assert_transient_as_grounded("ideal coupling", &rectifier(1.0), "c", 40e-3, 10e-6);
}

#[test]
fn a_rectifier_on_an_isolated_winding_with_leakage_runs() {
    assert_transient_as_grounded("leakage", &rectifier(0.99), "c", 40e-3, 10e-6);
}

/// A supply of its own that shares nothing with the grounded circuit.
fn isolated_mains(parts: &str) -> String {
    format!(
        "* isolated mains\nv9 z 0 1\nr9 z 0 1k\nv1 a c sin(0 325 50)\n{parts}\n\
         rl b c 100\n{{ground}}\n.model dm d\n.model sw sw(vt=0.5 ron=1 roff=1meg)\n.end\n"
    )
}

#[test]
fn two_back_to_back_diodes_on_isolated_mains_run() {
    assert_transient_as_grounded(
        "clamp",
        &isolated_mains("d1 a b dm\nd2 b a dm"),
        "c",
        20e-3,
        10e-6,
    );
}

#[test]
fn a_varistor_on_isolated_mains_runs() {
    assert_transient_as_grounded(
        "varistor",
        &isolated_mains("vb vb 0 5\na1 vb 0 0 0 0 0 a b varistor rclamp=1"),
        "c",
        20e-3,
        10e-6,
    );
}

#[test]
fn a_switch_worked_from_the_grounded_side_runs() {
    assert_transient_as_grounded(
        "triac",
        &isolated_mains("s1 a b g 0 sw\nvg g 0 pulse(0 1 5m 1u 1u 1m 10m)\nl1 c c2 1m\nr7 c2 c 1"),
        "c",
        20e-3,
        10e-6,
    );
}

#[test]
fn the_functional_parts_run_on_isolated_mains() {
    for (label, part) in [
        ("ideal diode", "x1 a b RSPICE_FN_IDEAL_DIODE"),
        ("varistor", "x1 a b RSPICE_FN_VARISTOR vbreak=5"),
    ] {
        assert_transient_as_grounded(label, &isolated_mains(part), "c", 10e-3, 10e-6);
    }
}

/// The time steps of a resonance far above the mains, and of a part that
/// latches, follow the last digits of the solution: the grounded deck takes
/// others too when its load changes by one part in 1e12. What the load gets
/// does not.
#[test]
fn the_functional_parts_that_ring_or_latch_feed_the_load_as_grounded() {
    for (label, part) in [
        ("crystal", "x1 a b RSPICE_FN_CRYSTAL"),
        ("SCR", "x1 a g b RSPICE_FN_SCR\nrg a g 1k"),
        ("TRIAC", "x1 a g b RSPICE_FN_TRIAC\nrg a g 100"),
    ] {
        let [isolated, grounded] =
            isolated_and_grounded(&isolated_mains(part), "c").map(|netlist| {
                let run = engine()
                    .run_tran(&netlist, 10e-3, 10e-6)
                    .unwrap_or_else(|error| panic!("{label}: {error}"));
                assert!(
                    voltage(&run, "c").iter().all(|level| level.abs() <= VOLTS),
                    "{label}: V(c) moves"
                );
                let load = voltage(&run, "b");
                let area: f64 = run
                    .time
                    .windows(2)
                    .zip(load.windows(2))
                    .map(|(time, load)| (time[1] - time[0]) * (load[0].abs() + load[1].abs()) / 2.0)
                    .sum();
                let peak = load
                    .iter()
                    .fold(0.0_f64, |most, value| most.max(value.abs()));
                [area / 10e-3, peak]
            });
        assert_same(
            label,
            "mean and peak of |V(b)|",
            &isolated,
            &grounded,
            VOLTS,
        );
    }
}

#[test]
fn isolated_transistor_stages_run() {
    assert_transient_as_grounded(
        "bipolar",
        "* isolated stage\nv9 z 0 1\nr9 z 0 1k\nv1 p e 10\nr1 p k 1k\nr2 p b 100k\n\
         q1 k b e qn\nc1 k e 1n\n{ground}\n.model qn npn\n.end\n",
        "e",
        1e-3,
        10e-6,
    );
    assert_transient_as_grounded(
        "MOSFET",
        "* isolated stage\nv9 z 0 1\nr9 z 0 1k\nv1 d s sin(5 4 50)\nv2 g s 5\n\
         m1 d g s s mn\nrl d s 100\n{ground}\n.model mn nmos(vto=1 kp=1m)\n.end\n",
        "s",
        20e-3,
        10e-6,
    );
}

/// The far end of a line returns to a node of its own.
#[test]
fn the_far_end_of_a_line_runs() {
    assert_transient_as_grounded(
        "line",
        "* line\nv1 s 0 pulse(0 1 1n 0.1n 0.1n 20n 40n)\nrs s a 50\n\
         t1 a 0 b c z0=50 td=2n\nrl b c 75\n{ground}\n.end\n",
        "b",
        40e-9,
        0.1e-9,
    );
}

#[test]
fn the_operating_point_of_an_isolated_rectifier_is_the_grounded_one() {
    let deck = "* biased bridge\nv0 z 0 1\nr0 z 0 1k\nv1 a c 5\nd1 a b dm\nrl b c 100\n\
                {ground}\n.model dm d\n.end\n";
    let [isolated, grounded] =
        isolated_and_grounded(deck, "c").map(|netlist| engine().run_dc_op(&netlist).unwrap());
    for node in ["a", "b", "c", "z"] {
        let [one, other] =
            [&isolated, &grounded].map(|run| run.try_voltage_named(node).expect("node"));
        assert_same("operating point", node, &[one], &[other], VOLTS);
    }
    assert_eq!(isolated.branch_names.len() + 1, grounded.branch_names.len());
}

#[test]
fn the_small_signal_response_and_the_noise_are_the_grounded_ones() {
    let deck = rectifier(1.0).replace("c1 b c 100u", "i1 c b 1m\nc1 b c 1u");
    let frequencies = [50.0, 1e3, 1e5];
    let [isolated, grounded] = isolated_and_grounded(&deck, "c");
    let [one, other] =
        [&isolated, &grounded].map(|netlist| engine().run_ac(netlist, &frequencies).unwrap());
    for (one, other) in one.iter().zip(&other) {
        assert_eq!(one.node_names, other.node_names);
        for (index, name) in one.node_names.iter().enumerate() {
            let [one, other] = [one, other].map(|point| {
                let value = point.voltages[index];
                [value.re, value.im]
            });
            assert_same("AC", name, &one, &other, 1e-9);
        }
    }
    let [one, other] = [&isolated, &grounded].map(|netlist| {
        let engine = engine();
        let circuit = engine.build_circuit(netlist).unwrap();
        let node = |name| circuit.get_node_by_name(name).unwrap();
        engine
            .run_noise_with_input_source(
                netlist,
                node("b"),
                Some(node("c")),
                "v1",
                &frequencies,
                300.15,
            )
            .unwrap()
            .iter()
            .map(|point| point.output_noise_density)
            .collect::<Vec<_>>()
    });
    assert!(one.iter().all(|density| *density > 0.0));
    assert_same("noise", "output", &one, &other, 0.0);
}

#[test]
fn the_periodic_steady_states_are_the_grounded_ones() {
    let deck = "* rectifier on an isolated winding\n\
                v1 in 0 sin(0 10 1k)\nrs in p 1\nl1 p 0 10m\nl2 a c 10m\nk1 l1 l2 0.99\n\
                d1 a b dm\nc1 b c 1u\nrl b c 1k\n{ground}\n.model dm d(rs=1)\n.end\n";
    let netlists = isolated_and_grounded(deck, "c");
    let [one, other] = netlists.each_ref().map(|netlist| {
        engine()
            .run_pss(netlist, PssConfig::new(1e3))
            .unwrap_or_else(|error| panic!("shooting: {error}"))
            .result
    });
    assert_eq!(one.node_names, other.node_names);
    for (index, name) in one.node_names.iter().enumerate() {
        assert_same(
            "shooting",
            name,
            &one.waveforms[index].values,
            &other.waveforms[index].values,
            1e-3,
        );
    }
    let runs = netlists.each_ref().map(|netlist| {
        // The grid of `.options hbint numfreq=15`.
        let config = HbConfig::new(1e3)
            .with_harmonics(15)
            .with_collocation_points(31);
        engine().run_hb(netlist, config)
    });
    let [one, other] = runs.map(|run| run.expect("harmonic balance").result);
    assert_eq!(one.node_names, other.node_names);
    for (index, name) in one.node_names.iter().enumerate() {
        let [one, other] = [&one, &other].map(|run| {
            run.spectral_voltages[index]
                .coefficients
                .iter()
                .flat_map(|value| [value.re, value.im])
                .collect::<Vec<_>>()
        });
        assert_same("harmonic balance", name, &one, &other, VOLTS);
    }
}

/// What a shooting run keeps for the analyses that follow holds the deck's
/// own currents and no others, so a periodic AC run takes it.
#[test]
fn the_periodic_orbit_of_an_isolated_part_serves_the_analyses_that_follow() {
    let deck = "* clamp on an isolated winding\n\
                v1 in 0 sin(0 1 1k)\nrs in p 1\nl1 p 0 10m\nl2 a c 10m\nk1 l1 l2 0.99\n\
                r2 a b 100\nd1 b c dm\nc1 b c 1u\nrl b c 1k\n{ground}\n\
                .model dm d(rs=1)\n.end\n";
    let responses = isolated_and_grounded(deck, "c").map(|netlist| {
        let engine = engine();
        let orbit = engine
            .run_pss_operating_point_with_abort(
                &netlist,
                PssConfig::new(1e3)
                    .with_harmonics(8)
                    .with_points_per_period(128),
                &rspice_core::NoAbort,
            )
            .unwrap_or_else(|error| panic!("shooting: {error}"));
        let result = &orbit.analysis().result;
        assert_eq!(result.branch_names.len(), result.branch_waveforms.len());
        let response = engine
            .run_pac_from_pss_with_abort(
                &netlist,
                PacConfig::new()
                    .with_fundamental(1e3)
                    .with_sweep(100.0, 100.0, 1)
                    .with_sweep_type(PacSweepType::Linear)
                    .with_sidebands(-1, 1)
                    .with_input_source("v1")
                    .with_output_node("b"),
                &orbit,
                &rspice_core::NoAbort,
            )
            .unwrap_or_else(|error| panic!("periodic AC: {error}"));
        (-1..=1)
            .flat_map(|sideband| {
                let gain = response
                    .result
                    .conversion_matrix
                    .get(0, sideband, 0)
                    .unwrap();
                [gain.re, gain.im]
            })
            .collect::<Vec<_>>()
    });
    let [one, other] = &responses;
    assert!(one.iter().any(|gain| gain.abs() > 1e-3), "{one:?}");
    assert_same("periodic AC", "gain to b", one, other, VOLTS);
}

/// Run `body` with the warnings it logs on this thread collected.
fn warnings_of<T>(body: impl FnOnce() -> T) -> (T, Vec<String>) {
    log_capture::lines_logged(log::LevelFilter::Warn, body)
}

/// The operating point of `deck` and what it says about ground.
fn bias_and_notices(deck: &str) -> (rspice_core::solver::SimulationResult, Vec<String>) {
    let netlist = parse(deck);
    let (bias, warnings) = warnings_of(|| {
        engine()
            .run_dc_op(&netlist)
            .unwrap_or_else(|error| panic!("{error}\n{deck}"))
    });
    let notices = warnings
        .into_iter()
        .filter(|line| line.contains("to ground"))
        .collect();
    (bias, notices)
}

fn level(bias: &rspice_core::solver::SimulationResult, node: &str) -> f64 {
    bias.try_voltage_named(node)
        .unwrap_or_else(|| panic!("no V({node})"))
}

#[test]
fn each_isolated_part_is_named_once_with_its_reference() {
    let (bias, notices) = bias_and_notices(
        "* two parts\nv0 z 0 1\nr0 z 0 1k\nv1 a c 5\nr1 a b 1k\nr2 b c 1k\n\
         l1 p q 1m\nr3 p q 1k\n.end\n",
    );
    assert_eq!(
        notices,
        [
            "Nodes A, C, B have no connection to ground; V(C) is taken as 0 V.",
            "Nodes P, Q have no connection to ground; V(Q) is taken as 0 V.",
        ]
    );
    assert!((level(&bias, "a") - 5.0).abs() < 1e-9);
    assert!((level(&bias, "b") - 2.5).abs() < 1e-6);
    assert!(level(&bias, "c").abs() < 1e-12);
    assert_eq!(bias.branch_names.len(), 3, "{:?}", bias.branch_names);
}

/// An analysis that builds several circuits of the deck says it once too,
/// and names no node the deck does not have.
#[test]
fn an_analysis_of_several_circuits_names_a_part_once() {
    let netlist = parse(
        "* pair\nv0 z 0 1\nr0 z 0 1k\np1 a b port=1 z0=50\nr1 a b 1k\nr2 q 0 1k\nc1 q w 1n\n.end\n",
    );
    let (_, warnings) = warnings_of(|| {
        let engine = engine();
        engine.run_dc_op(&netlist).unwrap();
        engine.run_ac(&netlist, &[1e3]).unwrap();
    });
    let notices: Vec<_> = warnings
        .iter()
        .filter(|line| line.contains("ground"))
        .collect();
    assert_eq!(
        notices,
        [
            "Nodes B, A have no connection to ground; V(B) is taken as 0 V.",
            "Voltage Node (W) does not have a DC path to ground",
        ]
    );
    let mut unique = warnings.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), warnings.len(), "{warnings:?}");
}

/// A deck that names no ground and has no source to take a reference from is
/// one isolated part.
#[test]
fn a_deck_without_ground_is_tied_at_its_first_node() {
    let (bias, notices) = bias_and_notices("* passive\ni1 q p 1m\nr1 p q 1k\n.end\n");
    assert_eq!(
        notices,
        ["Nodes Q, P have no connection to ground; V(Q) is taken as 0 V."]
    );
    assert!((level(&bias, "p") - 1.0).abs() < 1e-9);
    assert!(level(&bias, "q").abs() < 1e-12);
}

/// The tie is no device of the deck: nothing counts it or lists it.
#[test]
fn a_tie_is_not_a_device() {
    let deck = "* counted\nv0 z 0 1\nr0 z 0 1k\nv1 a c 5\nr1 a c 1k\n{ground}\n.end\n";
    let [isolated, grounded] = isolated_and_grounded(deck, "c")
        .map(|netlist| engine().build_circuit(&netlist).expect("deck builds"));
    assert_eq!(isolated.device_count() + 1, grounded.device_count());
}

#[test]
fn an_initial_condition_sets_the_level_of_a_part_and_a_nodeset_does_not() {
    let deck = "* level\nv0 z 0 1\nr0 z 0 1k\nv1 a c 5\nr1 a c 1k\n{card}\n.end\n";
    let (bias, notices) = bias_and_notices(&deck.replace("{card}", ".ic v(c)=3"));
    assert_eq!(
        notices,
        ["Nodes A, C have no connection to ground; V(C) is taken as 3 V."]
    );
    assert!((level(&bias, "a") - 8.0).abs() < 1e-9);
    assert!((level(&bias, "c") - 3.0).abs() < 1e-9);
    let run = engine()
        .run_tran(&parse(&deck.replace("{card}", ".ic v(c)=3")), 1e-6, 1e-7)
        .unwrap();
    assert!(
        voltage(&run, "c")
            .iter()
            .all(|level| (level - 3.0).abs() < 1e-9)
    );
    let (bias, _) = bias_and_notices(&deck.replace("{card}", ".nodeset v(c)=3"));
    assert!(level(&bias, "c").abs() < 1e-9);
}

/// An `.ic` on another node than the reference is met as in the grounded
/// deck: the part starts from the reference at 0 V and nothing jumps when
/// time starts.
#[test]
fn an_initial_condition_inside_a_part_is_met_from_its_reference() {
    let deck = "* charging\nv0 z 0 1\nr0 z 0 1k\nv1 a c 5\nr1 a b 1k\nc1 b c 1u\n{ground}\n\
                .ic v(b)=2\n.end\n";
    assert_transient_as_grounded("charging", deck, "c", 1e-3, 1e-6);
    let run = engine()
        .run_tran(&parse(&deck.replace("{ground}", "")), 1e-3, 1e-6)
        .unwrap();
    // R1 charges C1 by 3 V/ms at first, and by less from then on.
    let first = run.time[1];
    for (node, start, slope) in [("a", 5.0, 0.0), ("b", 2.0, 3e3), ("c", 0.0, 0.0)] {
        let voltage = voltage(&run, node);
        assert!(
            (voltage[0] - start).abs() < VOLTS,
            "V({node}) starts at {}",
            voltage[0]
        );
        assert!(
            (voltage[1] - voltage[0]).abs() <= slope * first + VOLTS,
            "V({node}) goes from {} to {} in {first:e} s",
            voltage[0],
            voltage[1]
        );
    }
}

/// The node that holds an integral is not in the deck: its element is named.
#[test]
fn an_integral_without_a_dc_value_is_named_after_its_element() {
    let netlist = parse(
        "* integrators\nv1 in 0 0\nr1 in 0 1k\ne1 out 0 laplace {v(in)} {1/(s*s)}\n\
         r2 out 0 1k\nx1 in two part\nr3 two 0 1k\n.subckt part a b\n\
         e2 b 0 laplace {v(a)} {1/s}\n.ends\n.end\n",
    );
    let (_, warnings) = warnings_of(|| engine().run_dc_op(&netlist).unwrap());
    let named: Vec<_> = warnings
        .iter()
        .filter(|line| line.contains("DC path") || line.contains("DC value"))
        .collect();
    assert_eq!(
        named,
        [
            "Nothing in the circuit sets the DC value of the integral in 'E1'",
            "Nothing in the circuit sets the DC value of the integral in 'X1.E2'",
        ]
    );
}

/// A capacitor to ground connects a part, whose node keeps its own warning.
#[test]
fn a_part_with_a_capacitor_to_ground_is_not_isolated() {
    let (_, notices) =
        bias_and_notices("* coupled\nv1 in 0 1\nr1 in 0 1k\nc1 in mid 1n\nc2 mid 0 1n\n.end\n");
    assert_eq!(
        notices,
        ["Voltage Node (MID) does not have a DC path to ground"]
    );
}

/// A shunt from every node to ground is a connection the deck asked for.
#[test]
fn a_deck_with_a_shunt_has_no_isolated_part() {
    for option in ["rshunt=1e9", "gshunt=1n", "cshunt=1p"] {
        let (_, notices) = bias_and_notices(&format!(
            "* shunted\nv0 z 0 1\nr0 z 0 1k\nv1 a c 5\nr1 a c 1k\n.options {option}\n.end\n"
        ));
        assert!(
            notices.iter().all(|line| !line.contains("no connection")),
            "{option}: {notices:?}"
        );
    }
}

/// The third pin a Q card leaves out is node 0. It connects the transistor's
/// part to ground when its junction carries a current.
#[test]
fn a_substrate_that_carries_current_connects_its_part_to_ground() {
    for (card, isolated) in [("is=1e-15", true), ("is=1e-15 cjs=1p", false)] {
        let (_, notices) = bias_and_notices(&format!(
            "* stage\nv0 z 0 1\nr0 z 0 1k\nv1 p e 5\nr1 p k 1k\nr2 p b 1meg\nq1 k b e qn\n\
             .model qn npn({card})\n.end\n"
        ));
        assert_eq!(
            notices.iter().any(|line| line.contains("no connection")),
            isolated,
            "{card}: {notices:?}"
        );
    }
}

/// A code model's differential output drives its two nets against each other
/// and a single-ended one drives its net against ground.
#[test]
fn a_code_model_is_asked_what_it_drives() {
    for (output, isolated) in [("%vd(b c)", true), ("b", false)] {
        let (bias, notices) = bias_and_notices(&format!(
            "* amplifier\nv1 a 0 1\nr1 a 0 1k\na1 a {output} amp\nr2 b c 1k\n\
             .model amp gain(gain=2)\n.end\n"
        ));
        assert_eq!(
            notices.iter().any(|line| line.contains("no connection")),
            isolated,
            "{output}: {notices:?}"
        );
        assert!(
            (level(&bias, "b") - level(&bias, "c") - if isolated { 2.0 } else { 0.0 }).abs() < 1e-6
        );
    }
}

/// A run from initial conditions starts a capacitor without one uncharged,
/// whichever node of the part is the reference.
#[test]
fn a_capacitor_without_an_initial_condition_starts_uncharged_in_an_isolated_part() {
    for (label, cards) in [
        ("first node", "c1 a b 1u ic=1\nc2 b c 1u"),
        ("middle node", "c2 b c 1u\nc1 b a 1u ic=-1"),
        ("last node", "c2 c b 1u\nc1 a b 1u ic=1"),
    ] {
        let run = engine()
            .run_tran_with_startup_mode_and_abort(
                &parse(&format!(
                    "* stack\nv0 z 0 1\nr0 z 0 1k\n{cards}\nr1 a b 1k\nr2 b c 1k\n.end\n"
                )),
                1e-3,
                1e-6,
                rspice_core::engine::TransientStartupMode::Uic,
                &rspice_core::NoAbort,
            )
            .unwrap_or_else(|error| panic!("{label}: {error}"));
        let [a, b, c] = ["a", "b", "c"].map(|node| voltage(&run, node));
        for (index, time) in run.time.iter().enumerate() {
            let expected = (-time / 1e-3).exp();
            assert!(
                (a[index] - b[index] - expected).abs() < 1e-3,
                "{label}: C1 has {} V at {time:e} s",
                a[index] - b[index]
            );
            assert!(
                (b[index] - c[index]).abs() < VOLTS,
                "{label}: C2 has {} V at {time:e} s",
                b[index] - c[index]
            );
        }
        // One of the three is the reference and never moves.
        assert!(
            [a, b, c]
                .iter()
                .any(|level| level.iter().all(|value| value.abs() < VOLTS)),
            "{label}: no node stays at 0 V"
        );
    }
}

/// A capacitor's own voltage starts an isolated part from its tied node.
#[test]
fn a_run_from_initial_conditions_starts_at_the_tied_node() {
    let run = engine()
        .run_tran_with_startup_mode_and_abort(
            &parse("* discharge\nv0 z 0 1\nr0 z 0 1k\nr1 a b 1k\nc1 a b 1n ic=5\n.end\n"),
            1e-6,
            1e-8,
            rspice_core::engine::TransientStartupMode::Uic,
            &rspice_core::NoAbort,
        )
        .unwrap();
    let [a, b] = ["a", "b"].map(|node| voltage(&run, node));
    assert!(a[0].abs() < 1e-9 || b[0].abs() < 1e-9, "{} {}", a[0], b[0]);
    for ((time, a), b) in run.time.iter().zip(a).zip(b) {
        let expected = 5.0 * (-time / 1e-6).exp();
        assert!((a - b - expected).abs() < 5e-3, "{time:e}: {}", a - b);
        assert!(a.abs().min(b.abs()) < 1e-6, "{time:e}: {a} {b}");
    }
}
