//! How long a step may be is read from a module's charges and filters, whether
//! or not the module also has digital code.

use rspice_core::engine::{Engine, SimulationConfig, TransientResult};
use rspice_core::netlist::Netlist;

use crate::transient_checkpoint::assert_scheduled_deck_resumes_exactly;
use crate::veriloga_source_fixture::Fixture;

const STOP: f64 = 5e-6;
const STEP: f64 = 20e-9;

/// A register that no analog equation reads.
fn clock(half_period: u32) -> String {
    format!("reg q; initial q = 0; always #{half_period} q = ~q;\n")
}

/// A sine through 1 kohm into a module with `body` as its analog block.
fn deck(name: &str, body: &str, digital: &str, reltol: f64) -> (Fixture, String) {
    let folder = Fixture::new(name);
    let path = folder.write(
        &format!("{name}.va"),
        &format!(
            "`include \"disciplines.vams\"\n`timescale 1ns/1ps\nmodule {name}(p, o, n);\n\
             inout p, o, n; electrical p, o, n;\n{digital}analog begin {body} end\nendmodule\n"
        ),
    );
    let deck = format!(
        "one module\nv1 in 0 sin(0 1 1meg)\nr1 in x 1k\nrl out 0 1meg\nx1 x out 0 {name}\n\
         .va \"{}\" {name}\n.options reltol={reltol:e}\n.end\n",
        path.to_string_lossy().replace('\\', "/")
    );
    (folder, deck)
}

fn run(deck: &str) -> (TransientResult, usize) {
    let engine = Engine::new(SimulationConfig::default());
    let netlist = Netlist::parse(deck).expect("the deck parses");
    let result = engine
        .run_tran(&netlist, STOP, STEP)
        .expect("the deck runs");
    (result, engine.convergence_quality().timestep_reductions)
}

const CHARGE: &str =
    "I(p, n) <+ ddt(100p * V(p, n) * (1.0 + 0.4 * V(p, n))); I(o, n) <+ V(o, n) / 1k;";
const FLUX: &str =
    "V(p, n) <+ ddt(100u * I(p, n) * (1.0 + 400.0 * I(p, n))); I(o, n) <+ V(o, n) / 1k;";
const FILTER: &str = "I(p, n) <+ V(p, n) / 1k; \
                      V(o, n) <+ laplace_nd(V(p, n), {1.0}, {1.0, 100n}, 1e-7);";

/// The analog equations are the same and the register reaches none of them, so
/// the two runs are the same to the last bit.
///
/// Before a mixed module's host kept the charges of the solved step, the
/// estimate read those of the point before it, and a filter had no estimate at
/// all. With the clock the charge then took 37,802 points in place of 1,039,
/// the flux 63,020 in place of 1,043 and the filter 1,030 in place of 1,110.
#[test]
fn digital_code_changes_no_step_estimate() {
    for (name, body) in [("charge", CHARGE), ("flux", FLUX), ("filter", FILTER)] {
        let (_plain, plain) = deck(&format!("va_{name}"), body, "", 1e-5);
        let (_mixed, mixed) = deck(&format!("vams_{name}"), body, &clock(400), 1e-5);
        let (plain, mixed) = (run(&plain).0, run(&mixed).0);
        assert_eq!(
            plain.time.len(),
            mixed.time.len(),
            "{name}: points without and with digital code"
        );
        let bits = |values: &[f64]| values.iter().map(|v| v.to_bits()).collect::<Vec<_>>();
        assert_eq!(bits(&plain.time), bits(&mixed.time), "{name}: times");
        assert_eq!(plain.node_names, mixed.node_names);
        for (node, (plain, mixed)) in plain
            .node_names
            .iter()
            .zip(plain.voltages.iter().zip(&mixed.voltages))
        {
            assert_eq!(bits(plain), bits(mixed), "{name}: V({node})");
        }
    }
}

/// The error of a step is judged before anything of it is accepted, so a step
/// it refuses leaves the digital half where it was: the register turns once at
/// each of its ticks. The ticks lie closer than the steps, which therefore run
/// one or more of them, the refused ones included.
#[test]
fn a_step_refused_for_its_error_leaves_the_digital_half_alone() {
    let (_folder, deck) = deck("vams_refused", CHARGE, &clock(3), 1e-6);
    let (result, refused) = run(&deck.replace(".end\n", ".esave x1.q\n.end\n"));
    assert!(refused > 0, "no step was refused");
    let longest = result
        .time
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .fold(0.0, f64::max);
    assert!(longest > 3e-9, "no step runs a tick: {longest:e} s");
    let edges: Vec<_> = result
        .digital_trace_named("x1.q")
        .expect("the register is traced")
        .iter()
        .map(|point| ((point.time / 1e-12).round() as u64, point.value.state))
        .collect();
    use rspice_core::xspice::DigitalState::{One, Zero};
    let expected: Vec<_> = (0..=(STOP / 3e-9) as u64)
        .map(|tick| (3000 * tick, if tick % 2 == 0 { Zero } else { One }))
        .collect();
    assert_eq!(edges, expected);
}

/// What the host keeps for the estimate is of one step and is in no
/// checkpoint: a resumed run solves its first step before it judges it.
#[test]
fn a_mixed_modules_charge_resumes_exactly() {
    let (_folder, deck) = deck("vams_resumed", CHARGE, &clock(400), 1e-6);
    for split in [0.63e-6, 2.2e-6] {
        assert_scheduled_deck_resumes_exactly(
            "a mixed module's charge",
            &deck,
            STOP,
            split,
            STEP,
            SimulationConfig::default(),
        );
    }
}
