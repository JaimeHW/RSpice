//! The charge a runtime Verilog-A `ddt` keeps from one accepted step to the
//! next is the one the step's balance was solved with, as a native
//! capacitor's is.

use std::sync::Arc;

use rspice_core::NoAbort;
use rspice_core::engine::{Engine, SimulationConfig, TransientResult, TransientStartupMode};
use rspice_core::netlist::Netlist;

use crate::transient_checkpoint::assert_scheduled_deck_resumes_exactly;
use crate::veriloga_source_fixture::Fixture;

/// `deck` from 0 to `stop`, on `grid` where there is one.
pub(crate) fn run(deck: &str, stop: f64, step: f64, grid: Option<&[f64]>) -> TransientResult {
    let netlist = Netlist::parse(deck).expect("the deck parses");
    Engine::new(SimulationConfig {
        locked_time_grid: grid.map(|grid| Arc::new(grid.to_vec())),
        ..SimulationConfig::default()
    })
    .run_tran(&netlist, stop, step)
    .expect("the deck runs")
}

pub(crate) fn node<'a>(result: &'a TransientResult, name: &str) -> &'a [f64] {
    let index = result
        .node_names
        .iter()
        .position(|node| node.eq_ignore_ascii_case(name))
        .expect("the node is there");
    &result.voltages[index]
}

pub(crate) fn peak(values: impl IntoIterator<Item = f64>) -> f64 {
    values
        .into_iter()
        .fold(0.0, |most, value| f64::max(most, value.abs()))
}

/// A module that stores `charge` from `p` to `n` and runs `digital`, with the
/// line a deck names it by.
pub(crate) fn module(name: &str, ports: &str, charge: &str, digital: &str) -> (Fixture, String) {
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
/// Before the whole circuit left the trapezoid where a module's rate
/// alternates, the module gave its own rate another value there, and the node
/// gained the difference.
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
        for (drive, method) in [
            "sin(0 1 1meg)",
            "pulse(-1 1 0.1u 5n 5n 0.4u 1u)",
            "pulse(-1 1 0.1u 0 0 0.4u 1u)",
        ]
        .iter()
        .flat_map(|drive| [(drive, "gear"), (drive, "trap")])
        {
            let result = run(
                &format!(
                    "floating\nvin in 0 {drive}\nc1 in x 100p\nx1 x 0 {name}\n{line}\
                     .options method={method}\n.end\n"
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
                "{name}, {drive}, {method}: {gained:e} C gained, not {bound:e}"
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

/// A charge whose slope jumps by a pico-coulomb per volt either way of
/// 0.3 V, on a source of 1 V at 1 MHz.
const CORNER: &str = "1p * (2.0 * V(p, n) + abs(V(p, n) - 0.3))";

fn corner_deck(line: &str) -> String {
    format!("corner\nvin in 0 sin(0 1 1meg)\nx1 in 0 va_corner\n{line}.options method=trap\n.end\n")
}

fn corner_charge(v: f64) -> f64 {
    1.0e-12 * (2.0 * v + (v - 0.3).abs())
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Rule {
    Euler,
    Trapezoid,
    Gear,
    Mean,
}

/// The rule that each step of a charge on the source `vin` was taken by, from
/// the second on: the one that gives the step's current from the charges and
/// the current before it.
fn rules(result: &TransientResult, charge: fn(f64) -> f64) -> Vec<Rule> {
    let q: Vec<f64> = node(result, "in").iter().map(|&v| charge(v)).collect();
    let current = module_current(result);
    (2..q.len())
        .map(|n| {
            let [h, p] = [n, n - 1].map(|n| result.time[n] - result.time[n - 1]);
            let r = h / p;
            let secant = (q[n] - q[n - 1]) / h;
            let trapezoid = 2.0 * secant - current[n - 1];
            let gear = ((1.0 + 2.0 * r) / (1.0 + r) * (q[n] - q[n - 1])
                - r * r / (1.0 + r) * (q[n - 1] - q[n - 2]))
                / h;
            [
                (Rule::Euler, secant),
                (Rule::Trapezoid, trapezoid),
                (Rule::Gear, gear),
                (Rule::Mean, 0.5 * (gear + trapezoid)),
            ]
            .into_iter()
            .map(|(rule, rate)| (rule, (rate - current[n]).abs()))
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .expect("there are four rules")
            .0
        })
        .collect()
}

/// The current that `vin` gives the module, the only thing on it.
pub(crate) fn module_current(result: &TransientResult) -> Vec<f64> {
    result
        .try_branch_current_waveform_named("vin")
        .expect("the source's current is there")
        .iter()
        .map(|current| -current)
        .collect()
}

/// Where a corner in a module's charge has the trapezoid alternate, the
/// circuit takes one step by Gear's rule and one by the mean of the two, and
/// is back on the trapezoid's own course after them: the current then misses
/// the charge's derivative by `h^2 q'''/12` and terms of `h^3`, so by less
/// than twice that. Gear's step alone would leave three times that much
/// more, with its sign turning every step.
#[test]
fn a_corner_costs_one_pair_of_steps_off_the_trapezoid() {
    let (_corner, line) = module("va_corner", "p, n", CORNER, "");
    let h = 5.0e-9;
    let grid: Vec<f64> = (0..=600).map(|n| n as f64 * h).collect();
    let result = run(&corner_deck(&line), 3.0e-6, h, Some(&grid));
    let taken = rules(&result, corner_charge);
    let current = module_current(&result);
    let omega = 2.0e6 * std::f64::consts::PI;
    let above = |t: f64| (omega * t).sin() > 0.3;
    let corners: Vec<usize> = (1..=600)
        .filter(|&n| above(result.time[n]) != above(result.time[n - 1]))
        .collect();
    assert_eq!(corners.len(), 6);
    // The first steps, at order one, leave a wrong rate as a corner does, and
    // the pair that ends it falls on the first corner.
    for (k, &corner) in corners.iter().enumerate().skip(1) {
        let end = corners.get(k + 1).copied().unwrap_or(601);
        let rule = |n: usize| taken[n - 2];
        let left: Vec<usize> = (corner..end)
            .filter(|&n| rule(n) != Rule::Trapezoid)
            .collect();
        let &[gear, mean] = left.as_slice() else {
            panic!("corner {k} at step {corner}: {left:?} are not the trapezoid's");
        };
        assert_eq!(
            (rule(gear), rule(mean), mean),
            (Rule::Gear, Rule::Mean, gear + 1)
        );
        for (&t, &current) in result.time[mean..end].iter().zip(&current[mean..end]) {
            let slope = if above(t) { 3.0e-12 } else { 1.0e-12 };
            let missed = (current - slope * omega * (omega * t).cos()).abs();
            let bound = slope * omega.powi(3) * h * h / 6.0;
            assert!(
                missed <= bound,
                "{t:e} s: {missed:e} A missed, not {bound:e}"
            );
        }
    }
}

/// With steps the engine chooses, a corner costs one such pair too: six
/// corners, six pairs. What a run hands to the next includes which step of
/// the pair is due.
#[test]
fn a_run_resumes_inside_a_pair_of_steps_off_the_trapezoid() {
    let (_corner, line) = module("va_corner", "p, n", CORNER, "");
    let deck = corner_deck(&line);
    let (stop, step) = (3.0e-6, 5.0e-9);
    let result = run(&deck, stop, step, None);
    let taken = rules(&result, corner_charge);
    let gear: Vec<usize> = (2..result.time.len())
        .filter(|&n| taken[n - 2] == Rule::Gear)
        .collect();
    let mean: Vec<usize> = (2..result.time.len())
        .filter(|&n| taken[n - 2] == Rule::Mean)
        .collect();
    assert_eq!(mean, gear.iter().map(|n| n + 1).collect::<Vec<_>>());
    assert_eq!(gear.len(), 6);
    let first = gear[0];
    let splits = [first - 1, first, first + 1].map(|n| result.time[n]);
    let (_, captured) = Engine::new(SimulationConfig::default())
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &Netlist::parse(&deck).expect("the deck parses"),
            stop,
            step,
            TransientStartupMode::OperatingPoint,
            &splits,
            &NoAbort,
        )
        .expect("the deck runs");
    let due: Vec<bool> = std::iter::zip(&captured, ["gear", "mean", "trapezoid"])
        .map(|(captured, due)| {
            let text = captured.checkpoint.to_text();
            text.contains(&format!("accepted_integration_trapezoid_step {due}\n"))
        })
        .collect();
    assert_eq!(due, [true; 3]);
    for split in splits {
        assert_scheduled_deck_resumes_exactly(
            &format!("split at {split:e}"),
            &deck,
            stop,
            split,
            step,
            SimulationConfig::default(),
        );
    }
}
