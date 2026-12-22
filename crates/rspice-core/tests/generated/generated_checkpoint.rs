//! Transient checkpoints of generated Verilog-A models: what each stores, and
//! that a resume from it continues the same trajectory.

use std::sync::Arc;

#[cfg(feature = "veriloga-model-diode-cmc")]
use rspice_core::engine::{ConvergenceConfig, SimulationError};
use rspice_core::engine::{Engine, SimulationConfig, TransientCheckpoint};
use rspice_core::netlist::Netlist;
use rspice_core::numerics::integration::IntegrationMethod;

#[cfg(feature = "veriloga-model-diode-cmc")]
fn interpolate(time: &[f64], values: &[f64], t: f64) -> f64 {
    let idx = time.partition_point(|x| *x < t);
    if idx == 0 {
        return values[0];
    }
    if idx >= time.len() {
        return *values.last().unwrap();
    }
    let (t0, t1) = (time[idx - 1], time[idx]);
    let (v0, v1) = (values[idx - 1], values[idx]);
    if t1 == t0 {
        v0
    } else {
        v0 + (v1 - v0) * (t - t0) / (t1 - t0)
    }
}

#[cfg(feature = "veriloga-model-diode-cmc")]
fn out_index(result: &rspice_core::engine::TransientResult) -> usize {
    result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .expect("out node present")
}

#[cfg(feature = "veriloga-model-diode-cmc")]
#[test]
fn generated_veriloga_checkpoint_preserves_reactive_history_and_provenance() {
    use rspice_core::device::veriloga_builtins::builtins;

    const STEP: f64 = 250.0e-12;
    const SPLIT_INDEX: usize = 80;
    const STOP_INDEX: usize = 160;
    const SPLIT: f64 = SPLIT_INDEX as f64 * STEP;
    const STOP: f64 = STOP_INDEX as f64 * STEP;

    assert!(
        builtins::builtin_names()
            .iter()
            .any(|name| name.eq_ignore_ascii_case("DIODE_CMC")),
        "the canonical generated CMC diode must be present"
    );

    let netlist = Netlist::parse(
        "\
* generated Verilog-A checkpoint bench: junction-charge history
vin in 0 pulse(0 1 0 1n 1n 8n 20n)
r1 in out 1k
d1 out 0 dcmc
.model dcmc d level=2002
.tran 250p 40n
.end
",
    )
    .expect("generated CMC diode checkpoint deck parses");
    let engine = Engine::new(SimulationConfig {
        tolerance: 1.0e-13,
        integration_method: IntegrationMethod::BackwardEuler,
        transient_initial_timestep: Some(STEP),
        convergence_config: ConvergenceConfig::default()
            .with_voltage_tolerances(1.0e-12, 1.0e-14)
            .with_current_tolerance(1.0e-15)
            .with_residual_reltol(1.0e-12),
        locked_time_grid: Some(Arc::new(
            (0..=STOP_INDEX).map(|index| index as f64 * STEP).collect(),
        )),
        ..Default::default()
    });

    let full = engine
        .run_tran(&netlist, STOP, STEP)
        .expect("unsegmented generated CMC diode run completes");
    let full_out = out_index(&full);
    let (first, checkpoint) = engine
        .run_tran_checkpointed_with_abort(&netlist, SPLIT, STEP, &rspice_core::NoAbort)
        .expect("generated CMC diode first segment completes");
    let checkpoint = checkpoint.into_checkpoint().unwrap();

    let checkpoint_text = checkpoint.to_text();
    assert!(
        checkpoint_text.contains("generated_veriloga_states 1\n"),
        "the generated diode instance is serialized"
    );
    // The model integrates the summed charge of each of its eight equation
    // rows with a history of its own.
    assert!(
        checkpoint_text.contains("ddt_state 8\n"),
        "the accepted charge history of each of the CMC diode's equation rows is serialized"
    );
    let ddt_rows = checkpoint_text
        .lines()
        .skip_while(|line| *line != "ddt_state 8")
        .skip(1)
        .take(8)
        .map(|row| row.split_whitespace().collect::<Vec<_>>())
        .collect::<Vec<_>>();
    assert_eq!(ddt_rows.len(), 8);
    assert!(
        ddt_rows
            .iter()
            .all(|fields| fields.len() == 4 && fields[3] == "1"),
        "every row's charge history is initialized at the checkpoint: {ddt_rows:?}"
    );
    assert!(
        ddt_rows.iter().any(|fields| {
            fields[..3]
                .iter()
                .any(|value| value.parse::<f64>().is_ok_and(|value| value != 0.0))
        }),
        "the accepted diode-charge history is nonzero at the checkpoint"
    );

    let checkpoint_path = std::env::temp_dir().join(format!(
        "rspice_generated_veriloga_checkpoint_{}.ckpt",
        std::process::id()
    ));
    checkpoint
        .save(&checkpoint_path)
        .expect("generated checkpoint saves");
    let disk_checkpoint =
        TransientCheckpoint::load(&checkpoint_path).expect("generated checkpoint loads");
    let _ = std::fs::remove_file(&checkpoint_path);
    assert_eq!(
        checkpoint, disk_checkpoint,
        "generated persistent state round-trips exactly through disk"
    );

    let (memory_resume, _) = engine
        .run_tran_resume_with_abort(&netlist, &checkpoint, STOP, STEP, &rspice_core::NoAbort)
        .expect("generated checkpoint resumes from memory");
    let (disk_resume, _) = engine
        .run_tran_resume_with_abort(
            &netlist,
            &disk_checkpoint,
            STOP,
            STEP,
            &rspice_core::NoAbort,
        )
        .expect("generated checkpoint resumes from disk");
    assert_eq!(memory_resume.time, disk_resume.time);
    assert!(
        memory_resume.voltages[out_index(&memory_resume)]
            .iter()
            .zip(&disk_resume.voltages[out_index(&disk_resume)])
            .all(|(memory, disk)| memory.to_bits() == disk.to_bits()),
        "disk and in-memory generated-state resumes are bit-identical"
    );

    let resumed_out = out_index(&memory_resume);
    let mut worst = 0.0_f64;
    for sample in 1..=20 {
        let time = SPLIT + sample as f64 * 1.0e-9;
        let expected = interpolate(&full.time, &full.voltages[full_out], time);
        let actual = interpolate(
            &memory_resume.time,
            &memory_resume.voltages[resumed_out],
            time,
        );
        worst = worst.max((expected - actual).abs());
    }
    assert!(
        worst < 1.0e-12,
        "generated checkpoint continuation tracks the unsegmented trajectory (worst |delta|={worst})"
    );
    assert_eq!(
        first.voltages[out_index(&first)]
            .last()
            .expect("first segment has a seam sample")
            .to_bits(),
        memory_resume.voltages[resumed_out][0].to_bits(),
        "generated checkpoint carries the seam solution bit-exactly"
    );

    let generated_header = checkpoint_text
        .lines()
        .find(|line| line.starts_with("generated_veriloga_state "))
        .expect("checkpoint contains generated instance provenance");
    let identity = generated_header
        .split_whitespace()
        .nth(5)
        .expect("generated checkpoint header contains a model identity");
    assert_ne!(identity, "0".repeat(64));
    let wrong_identity_text = checkpoint_text.replacen(
        generated_header,
        &generated_header.replacen(identity, &"0".repeat(64), 1),
        1,
    );
    let wrong_identity = TransientCheckpoint::from_text(&wrong_identity_text)
        .expect("syntactically valid checkpoint with stale model identity parses");
    let identity_error = engine
        .run_tran_resume_with_abort(&netlist, &wrong_identity, STOP, STEP, &rspice_core::NoAbort)
        .expect_err("checkpoint state from a different generated artifact must be refused");
    assert!(
        identity_error.to_string().contains("model identity"),
        "identity refusal identifies generated-model provenance: {identity_error}"
    );
}

/// The generated route's sub-floor refusal, seen from a deck.
///
/// `runtime_veriloga_refuses_a_locked_step_below_the_integration_floor` pins
/// the runtime-`.va` twin of this, and until now that was the only pin above
/// the runtime crate's own unit test. Both refusals exist for the same reason:
/// at picosecond times the solver hard minimum is `1e-11 * max_step`, so
/// `1e-23 s` here, and a locked grid may legitimately prescribe a `1e-21 s`
/// step the companion rule cannot build `1/dt` from. Answering that with
/// inactive coefficients would evaluate the model with no `ddt` term at all --
/// DIODE_CMC integrates a charge on each equation row, so what would come back is
/// a charge-storing junction behaving as a resistor: converged, plausible and
/// wrong.
///
/// Gated on the single model it needs rather than on `veriloga-builtins`, so
/// running it compiles one generated device instead of all of them.
#[cfg(feature = "veriloga-model-diode-cmc")]
#[test]
fn generated_veriloga_refuses_a_locked_step_below_the_integration_floor() {
    const MAX_STEP: f64 = 1.0e-12;
    const STOP: f64 = 3.0e-12;

    let netlist = Netlist::parse(
        "\
* generated Verilog-A under a locked grid finer than the companion rule
vin in 0 sin(0 1 1meg)
rsrc in out 1k
d1 out 0 dcmc
.model dcmc d level=2002
.tran 1p 3p
.end
",
    )
    .expect("generated CMC diode sub-floor deck parses");

    // One ulp-scale gap past a grid point: the ulp at 1e-12 is about 2e-28, so
    // `crowded` is a distinct representable time and the engine really does
    // ask for the interval between them.
    let crowded = 1.0e-12 + 1.0e-21;
    let sub_floor_dt = crowded - 1.0e-12;
    assert!(
        sub_floor_dt > 0.0 && sub_floor_dt < 1.0e-20,
        "the premise: the grid prescribes a positive interval below the floor, \
         got {sub_floor_dt:e}"
    );

    let error = Engine::new(SimulationConfig {
        locked_time_grid: Some(Arc::new(vec![1.0e-12, crowded, 2.0e-12, 3.0e-12])),
        ..Default::default()
    })
    .run_tran(&netlist, STOP, MAX_STEP)
    .expect_err("a step the companion rule cannot integrate must be refused, not solved");

    assert!(
        matches!(error, SimulationError::Circuit(_)),
        "the refusal is a circuit-preparation failure: {error:?}"
    );
    let text = error.to_string();
    assert!(
        text.contains("Verilog-A generated devices cannot advance")
            && text.contains(&format!("{sub_floor_dt:.16e}"))
            && text.contains(&format!("needs at least {:.16e}s", 1.0e-20)),
        "the refusal must name the timestep ({sub_floor_dt:.16e}) and the floor, got: {text}"
    );
}

#[cfg(feature = "veriloga-model-vbic13")]
#[test]
fn generated_vbic_initial_step_state_is_accepted_at_origin_and_survives_resume() {
    const STEP: f64 = 1.0e-12;
    const SPLIT: f64 = 2.0e-12;
    const STOP: f64 = 4.0e-12;
    let netlist = Netlist::parse(
        "\
* generated VBIC origin-state checkpoint bench
vcc c 0 1
vb b 0 0.65
q1 c b 0 qmod
.model qmod npn (level=11 is=1e-16 ibei=1e-18 ibci=1e-18 rcx=1)
.tran 1p 4p
.end
",
    )
    .expect("generated VBIC origin-state deck parses");
    let engine = Engine::new(SimulationConfig {
        spice_dialect: rspice_core::engine::SpiceDialect::Xyce,
        integration_method: IntegrationMethod::BackwardEuler,
        transient_initial_timestep: Some(STEP),
        locked_time_grid: Some(Arc::new((0..=4).map(|index| index as f64 * STEP).collect())),
        ..Default::default()
    });

    engine
        .run_tran(&netlist, STOP, STEP)
        .expect("uninterrupted generated VBIC run completes");
    let (_, checkpoint) = engine
        .run_tran_checkpointed_with_abort(&netlist, SPLIT, STEP, &rspice_core::NoAbort)
        .expect("generated VBIC first segment completes");
    let checkpoint = checkpoint.into_checkpoint().unwrap();
    let checkpoint_text = checkpoint.to_text();
    let mut lines = checkpoint_text.lines();
    let event_header = lines
        .find(|line| line.starts_with("event_state "))
        .expect("format-26 checkpoint contains generated event state");
    assert_eq!(event_header, "event_state 20");
    let accepted_event_state = lines
        .by_ref()
        .take(20)
        .map(|line| line.parse::<f64>().expect("numeric VBIC event state"))
        .collect::<Vec<_>>();
    assert_eq!(accepted_event_state.len(), 20);
    assert!(
        accepted_event_state.iter().any(|value| *value != 0.0),
        "VBIC initial_step assignments must be accepted at t=0 before the first positive step"
    );

    let rewrite_first_event_value = |replacement: &str| {
        let mut rewritten = String::with_capacity(checkpoint_text.len());
        let mut replace_next = false;
        for line in checkpoint_text.lines() {
            rewritten.push_str(if replace_next { replacement } else { line });
            rewritten.push('\n');
            replace_next = line == "event_state 20";
        }
        rewritten
    };
    let nan_error = TransientCheckpoint::from_text(&rewrite_first_event_value("NaN"))
        .expect_err("format-26 generated event state must reject NaN");
    assert!(
        nan_error.contains("NaN event state"),
        "NaN rejection identifies generated event state: {nan_error}"
    );
    TransientCheckpoint::from_text(&rewrite_first_event_value("inf"))
        .expect("format-26 event state permits infinity like runtime Verilog-A");

    let serialized = TransientCheckpoint::from_text(&checkpoint_text)
        .expect("format-26 VBIC checkpoint round-trips");
    let (_, resumed_checkpoint) = engine
        .run_tran_resume_with_abort(&netlist, &serialized, STOP, STEP, &rspice_core::NoAbort)
        .unwrap_or_else(|error| {
            panic!(
                "generated VBIC resumes with accepted origin event state {accepted_event_state:?}: {error}"
            )
        });
    let resumed_text = resumed_checkpoint.into_checkpoint().unwrap().to_text();
    let mut resumed_lines = resumed_text.lines();
    assert_eq!(
        resumed_lines.find(|line| line.starts_with("event_state ")),
        Some("event_state 20")
    );
    let resumed_event_state = resumed_lines
        .take(20)
        .map(|line| {
            line.parse::<f64>()
                .expect("numeric resumed VBIC event state")
        })
        .collect::<Vec<_>>();
    assert_eq!(
        resumed_event_state, accepted_event_state,
        "resume must preserve accepted initial_step variables exactly"
    );
}
