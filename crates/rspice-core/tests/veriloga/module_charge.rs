//! The charge a runtime Verilog-A `ddt` keeps from one accepted step to the
//! next is the one the step's balance was solved with, as a native
//! capacitor's is.

use std::sync::Arc;

use rspice_core::engine::{Engine, SimulationConfig, TransientResult};
use rspice_core::netlist::Netlist;

use crate::transient_checkpoint::assert_scheduled_deck_resumes_exactly;
use crate::veriloga_source_fixture::Fixture;

/// `deck` from 0 to `stop`, on `grid` where there is one.
fn run(deck: &str, stop: f64, step: f64, grid: Option<&[f64]>) -> TransientResult {
    let netlist = Netlist::parse(deck).expect("the deck parses");
    Engine::new(SimulationConfig {
        locked_time_grid: grid.map(|grid| Arc::new(grid.to_vec())),
        ..SimulationConfig::default()
    })
    .run_tran(&netlist, stop, step)
    .expect("the deck runs")
}

fn node<'a>(result: &'a TransientResult, name: &str) -> &'a [f64] {
    let index = result
        .node_names
        .iter()
        .position(|node| node.eq_ignore_ascii_case(name))
        .expect("the node is there");
    &result.voltages[index]
}

fn peak(values: impl IntoIterator<Item = f64>) -> f64 {
    values
        .into_iter()
        .fold(0.0, |most, value| f64::max(most, value.abs()))
}

/// A module that stores `charge` from `p` to `n` and runs `digital`, with the
/// line a deck names it by.
fn module(name: &str, ports: &str, charge: &str, digital: &str) -> (Fixture, String) {
    let folder = Fixture::new(name);
    let path = folder.write(
        &format!("{name}.va"),
        &format!(
            "`include \"disciplines.vams\"\n`timescale 1ns/1ps\nmodule {name}({ports});\n\
             inout {ports}; electrical {ports};\n{digital}\
             analog I(p, n) <+ ddt({charge});\nendmodule\n"
        ),
    );
    let line = format!(
        ".va \"{}\" {name}\n",
        path.to_string_lossy().replace('\\', "/")
    );
    (folder, line)
}

/// 300 pF at no voltage, 0.8 of it more or less per volt.
const SQUARE: &str = "300p * V(p, n) * (1.0 + 0.4 * V(p, n))";

/// A module's charge and a native capacitor's of the same law give the same
/// run to rounding: Newton takes both through the same tangents, and each
/// step hands the next the charge its tangent gave. A step rounds every
/// voltage by about an ulp of the largest, and no step enlarges what the
/// steps before it left, so `N` steps differ by no more than `N` of those.
///
/// Before a module kept the charge its balance was solved with, the first
/// deck's runs came 3.2e-6 V apart.
#[test]
fn a_modules_charge_steps_as_a_native_capacitors_does() {
    let (_square, square) = module("va_square", "p, n", SQUARE, "");
    let (_junction, junction) = module(
        "va_junction",
        "p, n",
        "2.0 * 400p * 0.7 * (1.0 - sqrt(1.0 - V(p, n) / 0.7))",
        "",
    );
    // One charge of three voltages, with equal derivatives by each.
    let (_sum, sum) = module(
        "va_sum",
        "p, a, b, n",
        "300p * (V(p, n) + V(a, n) + V(b, n)) * (1.0 + 0.1 * (V(p, n) + V(a, n) + V(b, n)))",
        "",
    );
    for (name, drive, ours, native) in [
        (
            "square law",
            "vin in 0 sin(0 1 1meg)",
            format!("x1 x 0 va_square\n{square}"),
            "c1 x 0 q=300p*x*(1+0.4*x)\n",
        ),
        (
            "junction",
            "vin in 0 sin(-1 1.5 1meg)",
            format!("x1 x 0 va_junction\n{junction}"),
            "c1 x 0 q=2*400p*0.7*(1-sqrt(1-x/0.7))\n",
        ),
        (
            "three voltages",
            "vin in 0 sin(0 1 1meg)\nra in a 1k\nrb in b 1k\nca a 0 10p\ncb b 0 10p",
            format!("x1 x a b 0 va_sum\n{sum}"),
            "c1 x 0 q=300p*(v(x)+v(a)+v(b))*(1+0.1*(v(x)+v(a)+v(b)))\n",
        ),
    ] {
        let deck = |device: &str| format!("charge\n{drive}\nr1 in x 1k\n{device}.end\n");
        let grid = run(&deck(&ours), 10.0e-6, 5.0e-9, None).time;
        let ours = run(&deck(&ours), 10.0e-6, 5.0e-9, Some(&grid));
        let native = run(&deck(native), 10.0e-6, 5.0e-9, Some(&grid));
        let apart = peak(
            std::iter::zip(node(&ours, "x"), node(&native, "x"))
                .map(|(ours, native)| ours - native),
        );
        let largest = peak(node(&ours, "in").iter().copied());
        let bound = grid.len() as f64 * f64::EPSILON * largest;
        assert!(apart <= bound, "{name}: {apart:e} V apart, not {bound:e}");
    }
}

/// A node held by two capacitors alone keeps its charge. Every step's
/// balance adds nothing to it, so the voltages of a point miss it by what
/// the last tangent leaves of the module's charge there, `q''/2` of the last
/// Newton step squared, however many points came before. Newton stops at
/// steps below RELTOL of the voltage and VNTOL.
///
/// Before a module kept the charge its balance was solved with, the node
/// gained charge every period: 5.5e-15 C in a hundred of the last drive.
#[test]
fn a_node_between_capacitors_keeps_its_charge() {
    let (_plain, plain) = module("va_square", "p, n", SQUARE, "");
    let (_mixed, mixed) = module(
        "va_square_clocked",
        "p, n",
        SQUARE,
        "reg clk; initial clk = 0; always #130 clk = ~clk;\n",
    );
    for (name, line) in [("va_square", &plain), ("va_square_clocked", &mixed)] {
        for drive in [
            "sin(0 1 1meg)",
            "pulse(-1 1 0.1u 5n 5n 0.4u 1u)",
            "pulse(-1 1 0.1u 0 0 0.4u 1u)",
        ] {
            let result = run(
                &format!(
                    "floating\nvin in 0 {drive}\nc1 in x 100p\nx1 x 0 {name}\n{line}\
                     .options method=gear\n.end\n"
                ),
                20.0e-6,
                5.0e-9,
                None,
            );
            let charge: Vec<f64> = std::iter::zip(node(&result, "x"), node(&result, "in"))
                .map(|(x, vin)| 300.0e-12 * x * (1.0 + 0.4 * x) + 100.0e-12 * (x - vin))
                .collect();
            let gained = peak(charge.iter().map(|now| now - charge[0]));
            let last_step = 1.0e-3 * peak(node(&result, "x").iter().copied()) + 1.0e-6;
            let bound = 0.5 * 240.0e-12 * last_step * last_step;
            assert!(
                gained <= bound,
                "{name}, {drive}: {gained:e} C gained, not {bound:e}"
            );
        }
    }
}

/// The charge kept is all a resumed run needs of the solve that gave it.
#[test]
fn a_nonlinear_module_charge_resumes_exactly() {
    let (_square, square) = module("va_square", "p, n", SQUARE, "");
    for drive in ["sin(0 1 1meg)", "pulse(-1 1 0.1u 5n 5n 0.4u 1u)"] {
        assert_scheduled_deck_resumes_exactly(
            drive,
            &format!("resume\nvin in 0 {drive}\nr1 in x 1k\nx1 x 0 va_square\n{square}.end\n"),
            4.0e-6,
            1.7e-6,
            5.0e-9,
            SimulationConfig::default(),
        );
    }
}
