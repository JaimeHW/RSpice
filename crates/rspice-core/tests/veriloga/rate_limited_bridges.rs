//! `bidi_bridge`s between resistors and Verilog gates. The solver tries such a
//! circuit together with the Verilog design, on another path than one without
//! Verilog, and has to find the window of the bridges' limited current there
//! too.

use crate::rate_limited::{StopAfter, adder_bit, adder_corners, assert_no_zigzag, step_bound};
use crate::veriloga_source_fixture::Fixture;
use rspice_core::engine::Engine;
use rspice_core::netlist::Netlist;

#[test]
fn verilog_gates_that_drive_resistors_take_the_steps_their_ramps_need() {
    let files = Fixture::new("nand");
    let path = files.write(
        "nand.v",
        "`timescale 1ns/1ps\nmodule nand_gate(a, b, y);\n input a, b; output y;\n \
         assign #4.8 y = ~(a & b);\nendmodule\n",
    );
    let deck = adder_bit("xg d1 d2 dq nand_gate")
        + &format!(
            ".hdl \"{}\"\n.end\n",
            path.display().to_string().replace('\\', "/")
        );
    let netlist = Netlist::parse(&deck).expect("the deck parses");
    let (stop, ceiling) = (45e-9, 45e-9 / 1024.0);
    let engine = Engine::default();
    let result = engine
        .run_tran_with_abort(&netlist, stop, ceiling, &StopAfter::new(100_000))
        .expect("the run ends");
    let steps = result.time.len() - 1 + engine.convergence_quality().timestep_reductions;
    let bound = step_bound(stop, ceiling, adder_corners(&result, stop), 1e-18);
    assert!(steps <= bound, "{steps} steps, {bound} at most");
    assert_no_zigzag(&result);
}
