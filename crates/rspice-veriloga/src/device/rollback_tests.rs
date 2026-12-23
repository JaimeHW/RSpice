//! An image taken before a trial point returns an instance to exactly what it
//! was, whatever the trial evaluated.

use super::VerilogADevice;
use crate::vm::{IntegrationCoefficients, VmError};
use crate::{CompilerOptions, VerilogACompiler};

/// Every kind of state an evaluation touches: limiting, the integration
/// operators, the filters, delays, events, noise and arrays, beside variables
/// that are only ever assigned.
const EVERY_STATE: &str = r#"
`include "disciplines.vams"
module every_state(p, n);
  inout p, n;
  electrical p, n, x;
  real held, table[0:3], total, unread;
  integer crossings, ticks, k;
  analog begin
    @(initial_step) begin
      held = 0.0;
      crossings = 0;
      ticks = 0;
    end
    @(cross(V(p, n) - 0.5, 1)) begin
      held = V(p, n);
      crossings = crossings + 1;
    end
    @(timer(1n, 1n)) ticks = ticks + 1;
    total = 0.0;
    for (k = 0; k < 4; k = k + 1) begin
      table[k] = k * V(p, n);
      total = total + table[k];
    end
    unread = 3.0 * total;
    I(p, n) <+ 1.0e-14 * (limexp($limit(V(p, n), "pnjlim", 0.026, 0.6) / 0.026) - 1.0);
    I(p, n) <+ ddt(1.0e-12 * V(p, n) * V(p, n)) + 1.0e-6 * (held + total + crossings + ticks);
    I(p, n) <+ 1.0e3 * idt(1.0e-6 * V(p, n), 0.0) + 1.0e-6 * idtmod(1.0e9 * V(p, n), 0.0, 1.0);
    I(p, n) <+ 1.0e-3 * laplace_nd(V(p, n), {1.0}, {1.0, 1.0e-9});
    I(p, n) <+ 1.0e-3 * zi_nd(V(p, n), {1.0}, {1.0, -0.5}, 4n);
    I(p, n) <+ 1.0e-3 * absdelay(V(p, n), 0.3n);
    I(p, n) <+ 1.0e-3 * transition(crossings, 0.0, 0.2n) + 1.0e-3 * slew(V(p, n), 1.0e9, -1.0e9);
    I(p, n) <+ white_noise(1.0e-20 * (1.0 + V(p, n)), "white") + flicker_noise(1.0e-20, 1.0, "flicker");
    I(x) <+ 1.0e-3 * (V(x) - V(p, n)) + ddt(1.0e-12 * V(x));
    if (V(p, n) > 2.0) $discontinuity(0);
  end
endmodule
"#;

/// Written as a compact model is: what its contributions take is computed once
/// for all of them, in a prelude whose slots they read. A `$limit` would keep
/// it from having one.
const COMPACT_MODEL: &str = r#"
`include "disciplines.vams"
module compact_model(p, n);
  inout p, n;
  electrical p, n, x;
  parameter real is = 1.0e-14;
  parameter real cj = 1.0e-12;
  real vd, id, gain, qd, unread;
  analog begin
    vd = V(p, x);
    if (vd > 0.3) begin
      id = is * (limexp(vd / 0.026) - 1.0);
      gain = 1.0 + 0.1 * vd * vd;
    end else begin
      id = is * vd / 0.026;
      gain = exp(vd);
    end
    if (vd < 0.0)
      qd = cj * (1.0 - sqrt(1.0 - vd));
    else
      qd = cj * vd * gain;
    unread = id * gain;
    I(p, x) <+ id * gain + ddt(qd);
    I(p, n) <+ 1.0e-6 * gain * V(p, n);
    I(x, n) <+ V(x, n) * 1.0e-2 * gain;
  end
endmodule
"#;

fn instance(source: &str) -> VerilogADevice {
    let runtime = VerilogACompiler::new(CompilerOptions::default())
        .compile_runtime(source, None)
        .unwrap();
    let mut device = VerilogADevice::try_new_with_canonical_ir(
        "X1",
        runtime.model,
        &runtime.canonical_ir,
        &[1, 0],
    )
    .unwrap();
    let nodes = (2..2 + device.num_internal_nodes()).collect::<Vec<_>>();
    device.set_internal_node_indices(&nodes);
    let first_branch = 2 + nodes.len();
    device
        .try_set_branch_current_indices(
            &(first_branch..first_branch + device.num_branch_unknowns()).collect::<Vec<_>>(),
        )
        .unwrap();
    device
}

/// Everything `device` holds that outlives an evaluation.
fn state(device: &VerilogADevice) -> String {
    let mut context = device.context.clone();
    context.variables = context.variables.to_vec().into();
    format!(
        "{context:#?} {:?} {:?} {:?} {:?} {:?} {:?}",
        device.program_active,
        device.branch_active,
        device.prev_discontinuity,
        device.dynamic_charge_third_back,
        device.ddt_intervals,
        device.noise_mode,
    )
}

fn set_point(device: &mut VerilogADevice, analysis: u8, time: f64, step: f64) {
    device.try_set_analysis_step(time == 0.0, false).unwrap();
    device.try_set_analysis_type(analysis).unwrap();
    device.try_set_time(time).unwrap();
    device.try_set_timestep(step).unwrap();
    device
        .try_set_integration_coefficients(IntegrationCoefficients::backward_euler(step).unwrap())
        .unwrap();
}

/// The bits of what one stamp adds to the matrix and to the sources.
fn stamp(device: &mut VerilogADevice, voltage: f64) -> Vec<(usize, usize, u64)> {
    try_stamp(device, voltage).unwrap()
}

fn try_stamp(
    device: &mut VerilogADevice,
    voltage: f64,
) -> Result<Vec<(usize, usize, u64)>, VmError> {
    let unknowns = 1 + device.num_internal_nodes() + device.num_branch_unknowns();
    let mut solution = vec![0.5 * voltage; unknowns];
    solution[0] = voltage;
    let mut matrix = Vec::new();
    let mut sources = Vec::new();
    device.try_stamp(
        &solution,
        |row, column, value| matrix.push((row, column, value.to_bits())),
        |row, value| sources.push((row, usize::MAX, value.to_bits())),
    )?;
    matrix.extend(sources);
    Ok(matrix)
}

#[test]
fn a_rejected_trial_leaves_no_trace() {
    let refused = rejected_trials_leave_no_trace(EVERY_STATE);
    assert!(refused > 0);
    rejected_trials_leave_no_trace(COMPACT_MODEL);
}

/// Returns how many of the trials failed.
fn rejected_trials_leave_no_trace(source: &str) -> usize {
    const STEP: f64 = 0.25e-9;
    let mut device = instance(source);
    // Never sees a trial, so it is what `device` must equal.
    let mut undisturbed = instance(source);
    // One image is kept and refreshed for the whole run, as a run keeps it.
    let mut image = device.clone();
    let (mut completed, mut refused) = (0, 0);
    for point in 0..24 {
        let time = f64::from(point) * STEP;
        let step = if point == 0 { 0.0 } else { STEP };
        // Rises through the crossing, falls, and rises through it again.
        let voltage = 0.6 - 0.6 * (f64::from(point) * 0.55).cos();
        image.clone_from(&device);
        let before = state(&device);

        // Trials that go where the accepted points do not: farther in time,
        // past an event, into limiting and past the discontinuity. The
        // longest ones pass a sample of the filter and are refused half way.
        if point > 0 {
            for (reach, trial) in [(1.7, voltage + 1.9), (0.4, -3.0), (6.0, 0.55)] {
                set_point(&mut device, 2, time + (reach - 1.0) * STEP, reach * STEP);
                for iterate in [trial, 0.5 * trial] {
                    match try_stamp(&mut device, iterate) {
                        Ok(_) => completed += 1,
                        Err(_) => refused += 1,
                    }
                }
            }
            assert_ne!(
                state(&device),
                before,
                "point {point}: the trials do nothing"
            );
        } else {
            stamp(&mut device, 0.7);
        }
        std::mem::swap(&mut device, &mut image);
        assert_eq!(state(&device), before, "point {point}");

        for device in [&mut device, &mut undisturbed] {
            set_point(device, 2, time, step);
        }
        for iterate in [0.9 * voltage, voltage, voltage] {
            assert_eq!(
                stamp(&mut device, iterate),
                stamp(&mut undisturbed, iterate),
                "point {point}"
            );
        }
        device.try_advance_state().unwrap();
        undisturbed.try_advance_state().unwrap();
        assert_eq!(state(&device), state(&undisturbed), "point {point}");
    }
    assert!(completed > 100, "{completed}, {refused}");
    refused
}

/// A Jacobian query reads the evaluation that stands, without another one. An
/// instance returned to its image must still hold all of it.
#[test]
fn a_jacobian_query_after_a_rollback_reads_the_evaluation_returned_to() {
    let entries = |device: &mut VerilogADevice| {
        assert!(device.context.numerical_evaluation_valid);
        device
            .try_compute_jacobian()
            .unwrap()
            .iter()
            .map(|entry| format!("{entry:?}"))
            .collect::<Vec<_>>()
    };
    let mut device = instance(COMPACT_MODEL);
    let mut image = device.clone();
    set_point(&mut device, 2, 0.0, 0.0);
    for voltage in [0.3, 0.6] {
        stamp(&mut device, voltage);
        let expected = entries(&mut device);
        assert!(
            !device.context.prelude_slots.is_empty(),
            "the entries must read what a prelude left"
        );
        image.clone_from(&device);
        stamp(&mut device, voltage - 1.0);
        assert_ne!(entries(&mut device), expected);
        std::mem::swap(&mut device, &mut image);
        assert_eq!(entries(&mut device), expected);
        assert_eq!(entries(&mut device.clone()), expected);
    }
}

/// A noise measurement replays the instance over variables of its own, which
/// no evaluation of the solver writes.
#[test]
fn a_noise_measurement_leaves_no_trace() {
    let mut device = instance(EVERY_STATE);
    stamp(&mut device, 0.6);
    let mut image = device.clone();
    let before = state(&device);
    let sources = device.try_noise_sources(&[0.3, 0.1, 0.0, 0.0]).unwrap();
    assert!(sources.len() >= 2, "{}", sources.len());
    assert_ne!(state(&device), before);
    std::mem::swap(&mut device, &mut image);
    assert_eq!(state(&device), before);
    // The displaced instance is an image of the first again.
    image.clone_from(&device);
    assert_eq!(state(&image), before);
}
