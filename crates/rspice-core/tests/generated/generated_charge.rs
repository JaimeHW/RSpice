//! The charge a generated Verilog-A model keeps from one accepted step to the
//! next is the one the step's balance was solved with.

use std::sync::Arc;

use rspice_core::engine::{
    Engine, SimulationConfig, TransientCheckpoint, TransientCheckpointEncoding, TransientResult,
    TransientStartupMode,
};
use rspice_core::netlist::Netlist;

const STOP: f64 = 50.0e-6;
const STEP: f64 = 5.0e-9;

/// A junction holds a node with a 1 fF capacitor alone, from 0 V down to
/// -0.6 V and back every microsecond.
fn floating_junction(reltol: f64) -> Netlist {
    Netlist::parse(&format!(
        "floating junction\nvin in 0 sin(-1 1 1meg 0 0 90)\nc1 in x 1f\nxd x 0 juncap200\n\
         .options reltol={reltol:e}\n.end\n"
    ))
    .expect("the deck parses")
}

fn engine(grid: Option<&[f64]>) -> Engine {
    Engine::new(SimulationConfig {
        locked_time_grid: grid.map(|grid| Arc::new(grid.to_vec())),
        ..SimulationConfig::default()
    })
}

fn junction_voltage(result: &TransientResult) -> &[f64] {
    let index = result
        .node_names
        .iter()
        .position(|node| node.eq_ignore_ascii_case("x"))
        .expect("the junction's node is there");
    &result.voltages[index]
}

/// A step's balance adds no charge to the node, so its voltage misses that
/// of the same steps solved to rounding by what the last tangent leaves of
/// the junction's charge, `C'/2C` of the last Newton step squared, after any
/// number of steps. The junction's capacitance goes as `(1 - v/VBI)^-P` with
/// VBI 1 V and P 0.5, so `C'/C` is at most 0.5/V at 0 V and below; the
/// capacitor beside it takes from that. Newton stops at steps below RELTOL
/// of the voltage and VNTOL.
///
/// Before the model kept the charge its balance was solved with, fifty
/// periods took the node 1.6e-5 V away.
#[test]
fn a_generated_junctions_charge_is_kept_over_many_periods() {
    let own = floating_junction(1.0e-3);
    let grid = engine(None)
        .run_tran(&own, STOP, STEP)
        .expect("the deck runs")
        .time;
    let run = |netlist: &Netlist| {
        engine(Some(&grid))
            .run_tran(netlist, STOP, STEP)
            .expect("the deck runs on its own grid")
    };
    let (ours, solved) = (run(&own), run(&floating_junction(1.0e-9)));
    let (ours, solved) = (junction_voltage(&ours), junction_voltage(&solved));
    let largest = solved.iter().fold(0.0, |most, v| f64::max(most, v.abs()));
    let last_step = 1.0e-3 * largest + 1.0e-6;
    let bound = 0.5 * 0.5 * last_step * last_step;
    let miss = std::iter::zip(ours, solved).fold(0.0, |most, (a, b)| f64::max(most, (a - b).abs()));
    assert!(miss <= bound, "{miss:e} V off, not {bound:e}");
}

/// The charge kept is all a resumed run needs of the solve that gave it.
#[test]
fn a_generated_junctions_charge_resumes_exactly() {
    let netlist = floating_junction(1.0e-3);
    let (full, scheduled) = engine(None)
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            &netlist,
            4.0e-6,
            STEP,
            TransientStartupMode::OperatingPoint,
            &[1.7e-6],
            &rspice_core::NoAbort,
        )
        .expect("the deck runs");
    let stored = scheduled[0]
        .checkpoint
        .to_bytes(TransientCheckpointEncoding::Packed)
        .expect("the checkpoint is stored");
    let checkpoint = TransientCheckpoint::from_bytes(&stored).expect("the checkpoint is read");
    let (resumed, _) = engine(None)
        .run_tran_resume_with_abort(&netlist, &checkpoint, 4.0e-6, STEP, &rspice_core::NoAbort)
        .expect("the run resumes");
    let bits = |values: &[f64]| {
        values
            .iter()
            .map(|value| value.to_bits())
            .collect::<Vec<_>>()
    };
    let seam = full.time.len() - resumed.time.len();
    assert_eq!(bits(&resumed.time), bits(&full.time[seam..]));
    assert_eq!(
        bits(junction_voltage(&resumed)),
        bits(&junction_voltage(&full)[seam..])
    );
}
