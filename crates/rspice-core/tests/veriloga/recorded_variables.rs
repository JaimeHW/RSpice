//! The described variables a run records of each runtime Verilog-A instance.
//!
//! A run finds where each variable stands in its compiled module once, when
//! the circuit is built. These circuits hold instances whose modules differ
//! in that, or whose circuit is built again with another module.

use rspice_core::engine::TransientResult;
use rspice_core::{Engine, Netlist};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static MODEL_SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn write_model(name: &str, source: &str) -> String {
    let sequence = MODEL_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let mut path: PathBuf = std::env::temp_dir();
    path.push(format!(
        "rspice_recorded_{name}_{}_{sequence}.va",
        std::process::id()
    ));
    let mut file = std::fs::File::create(&path).expect("create model file");
    file.write_all(source.as_bytes()).expect("write model");
    path.display().to_string().replace('\\', "/")
}

/// A resistor whose array of `n` values stands before its described
/// variables: `total` is `n (n + 1) / 2` times the voltage, and `itot`, the
/// current, scales with multiplicity.
const SIZED: &str = r#"`include "disciplines.vams"
module sized(a, b);
  inout a, b; electrical a, b;
  parameter integer n = 1 from [1:16];
  real weighted[0:n-1];
  integer k;
  (* desc = "Weighted sum", units = "V" *) real total;
  (* desc = "Current", units = "A", multiplicity = "multiply" *) real itot;
  analog begin
    for (k = 0; k < n; k = k + 1) weighted[k] = (k + 1) * V(a, b);
    total = 0;
    for (k = 0; k < n; k = k + 1) total = total + weighted[k];
    itot = V(a, b) / 1k;
    I(a, b) <+ itot;
  end
endmodule
"#;

fn recorded<'a>(result: &'a TransientResult, device: &str, variable: &str) -> &'a [f64] {
    let trace = result
        .device_op_traces
        .iter()
        .find(|trace| trace.device_name.eq_ignore_ascii_case(device) && trace.parameter == variable)
        .unwrap_or_else(|| panic!("{device} records {variable}"));
    assert_eq!(trace.values.len(), result.time.len(), "{device}:{variable}");
    &trace.values
}

fn voltage<'a>(result: &'a TransientResult, node: &str) -> &'a [f64] {
    let index = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("no node {node}"));
    &result.voltages[index]
}

/// `device` records `scale` times the voltage of node `in` at every point.
fn assert_follows(result: &TransientResult, device: &str, variable: &str, scale: f64) {
    let input = voltage(result, "in");
    assert!(input.iter().any(|value| *value > 0.5), "the input ramps");
    for (row, (actual, input)) in recorded(result, device, variable)
        .iter()
        .zip(input)
        .enumerate()
    {
        assert!(
            (actual - scale * input).abs() <= 1e-12 * scale.max(1.0),
            "{device}:{variable} row {row}: {actual} for {scale} x {input}"
        );
    }
}

fn tran(deck: &str) -> TransientResult {
    let netlist = Netlist::parse_validated(deck).expect("deck parses");
    Engine::default()
        .run_tran(&netlist, 1e-6, 50e-9)
        .expect("transient runs")
}

/// Each size is a compiled module of its own, with its described variables
/// in other places.
#[test]
fn instances_of_one_module_in_several_sizes_each_record_their_own_variables() {
    let model = write_model("sizes", SIZED);
    let result = tran(&format!(
        "* sizes\nV1 in 0 PWL(0 0 1u 1)\nX1 in 0 sized n=2\nX2 in 0 sized n=7\nX3 in 0 sized\n\
         .va \"{model}\" sized\n.tran 50n 1u\n.end\n"
    ));
    for (device, total) in [("X1", 3.0), ("X2", 28.0), ("X3", 1.0)] {
        assert_follows(&result, device, "total", total);
        assert_follows(&result, device, "itot", 1e-3);
    }
}

#[test]
fn instances_of_one_module_with_different_multiplicity_each_scale_their_own_current() {
    let model = write_model("multiplicity", SIZED);
    let result = tran(&format!(
        "* multiplicity\nV1 in 0 PWL(0 0 1u 1)\nX1 in 0 sized n=3 m=2\nX2 in 0 sized n=3 m=5\n\
         X3 in 0 sized n=3\n.va \"{model}\" sized\n.tran 50n 1u\n.end\n"
    ));
    for (device, multiplicity) in [("X1", 2.0), ("X2", 5.0), ("X3", 1.0)] {
        assert_follows(&result, device, "itot", multiplicity * 1e-3);
        assert_follows(&result, device, "total", 6.0);
    }
}

/// A mixed module is not a device the run reads variables of. One before a
/// purely analog instance on the deck does not move that instance's.
#[test]
fn an_analog_instance_beside_a_mixed_one_records_its_own_variables() {
    let analog = write_model("beside_mixed", SIZED);
    let mixed = write_model(
        "mixed",
        r#"`include "disciplines.vams"
module sampled(a);
  inout a; electrical a;
  reg passed;
  (* desc = "Level", units = "V" *) real total;
  initial passed = 0;
  always @(cross(V(a) - 0.5, 1)) passed = 1;
  analog begin
    total = 100 * V(a);
    I(a) <+ V(a) / 1k;
  end
endmodule
"#,
    );
    let result = tran(&format!(
        "* mixed first\nV1 in 0 PWL(0 0 1u 1)\nXM in sampled\nX1 in 0 sized n=2\nX2 in 0 sized n=7\n\
         .va \"{mixed}\" sampled\n.va \"{analog}\" sized\n.tran 50n 1u\n.end\n"
    ));
    assert_follows(&result, "X1", "total", 3.0);
    assert_follows(&result, "X2", "total", 28.0);
}

/// A resumed run builds its circuit again and goes on with the values the
/// unbroken run recorded, bit for bit.
#[test]
fn a_resumed_run_records_the_variables_of_the_unbroken_one() {
    let model = write_model(
        "resumed",
        r#"`include "disciplines.vams"
module stored(a, b);
  inout a, b; electrical a, b;
  parameter integer n = 1 from [1:16];
  real weighted[0:n-1];
  integer k;
  (* desc = "Charging current", units = "A", multiplicity = "multiply" *) real icap;
  (* desc = "Weighted sum", units = "V" *) real total;
  analog begin
    for (k = 0; k < n; k = k + 1) weighted[k] = (k + 1) * V(a, b);
    total = 0;
    for (k = 0; k < n; k = k + 1) total = total + weighted[k];
    icap = ddt(1n * V(a, b));
    I(a, b) <+ icap + V(a, b) / 1k;
  end
endmodule
"#,
    );
    let full = crate::transient_checkpoint::assert_scheduled_deck_resumes_exactly(
        "recorded variables",
        &format!(
            "* resumed\nV1 in 0 SIN(0 1 1meg)\nR1 in out 1k\nX1 out 0 stored n=2 m=3\n\
             X2 out 0 stored n=7\n.va \"{model}\" stored\n.tran 10n 2u\n.end\n"
        ),
        2e-6,
        0.7e-6,
        10e-9,
        rspice_core::engine::SimulationConfig::default(),
    );
    let out = voltage(&full, "out");
    for (device, total) in [("X1", 3.0), ("X2", 28.0)] {
        for (actual, out) in recorded(&full, device, "total").iter().zip(out) {
            assert!((actual - total * out).abs() <= 1e-12 * total);
        }
        assert!(
            recorded(&full, device, "icap")
                .iter()
                .any(|current| current.abs() > 1e-4),
            "{device} charges"
        );
    }
}

/// Verilog-A tells `gm` from `GM`: one rises with the voltage, the other
/// falls with it.
const TWO_CASES: &str = r#"`include "disciplines.vams"
module twocase(a, b);
  inout a, b; electrical a, b;
  (* desc = "Rises with the voltage" *) real gm;
  (* desc = "Falls with the voltage" *) real GM;
  analog begin
    gm = 1m * V(a, b);
    GM = 5m - 2m * V(a, b);
    I(a, b) <+ gm;
  end
endmodule
"#;

/// Each of `X1:gm` and `X1:GM` has its own values at every point: one rises
/// with the voltage of `node`, the other falls with it.
fn assert_each_keeps_its_own(result: &TransientResult, node: &str) {
    let node = voltage(result, node);
    assert!(node.len() > 5, "the run has points");
    let rising = result.try_device_op_waveform_named("x1", "gm");
    let falling = result.try_device_op_waveform_named("x1", "GM");
    let (rising, falling) = (rising.expect("records gm"), falling.expect("records GM"));
    for (row, volts) in node.iter().enumerate() {
        let (gm, other) = (rising[row], falling[row]);
        assert!((gm - 1e-3 * volts).abs() <= 1e-15, "gm row {row}: {gm:e}");
        assert!(
            (other - (5e-3 - 2e-3 * volts)).abs() <= 1e-15,
            "GM row {row}: {other:e}"
        );
    }
}

/// A parameter is read by its exact spelling, from the run and from the
/// points a compressed one keeps.
#[test]
fn variables_alike_but_for_case_are_read_by_their_exact_names() {
    let model = write_model("two_cases", TWO_CASES);
    let deck = format!(
        "* two cases\nV1 in 0 SIN(0.5 0.5 1meg)\nX1 in 0 twocase\n.va \"{model}\" twocase\n\
         .tran 50n 1u\n.end\n"
    );
    let result = tran(&deck);
    assert_each_keeps_its_own(&result, "in");
    let compressed = Engine::default()
        .run_tran_compressed_with_startup_mode_and_abort(
            &Netlist::parse_validated(&deck).expect("deck parses"),
            1e-6,
            50e-9,
            rspice_core::engine::TransientStartupMode::OperatingPoint,
            rspice_core::engine::CompressionConfig::default(),
            &rspice_core::NoAbort,
        )
        .expect("compressed transient runs");
    for parameter in ["gm", "GM"] {
        let kept = compressed
            .device_op_channel("x1", parameter)
            .and_then(|channel| channel.dense_values())
            .expect("the compressed run keeps each");
        let every = recorded(&result, "X1", parameter);
        assert_eq!(kept.first(), every.first(), "{parameter}");
        assert_eq!(kept.last(), every.last(), "{parameter}");
    }
    assert_each_keeps_its_own(&compressed.try_into_transient().expect("it expands"), "in");
}

/// A checkpoint at a step of the source keeps the row before the step, which
/// a resumed run records first: each variable with its own value.
#[test]
fn a_resumed_run_records_variables_alike_but_for_case_with_their_own_values() {
    let model = write_model("two_cases_resumed", TWO_CASES);
    let full = crate::transient_checkpoint::assert_scheduled_deck_resumes_exactly(
        "variables alike but for case",
        &format!(
            "* resumed\nV1 in 0 PULSE(0.25 1 0.5u 0 0 1u 4u)\nC1 in 0 1p\nR1 in out 1k\n\
             X1 out 0 twocase\n.va \"{model}\" twocase\n.tran 10n 1u\n.end\n"
        ),
        1e-6,
        0.5e-6,
        10e-9,
        rspice_core::engine::SimulationConfig::default(),
    );
    assert_each_keeps_its_own(&full, "out");
}
