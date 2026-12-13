//! Digital activity the analog side cannot see costs it nothing.
//!
//! An activation of a design's processes that changes nothing a converter, a
//! D/A bridge or an analog block reads runs inside the analog step that
//! contains it. The stepper lands only on the activations it can see: a
//! converted output that moves, a process that reads the analog solution.

use super::veriloga_source_fixture::Fixture;
use rspice_core::engine::TransientResult;
use rspice_core::xspice::DigitalState;
use rspice_core::{Engine, Netlist};

/// A 1 MHz clock and a 16-bit counter, one bit of it on the output port.
const COUNTER: &str = "`timescale 1ns/1ps\n\
                       module cnt16(q);\n\
                       \x20 output q; reg clk; reg [15:0] cnt;\n\
                       \x20 parameter integer BIT = 0;\n\
                       \x20 assign q = cnt[BIT];\n\
                       \x20 initial begin clk = 0; cnt = 0; end\n\
                       \x20 always #500 clk = ~clk;\n\
                       \x20 always @(posedge clk) cnt <= cnt + 1;\n\
                       endmodule\n";

/// The same port held low, with no clock behind it.
const HELD_LOW: &str = "`timescale 1ns/1ps\n\
                        module cnt16(q);\n\
                        \x20 output q; reg q;\n\
                        \x20 parameter integer BIT = 0;\n\
                        \x20 initial q = 0;\n\
                        endmodule\n";

/// The counter's output into an RC, over `stop` seconds.
fn counter_run(source: &str, bit: u32, stop: f64) -> TransientResult {
    let fixture = Fixture::new("unseen_activity");
    let path = fixture.write("cnt16.v", source);
    let deck = format!(
        "* a counter bit into an RC\n\
         .hdl \"{}\"\n\
         .param vcc=1.8\n\
         xc q cnt16 BIT={bit}\n\
         r1 q f 10k\n\
         c1 f 0 1n\n\
         .tran 1u {stop:e}\n\
         .end\n",
        path.display().to_string().replace('\\', "/")
    );
    let netlist = Netlist::parse(&deck).unwrap_or_else(|error| panic!("{error}\n{deck}"));
    Engine::default()
        .run_tran(&netlist, stop, 1e-6)
        .unwrap_or_else(|error| panic!("the run completes: {error}"))
}

/// The instants `node`'s trace changes state after the start.
fn edges(result: &TransientResult, node: &str) -> Vec<f64> {
    let trace = result
        .digital_traces
        .iter()
        .find(|trace| trace.node_name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("no trace of {node}"));
    let mut edges = Vec::new();
    let mut last: Option<DigitalState> = None;
    for point in &trace.points {
        let state = point.value.state;
        if last.is_some_and(|last| last != state) && point.time > 0.0 {
            edges.push(point.time);
        }
        last = Some(state);
    }
    edges
}

/// Bit 15 of the counter never moves in 200 µs, so the four hundred clock
/// activations under it are nothing the converter reads: the run takes the
/// points a port held low takes, and the same voltages at them.
#[test]
fn a_counter_whose_output_never_moves_costs_the_analog_side_nothing() {
    let counting = counter_run(COUNTER, 15, 200e-6);
    let held = counter_run(HELD_LOW, 15, 200e-6);
    assert!(edges(&counting, "q").is_empty(), "bit 15 moved");
    assert_eq!(
        counting.time.len(),
        held.time.len(),
        "a counter nothing reads took {} points where a held port takes {}",
        counting.time.len(),
        held.time.len()
    );
    for (column, (counting, held)) in counting.voltages.iter().zip(&held.voltages).enumerate() {
        for (row, (a, b)) in counting.iter().zip(held).enumerate() {
            assert!(
                (a - b).abs() <= 1e-12,
                "column {column} row {row}: {a} against {b}"
            );
        }
    }
}

/// Bit 2 moves on every fourth rising clock edge. Each of its edges is still
/// an accepted point, and the clock edges between them are not: the run takes
/// fewer points than bit 0, which moves on every rising edge.
#[test]
fn a_counter_bit_that_moves_is_landed_on_at_each_edge() {
    let bit2 = counter_run(COUNTER, 2, 40e-6);
    let bit0 = counter_run(COUNTER, 0, 40e-6);
    let moved = edges(&bit2, "q");
    assert_eq!(moved.len(), 10, "bit 2's edges: {moved:?}");
    for edge in &moved {
        assert!(
            bit2.time.iter().any(|time| (time - edge).abs() <= 1e-15),
            "no accepted point at bit 2's edge {edge:e}"
        );
    }
    assert!(
        bit2.time.len() < bit0.time.len(),
        "bit 2 took {} points and bit 0 {}",
        bit2.time.len(),
        bit0.time.len()
    );
}

/// A process that samples the analog solution at each of its activations is
/// landed on at each one: the sample is the solution at the activation, not
/// at the end of a step that ran past it. The ramp crosses 0.5 V at
/// 10.25 µs, so the first activation to see it above is the one at 10.5 µs.
#[test]
fn a_process_that_samples_the_solution_reads_it_at_its_own_instant() {
    const WATCH: &str = "`include \"disciplines.vams\"\n\
                         `timescale 1ns/1ps\n\
                         module watch(a, q);\n\
                         \x20 input a; output q;\n\
                         \x20 electrical a; reg q;\n\
                         \x20 initial q = 0;\n\
                         \x20 always #500 if (!q && V(a) > 0.5) q = 1;\n\
                         endmodule\n";
    let fixture = Fixture::new("unseen_activity_watch");
    let path = fixture.write("watch.vams", WATCH);
    let deck = format!(
        "* a process watching a ramp\n\
         .hdl \"{}\"\n\
         .param vcc=1.8\n\
         v1 a 0 pwl(0 0 20.5u 1)\n\
         xw a q watch\n\
         rq q 0 10k\n\
         .tran 1u 20u\n\
         .end\n",
        path.display().to_string().replace('\\', "/")
    );
    let netlist = Netlist::parse(&deck).unwrap_or_else(|error| panic!("{error}\n{deck}"));
    let result = Engine::default()
        .run_tran(&netlist, 20e-6, 1e-6)
        .unwrap_or_else(|error| panic!("the run completes: {error}"));
    let rose = edges(&result, "q");
    assert_eq!(rose.len(), 1, "q's edges: {rose:?}");
    assert!(
        (rose[0] - 10.5e-6).abs() <= 1e-12,
        "q rose at {:e}, not at the first activation past the crossing",
        rose[0]
    );
}
