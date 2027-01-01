//! End-to-end Verilog-A device regression pins.
//!
//! Compiles small Verilog-A models through the full netlist -> engine path
//! and checks DC and transient results against closed-form solutions. These
//! pin the companion-form stamping (G into both KCL rows, Ieq on the RHS)
//! and the backward-Euler ddt() state pipeline.
#![cfg(feature = "veriloga")]

#[path = "common/model_outcome.rs"]
mod model_outcome;

use model_outcome::RunWithOutcome;
use rspice_core::NoAbort;
use rspice_core::engine::TransientCheckpoint;
#[cfg(not(feature = "veriloga-native"))]
use rspice_core::register_precompiled_veriloga_model;
#[cfg(feature = "veriloga-native")]
use rspice_core::register_precompiled_veriloga_runtime_with_dependencies;
use rspice_core::{Engine, Netlist, SimulationConfig};
#[cfg(feature = "veriloga-native")]
use rspice_veriloga::canonical_ir::{CanonicalIrArtifact, HirExprKind};
use rspice_veriloga::codegen::{BytecodeProgram, Instruction};
use rspice_veriloga::{CompilerOptions, VerilogACompiler};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

fn write_model(name: &str, source: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!("rspice_test_{}_{}.va", name, std::process::id()));
    let mut file = std::fs::File::create(&path).expect("create model file");
    file.write_all(source.as_bytes()).expect("write model");
    path
}

/// Netlist-safe path text (the deck parser treats backslashes as escapes)
fn deck_path(path: &std::path::Path) -> String {
    path.display().to_string().replace('\\', "/")
}

static WARNINGS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

struct WarningCapture;

impl log::Log for WarningCapture {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Warn
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            WARNINGS
                .lock()
                .expect("warning capture")
                .push(record.args().to_string());
        }
    }

    fn flush(&self) {}
}

/// The warnings logged so far that mention `needle` (tests run in parallel,
/// so each names something only it uses).
fn warnings_mentioning(needle: &str) -> Vec<String> {
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        log::set_logger(&WarningCapture).expect("the warning capture installs");
        log::set_max_level(log::LevelFilter::Warn);
    });
    WARNINGS
        .lock()
        .expect("warning capture")
        .iter()
        .filter(|warning| warning.contains(needle))
        .cloned()
        .collect()
}

#[cfg(all(
    feature = "veriloga-native",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn canonical_artifact_with_unsupported_root(
    compiler: &VerilogACompiler,
    source: &str,
) -> CanonicalIrArtifact {
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let metadata = artifact.metadata.clone();
    let mut hir = artifact.hir.clone();
    let mut mir = artifact.mir.clone();
    let hir_root = usize::from(hir.contributions[0].expression.id);
    let mir_root = usize::from(mir.equations[0].expression.id);
    let unsupported = HirExprKind::StringLiteral {
        value: "unsupported-native-expression".into(),
    };
    hir.expressions[hir_root].kind = unsupported.clone();
    // Native lowering rebuilds the CFG from the structured analog body.
    // Poison that authoritative expression as well as the equation views.
    let rspice_veriloga::canonical_ir::hir::HirRegion::Contribution(contribution) =
        &mut hir.body[0]
    else {
        panic!("fixture has one structured contribution");
    };
    hir.expressions[usize::from(contribution.expression.id)].kind = unsupported.clone();
    contribution.expression.kind = "string".into();
    mir.expressions[mir_root].kind = unsupported;
    hir.contributions[0].expression.kind = "string".into();
    mir.equations[0].expression.kind = "string".into();
    CanonicalIrArtifact::from_parts(metadata, hir, mir)
        .expect("synthetic canonical artifact has refreshed digests")
}

fn node_series<'a>(names: &[String], voltages: &'a [Vec<f64>], want: &str) -> &'a [f64] {
    let idx = names
        .iter()
        .position(|n| n.eq_ignore_ascii_case(want))
        .unwrap_or_else(|| panic!("node {want} not found in {names:?}"));
    &voltages[idx]
}

#[test]
fn timer_occurrences_survive_restart_before_and_after_the_edge() {
    let model = write_model(
        "timer_occurrences",
        r#"
module timer_occurrences(y, z, p);
    inout y, z, p; electrical y, z, p;
    integer a,b,c;
    analog begin
        @(initial_step("tran")) begin a=0; b=0; c=0; end
        @(timer(2n,0,20p)) a=a+1;
        @(timer(2n,-1n)) b=b+1;
        @(timer(2n,1n,20p)) c=c+1;
        V(y)<+a; V(z)<+b; V(p)<+c;
    end
endmodule
"#,
    );
    let deck = format!(
        "* timers\nX1 y z p timer_occurrences\n.va \"{}\" timer_occurrences\n.end\n",
        deck_path(&model),
    );
    let netlist = Netlist::parse(&deck).unwrap();
    let engine = Engine::default();
    for split in [1.97e-9, 1.99e-9, 2.01e-9] {
        let (_, checkpoint) = engine
            .run_tran_checkpointed_with_abort(&netlist, split, 5e-12, &NoAbort)
            .unwrap();
        let checkpoint = checkpoint.into_checkpoint().unwrap();
        let checkpoint = TransientCheckpoint::from_text(&checkpoint.to_text()).unwrap();
        let (result, _) = engine
            .run_tran_resume_with_abort(&netlist, &checkpoint, 3.5e-9, 5e-12, &NoAbort)
            .unwrap();
        for (node, expected) in [("y", 1.0), ("z", 1.0), ("p", 2.0)] {
            let output = node_series(&result.node_names, &result.voltages, node);
            assert!(
                (output.last().unwrap() - expected).abs() < 1e-9,
                "{node} at split {split}"
            );
        }
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn last_crossing_agrees_with_cross_on_a_touch_and_a_rising_edge() {
    let model = write_model(
        "touch_and_cross",
        r#"
module touch_and_cross(a, y, z);
    inout a, y, z; electrical a, y, z;
    integer n=0;
    real t;
    analog begin
        @(cross(V(a),1)) n=n+1;
        t=last_crossing(V(a),1);
        V(y)<+ t<0 ? -1 : 1e9*t;
        V(z)<+n;
    end
endmodule
"#,
    );
    for (end, time, count) in [(-1, -1.0, 0.0), (1, 2.0, 1.0)] {
        let deck = format!(
            "* crossing\nX1 a y z touch_and_cross\n.va \"{}\" touch_and_cross\n\
             Va a 0 PWL(0 -1 2n 0 4n {end})\n.end\n",
            deck_path(&model),
        );
        let netlist = Netlist::parse(&deck).unwrap();
        let result = Engine::default().run_tran(&netlist, 4e-9, 0.1e-9).unwrap();
        for (node, expected) in [("y", time), ("z", count)] {
            let output = node_series(&result.node_names, &result.voltages, node);
            assert!(
                (output.last().unwrap() - expected).abs() < 1e-9,
                "{node} for end {end}"
            );
        }
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn idtmod_checkpoint_retains_the_integral_when_the_modulus_changes() {
    let model = write_model(
        "circular_checkpoint",
        r#"
module circular_checkpoint(p, n);
    inout p, n; electrical p, n;
    analog V(p,n) <+ idtmod(0.0, 5.0, $abstime < 1.0e-6 ? 2.0 : 3.0);
endmodule
"#,
    );
    let deck = format!(
        "* circular history across a checkpoint\nX1 out 0 circular_checkpoint\n.va \"{}\" circular_checkpoint\n.end\n",
        deck_path(&model),
    );
    let netlist = Netlist::parse(&deck).unwrap();
    let engine = Engine::default();
    let continuous = engine.run_tran(&netlist, 1.5e-6, 1.0e-8).unwrap();
    let (first, checkpoint) = engine
        .run_tran_checkpointed_with_abort(&netlist, 0.75e-6, 1.0e-8, &rspice_core::NoAbort)
        .unwrap();
    let checkpoint = checkpoint.into_checkpoint().unwrap();
    let checkpoint = TransientCheckpoint::from_text(&checkpoint.to_text()).unwrap();
    let (resumed, _) = engine
        .run_tran_resume_with_abort(&netlist, &checkpoint, 1.5e-6, 1.0e-8, &rspice_core::NoAbort)
        .unwrap();
    assert_eq!(
        node_series(&first.node_names, &first.voltages, "out")
            .last()
            .unwrap()
            .to_bits(),
        node_series(&resumed.node_names, &resumed.voltages, "out")[0].to_bits(),
    );
    for result in [&continuous, &resumed] {
        let output = node_series(&result.node_names, &result.voltages, "out");
        for (&time, &voltage) in result.time.iter().zip(output) {
            let expected = if time < 1.0e-6 { 1.0 } else { 2.0 };
            assert!(
                (voltage - expected).abs() < 1.0e-12,
                "t={time}, V={voltage}"
            );
        }
        assert!((output.last().unwrap() - 2.0).abs() < 1.0e-12);
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn model_nodeset_cannot_replace_a_failed_transient_equilibrium() {
    let model = write_model(
        "nodeset_without_equilibrium",
        r#"
module nodeset_without_equilibrium(out);
    inout out; electrical out;
    analog begin
        if (analysis("nodeset")) V(out)<+1;
        else I(out)<+V(out)*V(out)+1;
        I(out)<+ddt(V(out));
    end
endmodule
"#,
    );
    let deck = format!(
        "* no real equilibrium exists\nX1 out nodeset_without_equilibrium\n.va \"{}\" nodeset_without_equilibrium\n.end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).unwrap();
    // The temporary model-defined nodeset is solvable. The subsequent
    // equilibrium requires V(out)^2 + 1 = 0, which has no real solution.
    // A capacitor can still advance from the invalid seed, hiding a startup
    // failure behind a plausible-looking transient waveform.
    let error = Engine::default()
        .run_tran(&netlist, 1e-5, 1e-6)
        .expect_err("an unconverged nodeset must not become t=0");
    match error {
        rspice_core::SimulationError::ConvergenceFailed(_) => {}
        rspice_core::SimulationError::Circuit(detail) => {
            // Exhausted startup recovery reports the failed DC equilibrium.
            assert!(
                detail.starts_with(
                    "The transient analysis has no starting point, because its DC operating \
                     point failed. Convergence failed"
                ),
                "unexpected startup refusal: {detail}"
            );
        }
        other => panic!("unexpected startup refusal: {other}"),
    }

    // Explicit initial conditions still provide a valid non-equilibrium
    // startup, either as hard t=0 clamps or with the operating point skipped.
    let netlist = Netlist::parse(&deck.replace(".end\n", ".ic V(out)=1\n.end\n")).unwrap();
    for startup in [
        rspice_core::engine::TransientStartupMode::OperatingPoint,
        rspice_core::engine::TransientStartupMode::Uic,
    ] {
        let result = Engine::default()
            .run_tran_with_startup_mode_and_abort(&netlist, 1e-5, 1e-6, startup, &NoAbort)
            .unwrap();
        let output = node_series(&result.node_names, &result.voltages, "out");
        assert!((output[0] - 1.0).abs() < 1e-10, "{startup:?}");
        for (&time, &voltage) in result.time.iter().zip(output) {
            let expected = (std::f64::consts::FRAC_PI_4 - time).tan();
            assert!(
                (voltage - expected).abs() < 1e-6,
                "{startup:?}, t={time}: {voltage}"
            );
        }
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn continuous_delay_corners_preserve_the_charge_delivered_to_an_rc_load() {
    // The RC impulse response is exp(-t/tau)/tau. The triangular pulse
    // is the convolution of two 5 ps rectangles divided by their width.
    let expected = (-0.565_f64).exp() * (-0.005_f64).exp_m1().powi(2) / 0.005;
    let check = |drive: &str| {
        for method in ["trap", "gear"] {
            for (ceiling, tolerance) in [(1e-9, 0.01), (2e-12, 0.003)] {
                let deck = Netlist::parse(&format!(
                    "* delayed triangle\n{drive}\nR1 q out 1k\nC1 out 0 1p\n\
                     .options method={method}\n.tran 1n 2n 0 {ceiling:e}\n.end"
                ))
                .unwrap();
                let result = Engine::default().run_tran(&deck, 2e-9, ceiling).unwrap();
                let input = result.try_voltage_waveform_named("q").unwrap();
                let output = result.try_voltage_waveform_named("out").unwrap();
                let actual = *output.last().unwrap();
                let mut charge = 0.0;
                for n in 1..input.len() {
                    let dt = result.time[n] - result.time[n - 1];
                    charge +=
                        0.5 * dt * (input[n - 1] + input[n] - output[n - 1] - output[n]) / 1000.0;
                }
                let trace = format!("{method} {ceiling:e} {drive}: {actual:e} V, {charge:e} C");
                assert!((actual / expected - 1.0).abs() < tolerance, "{trace}");
                assert!((charge / (1e-12 * actual) - 1.0).abs() < 0.01, "{trace}");
            }
        }
    };
    check("Vq q 0 PWL(0 0 1.425n 0 1.430n 1 1.435n 0 2n 0)");
    for (name, input) in [("rc_delay", "V(p)"), ("rc_guarded", "V(en)>0.5 ? V(p) : 0")] {
        let model = write_model(
            name,
            &format!(
                "module {name}(q,p,en); inout q,p,en; electrical q,p,en;\n\
             analog V(q) <+ absdelay({input},300p); endmodule\n"
            ),
        );
        check(&format!(
            ".va \"{}\" {name}\nX1 q p en {name}\nVen en 0 1\n\
             Vp p 0 PWL(0 0 1.125n 0 1.130n 1 1.135n 0 2n 0)",
            deck_path(&model)
        ));
        let _ = std::fs::remove_file(model);
    }
}

/// DC voltage divider: native 1k on top, Verilog-A 2k resistor on the
/// bottom. v(out) = 1 V * 2/(1+2) = 2/3 V.
#[test]
fn veriloga_resistor_divider_dc() {
    let model = write_model(
        "res",
        r#"
`include "disciplines.vams"
module va_res(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 1.0 from (0:inf);
    analog I(p, n) <+ V(p, n) / r;
endmodule
"#,
    );

    let deck = format!(
        "* veriloga divider\n\
         V1 in 0 1.0\n\
         R1 in out 1k\n\
         XR2 out 0 va_res r=2k\n\
         .va \"{}\" va_res\n\
         .end\n",
        deck_path(&model)
    );

    let netlist = Netlist::parse(&deck).expect("parse");
    let result = Engine::default()
        .run_tran(&netlist, 1e-4, 1e-5)
        .expect("transient run");

    let out = node_series(&result.node_names, &result.voltages, "out");
    let v_final = *out.last().expect("samples");
    let expected = 2.0 / 3.0;
    assert!(
        (v_final - expected).abs() < 1e-6,
        "divider with Verilog-A resistor: got {v_final}, want {expected}"
    );

    let _ = std::fs::remove_file(model);
}

#[test]
fn veriloga_transient_step_events_mark_exact_endpoints() {
    let model = write_model(
        "step_events",
        r#"
`include "disciplines.vams"
module va_step_events(p, n);
    inout p, n;
    electrical p, n;
    real g;
    analog begin
        g = 1.0e-6;
        @(initial_step("tran")) g = 1.0e-3;
        @(final_step("tran")) g = 2.0e-3;
        I(p, n) <+ g * V(p, n);
    end
endmodule
"#,
    );

    let deck = format!(
        "* transient lifecycle events\n\
         V1 in 0 1.0\n\
         R1 in out 1k\n\
         X1 out 0 va_step_events\n\
         .va \"{}\" va_step_events\n\
         .end\n",
        deck_path(&model)
    );

    let netlist = Netlist::parse(&deck).expect("parse");
    let result = Engine::default()
        .run_tran(&netlist, 2.0e-6, 1.0e-6)
        .expect("transient run");
    let out = node_series(&result.node_names, &result.voltages, "out");

    assert!((out[0] - 0.5).abs() < 1.0e-9, "initial point: {out:?}");
    assert!(
        (out[out.len() - 1] - 1.0 / 3.0).abs() < 1.0e-9,
        "final point: {out:?}"
    );
    assert!(
        out[1..out.len() - 1]
            .iter()
            .all(|voltage| (*voltage - 1.0 / 1.001).abs() < 1.0e-9),
        "interior points must not retain a lifecycle flag: {out:?}"
    );

    let _ = std::fs::remove_file(model);
}

/// `@(final_step)` runs in the solve that lands on the stop time. A body that
/// writes a value a contribution reads steps the equations inside the last
/// interval, which is solved at order one as every other analog event body's
/// landing is; a body that only runs tasks changes nothing and the last
/// interval keeps the trapezoidal rule. An RC (tau = 10 ns) behind a 20 MHz
/// sine, against its analytic response, whose capacitor state is continuous
/// at the stop time whatever the body does there.
#[test]
fn final_step_restarts_the_stop_time_only_when_its_body_feeds_a_contribution() {
    let (r, c, f, step) = (1.0e3, 10.0e-12, 20.0e6, 1.0e-3);
    let tau = r * c;
    let w = 2.0 * std::f64::consts::PI * f;
    let wt = w * tau;
    let analytic =
        |t: f64| ((w * t).sin() - wt * (w * t).cos() + wt * (-t / tau).exp()) / (1.0 + wt * wt);
    let run = |label: &str, body: &str, tstop: f64| {
        let model = write_model(
            &format!("final_step_{label}"),
            &format!(
                "`include \"disciplines.vams\"\nmodule va_final_step(p, n);\n    inout p, n;\n    \
                 electrical p, n;\n    real i0;\n    analog begin\n        i0 = 0.0;\n        \
                 {body}\n        I(p, n) <+ i0;\n    end\nendmodule\n"
            ),
        );
        let deck = format!(
            "* final_step at the stop time\nV1 in 0 SIN(0 1 {f})\nR1 in out {r}\nC1 out 0 {c}\n\
             X1 out 0 va_final_step\n.va \"{}\" va_final_step\n.end\n",
            deck_path(&model)
        );
        let netlist = Netlist::parse(&deck).expect("parse");
        let result = Engine::default()
            .run_tran(&netlist, tstop, 1.0e-9)
            .expect("transient run");
        let _ = std::fs::remove_file(model);
        let out = node_series(&result.node_names, &result.voltages, "out").to_vec();
        (result.time, out)
    };
    for tstop in [103.0e-9, 250.0e-9] {
        let (plain_time, plain) = run("plain", "", tstop);
        let (time, out) = run(
            "tasks",
            "@(final_step(\"tran\")) $strobe(\"stop %g\", V(p, n));",
            tstop,
        );
        assert_eq!(
            (&time, &out),
            (&plain_time, &plain),
            "a final_step body that only runs tasks must leave the run untouched"
        );
        let n = time.len() - 1;
        let h = time[n] - time[n - 1];
        let error = |i: usize| out[i] - analytic(time[i]);
        // The last step's own error: the previous point's error decays by the
        // trapezoidal RC factor, and the rest is what the step added, bounded
        // by h^3/12 |v'''| with |v'''| <= w^3 A for the sine's amplitude A.
        let decay = (1.0 - h / (2.0 * tau)) / (1.0 + h / (2.0 * tau));
        let local = error(n) - decay * error(n - 1);
        let bound = h.powi(3) / 12.0 * w.powi(3) / (1.0 + wt * wt).sqrt();
        assert!(
            local.abs() <= bound,
            "tstop {tstop:e}: last-step error {local:e} exceeds the trapezoidal bound {bound:e} \
             (stop-time error {:e}, h {h:e})",
            error(n)
        );

        let (feeds_time, feeds) = run(
            "feeds",
            &format!("@(final_step(\"tran\")) i0 = {step};"),
            tstop,
        );
        let m = feeds_time.len() - 1;
        let feeds_h = feeds_time[m] - feeds_time[m - 1];
        // Backward Euler's error estimate sees the step and cuts the last
        // interval; the trapezoidal estimate of an endpoint jump would not.
        assert!(
            feeds_time.len() > time.len() && feeds_h < 0.25 * h,
            "tstop {tstop:e}: the stepped stop time must be cut: {} -> {} points, last step \
             {h:e} -> {feeds_h:e}",
            time.len(),
            feeds_time.len()
        );
        // Order one carries the step over the whole last interval, h * dI/C;
        // the trapezoidal rule would carry half of it.
        let feeds_error = |i: usize| feeds[i] - analytic(feeds_time[i]);
        let jump = feeds_error(m) - feeds_error(m - 1) / (1.0 + feeds_h / tau);
        let backward_euler = -feeds_h * step / c;
        assert!(
            (jump / backward_euler - 1.0).abs() < 0.1,
            "tstop {tstop:e}: stop-time step error {jump:e}, backward Euler {backward_euler:e}"
        );
    }
}

#[test]
fn transient_operating_point_has_ic_and_static_queries_without_reinitialization() {
    let model = write_model(
        "analysis_phase",
        r#"module analysis_phase(p,n);
inout p,n; electrical p,n; real saved, initial_g;
analog initial saved=analysis("static") && analysis("ic") && analysis("tran") ? 1e-3 : 9e-3;
analog begin
    @(initial_step("tran")) initial_g=analysis("static") && analysis("ic") ? 1e-3 : 9e-3;
    @(initial_step("ic")) initial_g=20e-3;
    I(p,n)<+(saved+initial_g+(analysis("static") ? 1e-3 : 0))*V(p,n);
end
endmodule"#,
    );
    let netlist = Netlist::parse(&format!("* transient analysis phases\nV1 in 0 1\nR1 in out 1k\nX1 out 0 analysis_phase\n.va \"{}\" analysis_phase\n.end\n", deck_path(&model))).unwrap();
    let result = Engine::default().run_tran(&netlist, 2e-6, 1e-6).unwrap();
    let out = node_series(&result.node_names, &result.voltages, "out");
    assert!((out[0] - 0.25).abs() < 1e-9, "operating point: {out:?}");
    for value in &out[1..] {
        assert!(
            (*value - 1.0 / 3.0).abs() < 1e-9,
            "transient phase or initialization lifetime: {out:?}"
        );
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn veriloga_cross_refines_the_candidate_before_accepting_event_state() {
    let model = write_model(
        "cross_refinement",
        r#"
`include "disciplines.vams"
module va_cross_refinement(input_node, output_node);
    input input_node;
    output output_node;
    electrical input_node, output_node;
    real latched;
    analog begin
        @(cross(V(input_node), +1, 1.0e-12, 1.0e-6)) latched = 1.0;
        V(output_node) <+ latched;
    end
endmodule
"#,
    );

    let deck = format!(
        "* Verilog-A cross root refinement\n\
         V1 input 0 PWL(0 -1 1u 1)\n\
         X1 input output va_cross_refinement\n\
         .va \"{}\" va_cross_refinement\n\
         .end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).expect("parse cross-refinement deck");
    let assert_event = |result: &rspice_core::engine::TransientResult, mode: &str| {
        let input = node_series(&result.node_names, &result.voltages, "input");
        let output = node_series(&result.node_names, &result.voltages, "output");
        let latched = output
            .iter()
            .position(|value| *value > 0.5)
            .unwrap_or_else(|| panic!("{mode}: cross event must latch the output"));
        // The event's point solves the left limit; the latched value is
        // solved one edge completion later.
        let event_index = latched - 1;
        let event_time = result.time[event_index];
        assert!(
            result.time[latched] - event_time <= 1.0e-12 * (1.0 + 1.0e-9),
            "{mode}: the latched value must follow the event within 1 ps"
        );
        assert!(
            input[event_index] > 0.0,
            "{mode}: the event's point must lie past the threshold: {:.16e}",
            input[event_index]
        );
        let analytic_root = 0.5e-6;

        assert!(
            event_time >= analytic_root,
            "{mode}: cross event must not be accepted before the root: {event_time:.16e}"
        );
        assert!(
            event_time - analytic_root <= 1.0e-12,
            "{mode}: cross event missed time_tol: root={analytic_root:.16e}, event={event_time:.16e}"
        );
        assert!(
            input[event_index].abs() <= 1.0e-6,
            "{mode}: cross event missed expr_tol: input={:.16e} at t={event_time:.16e}",
            input[event_index]
        );
        assert!(
            output[..=event_index]
                .iter()
                .all(|value| value.abs() < 1.0e-12),
            "{mode}: event-controlled state changed before the accepted root: {output:?}"
        );
        latched
    };

    let adaptive = Engine::default()
        .run_tran(&netlist, 1.0e-6, 8.0e-7)
        .expect("adaptive cross-refinement transient run");
    assert_event(&adaptive, "adaptive");

    let locked = Engine::new(SimulationConfig {
        transient_initial_timestep: Some(1.0e-6),
        locked_time_grid: Some(Arc::new(vec![0.0, 1.0e-6])),
        ..SimulationConfig::default()
    })
    .run_tran(&netlist, 1.0e-6, 1.0e-6)
    .expect("locked-grid cross-refinement transient run");
    let locked_event_index = assert_event(&locked, "locked grid");
    assert_eq!(
        locked.time.last().copied(),
        Some(1.0e-6),
        "an interior Verilog-A root must not consume the locked-grid endpoint"
    );
    assert!(
        locked.time.windows(2).all(|times| times[0] < times[1]),
        "root refinement and the locked-grid continuation must make strict progress: {:?}",
        locked.time
    );
    assert!(
        locked_event_index + 1 < locked.time.len(),
        "locked-grid integration must continue after restarting at the Verilog-A root: {:?}",
        locked.time
    );

    let _ = std::fs::remove_file(model);
}

/// A crossing with nothing in its body still puts a point at its root.
///
/// `@(cross(e));` reads nothing, and the compiled route used to drop the
/// detector as dead code with the empty body it guards: the run then had no
/// point at the crossing, where the interpreter, which drops nothing, had
/// one. The detector is evaluated for what it asks of the stepper, so every
/// route lands on the root.
#[test]
fn veriloga_cross_with_an_empty_body_still_lands_a_point_at_its_root() {
    let model = write_model(
        "cross_empty_body",
        r#"
`include "disciplines.vams"
module va_cross_empty_body(input_node);
    inout input_node;
    electrical input_node;
    analog begin
        @(cross(V(input_node), +1, 1.0e-12, 1.0e-6));
        I(input_node) <+ V(input_node) / 1.0e6;
    end
endmodule
"#,
    );
    let deck = format!(
        "* Verilog-A cross with an empty body\n\
         V1 input 0 PWL(0 -1 1u 2)\n\
         X1 input va_cross_empty_body\n\
         .va \"{}\" va_cross_empty_body\n\
         .end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).expect("parse empty-body cross deck");
    let result = Engine::default()
        .run_tran(&netlist, 1.0e-6, 8.0e-7)
        .expect("empty-body cross transient run");
    // On no step lattice: a point there is the detector's.
    let root = 1.0e-6 / 3.0;
    assert!(
        result
            .time
            .iter()
            .any(|time| (root..=root + 1.0e-12).contains(time)),
        "the crossing at {root:e} s must be a timepoint within its time_tol: {:?}",
        result.time
    );
    let _ = std::fs::remove_file(model);
}

/// An ideal edge at 1 us drives a resistor into a capacitor and a diode with
/// a series resistance, and a timer lands the next point 1e-19 s after the
/// edge. Over that step the diode's internal node moves by about 4e-18 V,
/// far below VJ*EPSILON: a junction charge formed as `1 - (1 - vd/vj)^(1-m)`
/// rounds to zero there, so the internal node's residual stayed at the whole
/// series current and the run was refused as a convergence failure. The
/// junction charge must carry that current.
#[test]
fn a_junction_charge_carries_its_current_over_a_tiny_step_after_an_ideal_edge() {
    let model = write_model(
        "tiny_step_after_ideal_edge",
        r#"
`include "disciplines.vams"
module va_ideal_edge(out);
    output out;
    electrical out;
    real level;
    analog begin
        @(initial_step) level = 0.0;
        @(timer(1.0e-6)) level = 1.8;
        @(timer(1.0e-6 + 1.0e-19)) level = level;
        V(out) <+ level;
    end
endmodule
"#,
    );
    let deck = format!(
        "* tiny step after an ideal edge into R-diode-C\n\
         X1 drive va_ideal_edge\n\
         R9 drive m 1k\n\
         D1 m 0 dmod\n\
         C1 m 0 10p\n\
         R1 m 0 50\n\
         .model dmod D(IS=1e-15 N=1 RS=0.1 CJO=5p TT=2n)\n\
         .va \"{}\" va_ideal_edge\n\
         .end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).expect("parse tiny-step deck");
    let result = Engine::default()
        .run_tran(&netlist, 1.5e-6, 1.0e-9)
        .expect("a tiny step after an ideal edge converges");
    let edge = result
        .time
        .iter()
        .rposition(|&time| time <= 1.0e-6)
        .expect("a point at the edge");
    let landing = edge + 1;
    let dt = result.time[landing] - result.time[edge];
    assert!(
        dt > 0.0 && dt <= 1.0e-18,
        "the timer lands just after the edge: {:?}",
        &result.time[edge..=landing]
    );
    // Nearly all of the 1.8 mA charges C1 (1e-8 ohm at this step against
    // the diode's 0.1 ohm series resistance), and the series current charges
    // the junction capacitance.
    let vm = node_series(&result.node_names, &result.voltages, "m")[landing];
    let expected_vm = 1.8e-3 * dt / 10e-12;
    assert!(
        (vm - expected_vm).abs() <= 1e-3 * expected_vm,
        "V(m) = {vm:e}, expected {expected_vm:e}"
    );
    let internal = node_series(&result.node_names, &result.voltages, "d1.__aint")[landing];
    let expected_internal = vm / 0.1 * dt / 5e-12;
    assert!(
        (internal - expected_internal).abs() <= 1e-3 * expected_internal,
        "V(D1 internal) = {internal:e}, expected {expected_internal:e}"
    );
    let _ = std::fs::remove_file(model);
}

/// The MOSFET counterpart: an ideal edge drives a resistor into a capacitor
/// and the drain of an off level-1 NMOS with a drain resistance, and a timer
/// lands the next point 1e-19 s after the edge. The internal drain node then
/// carries only the drain resistance and the bulk-drain junction, so the
/// junction charge must carry the series current over a step that moves the
/// node by about 4e-18 V, far below PB*EPSILON.
#[test]
fn a_mosfet_junction_charge_carries_its_current_over_a_tiny_step_after_an_ideal_edge() {
    let model = write_model(
        "mos_tiny_step_after_ideal_edge",
        r#"
`include "disciplines.vams"
module va_ideal_edge(out);
    output out;
    electrical out;
    real level;
    analog begin
        @(initial_step) level = 0.0;
        @(timer(1.0e-6)) level = 1.8;
        @(timer(1.0e-6 + 1.0e-19)) level = level;
        V(out) <+ level;
    end
endmodule
"#,
    );
    let deck = format!(
        "* tiny step after an ideal edge into R-NMOS drain-C\n\
         X1 drive va_ideal_edge\n\
         R9 drive m 1k\n\
         M1 m 0 0 0 nmod\n\
         C1 m 0 10p\n\
         R1 m 0 50\n\
         .model nmod NMOS(LEVEL=1 VTO=1 KP=1e-4 RD=0.1 CBD=5p CBS=5p)\n\
         .va \"{}\" va_ideal_edge\n\
         .end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).expect("parse MOSFET tiny-step deck");
    let result = Engine::default()
        .run_tran(&netlist, 1.5e-6, 1.0e-9)
        .expect("a tiny step after an ideal edge converges");
    let edge = result
        .time
        .iter()
        .rposition(|&time| time <= 1.0e-6)
        .expect("a point at the edge");
    let landing = edge + 1;
    let dt = result.time[landing] - result.time[edge];
    assert!(
        dt > 0.0 && dt <= 1.0e-18,
        "the timer lands just after the edge: {:?}",
        &result.time[edge..=landing]
    );
    // Nearly all of the 1.8 mA charges C1, and the current through RD
    // charges the bulk-drain junction capacitance. A charge gives the change
    // over the step: before the edge the nodes hold rounding remainders of
    // about 1e-19 V, which the landing on the edge keeps at order two.
    let change = |node: &str| {
        let series = node_series(&result.node_names, &result.voltages, node);
        series[landing] - series[edge]
    };
    let vm = change("m");
    let expected_vm = 1.8e-3 * dt / 10e-12;
    assert!(
        (vm - expected_vm).abs() <= 1e-3 * expected_vm,
        "V(m) moved by {vm:e}, expected {expected_vm:e}"
    );
    let internal = change("m1.__dint");
    let expected_internal = vm / 0.1 * dt / 5e-12;
    assert!(
        (internal - expected_internal).abs() <= 1e-3 * expected_internal,
        "V(M1 internal drain) moved by {internal:e}, expected {expected_internal:e}"
    );
    let _ = std::fs::remove_file(model);
}

#[test]
fn veriloga_zi_commits_t0_and_lands_on_sample_lattice() {
    let model = write_model(
        "zi_lifecycle",
        r#"
`include "disciplines.vams"
module va_zi_lifecycle(p, n);
    inout p, n;
    electrical p, n;
    real sampled;
    analog begin
        sampled = zi_nd(1.0, '{1.0}, '{1.0}, 1.0e-6, 0.0);
        V(p, n) <+ sampled;
    end
endmodule
"#,
    );

    let deck = format!(
        "* Zi production transient lifecycle\n\
         X1 out 0 va_zi_lifecycle\n\
         .va \"{}\" va_zi_lifecycle\n\
         .end\n",
        deck_path(&model)
    );

    let netlist = Netlist::parse(&deck).expect("parse");
    let result = Engine::default()
        .run_tran(&netlist, 2.5e-6, 2.0e-6)
        .expect("Zi transient must accept t=0 before advancing");
    let out = node_series(&result.node_names, &result.voltages, "out");
    assert!(
        out.iter().all(|value| (*value - 1.0).abs() < 1.0e-12),
        "unity Zi source must hold one from the accepted t=0 sample: {out:?}"
    );
    for edge in [1.0e-6, 2.0e-6] {
        assert!(
            result
                .time
                .iter()
                .any(|time| (*time - edge).abs() <= f64::EPSILON * edge.max(1.0)),
            "sample edge {edge:.3e} missing from accepted grid: {:?}",
            result.time
        );
    }

    let _ = std::fs::remove_file(model);
}

/// A `zi_nd` filter's last sample is delivered at the stop time it rounds onto.
///
/// The first case separates the stop and sample by more than eight ulps
/// but less than the minimum timestep. The other cases exercise rounding.
/// The twentieth sample of a 1 µs filter, `20 * 1e-6`, is one ulp below the
/// `2e-5` stop time, and under a `3e-5` stop time the thirtieth sample and the
/// input's PWL corner at `30u` are both one ulp below it. The run must take
/// each such instant as the stop time instead of landing on it and refusing
/// the one-ulp interval left after it. Every accepted point is checked
/// against the filter's closed form:
/// `y[k] = x[k] + y[k-1] / 2` on the ramp `x[k] = 0.1 k` gives
/// `y[k] = 0.1 (2k - 2 + 2^(1-k))`.
#[test]
fn veriloga_zi_sample_within_the_step_floor_of_the_stop_time_is_delivered_there() {
    let model = write_model(
        "zi_stop_sample",
        r#"
`include "disciplines.vams"
module va_zi_stop_sample(p, n, x);
    inout p, n, x;
    electrical p, n, x;
    real sampled;
    analog begin
        sampled = zi_nd(V(x), '{1.0}, '{1.0, -0.5}, 1.0e-6, 0.0);
        V(p, n) <+ sampled;
    end
endmodule
"#,
    );
    let netlist = Netlist::parse(&format!(
        "* zi_nd sample at the stop time\n\
         V1 in 0 PWL(0 0 30u 3)\n\
         X1 out 0 in va_zi_stop_sample\n\
         .va \"{}\" va_zi_stop_sample\n\
         .end\n",
        deck_path(&model)
    ))
    .expect("parse");
    let period = 1.0e-6;
    let closed_form = |k: i32| 0.1 * (2.0 * f64::from(k) - 2.0 + 2.0_f64.powi(1 - k));
    for (samples, stop) in [(1, period + 5.0e-21), (20, 2.0e-5), (30, 3.0e-5)] {
        let last_sample = f64::from(samples) * period;
        if samples == 1 {
            assert!(stop - last_sample > 8. * (last_sample.next_up() - last_sample));
        } else {
            assert_eq!(last_sample.next_up(), stop, "the case under test");
        }
        for max_timestep in [f64::INFINITY, 1.0e-6, 0.3e-6] {
            let result = Engine::new(SimulationConfig {
                max_timestep,
                ..SimulationConfig::default()
            })
            .run_tran(&netlist, stop, period)
            .unwrap_or_else(|error| panic!("stop {stop:e}, maximum {max_timestep:e}: {error}"));
            assert_eq!(
                result.time.last(),
                Some(&stop),
                "the run ends on the stop time"
            );
            let out = node_series(&result.node_names, &result.voltages, "out");
            for (time, value) in result.time.iter().zip(out) {
                // The sample a point holds: the last instant at or before it,
                // the stop time holding its coincident sample.
                let k = ((time / period) * (1.0 + 1.0e-12)).floor() as i32;
                assert!(
                    (value - closed_form(k)).abs() <= 1.0e-9,
                    "stop {stop:e}, maximum {max_timestep:e}: y at {time:e} is {value}, \
                     sample {k} is {}",
                    closed_form(k)
                );
            }
            for k in 1..=samples {
                let instant = f64::from(k) * period;
                assert!(
                    result
                        .time
                        .iter()
                        .any(|time| *time == instant || (k == samples && *time == stop)),
                    "stop {stop:e}, maximum {max_timestep:e}: no point on sample {k}"
                );
            }
        }
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn veriloga_slew_lands_on_the_exact_accepted_catch_up_corner() {
    let model = write_model(
        "slew_corner",
        r#"
`include "disciplines.vams"
module va_slew_corner(p, n);
    inout p, n;
    electrical p, n;
    analog V(p, n) <+ slew($abstime > 0.0 ? 1.0 : 0.0, 1.0e6, -1.0e6);
endmodule
"#,
    );
    let deck = format!(
        "* Slew catch-up scheduling\n\
         X1 out 0 va_slew_corner\n\
         .va \"{}\" va_slew_corner\n\
         .end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).expect("parse slew-corner deck");
    let result = Engine::new(SimulationConfig {
        transient_initial_timestep: Some(0.4e-6),
        locked_time_grid: Some(Arc::new(vec![0.0, 0.4e-6, 2.0e-6])),
        ..SimulationConfig::default()
    })
    .run_tran(&netlist, 2.0e-6, 2.0e-6)
    .expect("slew transient lands on its accepted catch-up corner");
    let out = node_series(&result.node_names, &result.voltages, "out");

    let ramp_index = result
        .time
        .iter()
        .position(|time| (*time - 0.4e-6).abs() <= 1.0e-18)
        .expect("locked ramp point");
    assert!((out[ramp_index] - 0.4).abs() < 1.0e-12, "{out:?}");

    let corner_index = result
        .time
        .iter()
        .position(|time| (*time - 1.0e-6).abs() <= 2.0e-18)
        .unwrap_or_else(|| panic!("accepted slew corner is missing: {:?}", result.time));
    assert!((out[corner_index] - 1.0).abs() < 1.0e-12, "{out:?}");
    assert_eq!(result.time.last().copied(), Some(2.0e-6));
    assert!(result.time.windows(2).all(|times| times[0] < times[1]));

    let _ = std::fs::remove_file(model);
}

#[test]
fn veriloga_transition_lands_on_exact_leading_and_trailing_corners() {
    let model = write_model(
        "transition_corners",
        r#"
`include "disciplines.vams"
module va_transition_corners(p, n);
    inout p, n;
    electrical p, n;
    analog V(p, n) <+ transition(
        $abstime > 0.0 ? 1.0 : 0.0,
        0.3e-6,
        0.4e-6,
        0.6e-6
    );
endmodule
"#,
    );
    let deck = format!(
        "* Transition exact-corner scheduling\n\
         X1 out 0 va_transition_corners\n\
         .va \"{}\" va_transition_corners\n\
         .end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).expect("parse transition-corner deck");
    let result = Engine::new(SimulationConfig {
        transient_initial_timestep: Some(0.2e-6),
        locked_time_grid: Some(Arc::new(vec![0.0, 0.2e-6, 2.0e-6])),
        ..SimulationConfig::default()
    })
    .run_tran(&netlist, 2.0e-6, 2.0e-6)
    .expect("transition transient lands on both accepted corners");
    let out = node_series(&result.node_names, &result.voltages, "out");

    let leading_time = 0.5e-6;
    let leading_index = result
        .time
        .iter()
        .position(|time| (*time - leading_time).abs() <= 2.0e-18)
        .unwrap_or_else(|| panic!("transition leading corner is missing: {:?}", result.time));
    assert_eq!(out[leading_index].to_bits(), 0.0_f64.to_bits());

    let trailing_time = 0.9e-6;
    let trailing_index = result
        .time
        .iter()
        .position(|time| (*time - trailing_time).abs() <= 2.0e-18)
        .unwrap_or_else(|| panic!("transition trailing corner is missing: {:?}", result.time));
    assert!((out[trailing_index] - 1.0).abs() < 1.0e-12, "{out:?}");
    assert_eq!(result.time.last().copied(), Some(2.0e-6));
    assert!(result.time.windows(2).all(|times| times[0] < times[1]));

    let _ = std::fs::remove_file(model);
}

#[test]
fn veriloga_transition_cancels_later_queued_events_on_a_locked_grid() {
    let model = write_model(
        "transition_queue_cancel",
        r#"
`include "disciplines.vams"
module va_transition_queue_cancel(p, n);
    inout p, n;
    electrical p, n;
    real target;
    analog begin
        target = $abstime < 0.2e-6 ? 0.0
               : $abstime < 0.4e-6 ? 1.0
               : $abstime < 0.6e-6 ? 2.0
               : 3.0;
        V(p, n) <+ transition(
            target,
            $abstime < 0.6e-6 ? 1.0e-6 : 0.5e-6,
            0.4e-6,
            0.4e-6
        );
    end
endmodule
"#,
    );
    let deck = format!(
        "* Transition queue cancellation\n\
         X1 out 0 va_transition_queue_cancel\n\
         .va \"{}\" va_transition_queue_cancel\n\
         .end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).expect("parse transition queue-cancel deck");
    let result = Engine::new(SimulationConfig {
        transient_initial_timestep: Some(0.2e-6),
        locked_time_grid: Some(Arc::new(vec![0.0, 0.2e-6, 0.4e-6, 0.6e-6, 2.0e-6])),
        ..SimulationConfig::default()
    })
    .run_tran(&netlist, 2.0e-6, 2.0e-6)
    .expect("transition queue cancellation transient succeeds");
    let out = node_series(&result.node_names, &result.voltages, "out");

    let leading_index = result
        .time
        .iter()
        .position(|time| (*time - 1.1e-6).abs() <= 2.0e-18)
        .unwrap_or_else(|| panic!("replacement leading corner is missing: {:?}", result.time));
    assert_eq!(out[leading_index].to_bits(), 0.0_f64.to_bits());
    let trailing_index = result
        .time
        .iter()
        .position(|time| (*time - 1.5e-6).abs() <= 2.0e-18)
        .unwrap_or_else(|| panic!("replacement trailing corner is missing: {:?}", result.time));
    assert!((out[trailing_index] - 3.0).abs() < 1.0e-12, "{out:?}");

    let _ = std::fs::remove_file(model);
}

#[test]
fn veriloga_transition_interruption_preserves_lrm_slopes_on_a_locked_grid() {
    let model = write_model(
        "transition_interrupt",
        r#"
`include "disciplines.vams"
module va_transition_interrupt(p, n);
    inout p, n;
    electrical p, n;
    real target;
    analog begin
        target = $abstime < 0.2e-6 ? 0.0
               : $abstime < 0.4e-6 ? 1.0
               : $abstime < 0.5e-6 ? 2.0
               : -1.0;
        V(p, n) <+ transition(target, 0.0, 0.4e-6, 0.6e-6);
    end
endmodule
"#,
    );
    let deck = format!(
        "* Transition LRM interruption slopes\n\
         X1 out 0 va_transition_interrupt\n\
         .va \"{}\" va_transition_interrupt\n\
         .end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).expect("parse transition interruption deck");
    let result = Engine::new(SimulationConfig {
        transient_initial_timestep: Some(0.1e-6),
        locked_time_grid: Some(Arc::new(vec![0.0, 0.2e-6, 0.4e-6, 0.5e-6, 2.0e-6])),
        ..SimulationConfig::default()
    })
    .run_tran(&netlist, 2.0e-6, 2.0e-6)
    .expect("transition interruption transient succeeds");
    let out = node_series(&result.node_names, &result.voltages, "out");

    for (time, expected) in [(0.4e-6, 0.5), (0.5e-6, 1.0), (0.9e-6, -1.0)] {
        let index = result
            .time
            .iter()
            .position(|actual| (*actual - time).abs() <= 2.0e-18)
            .unwrap_or_else(|| panic!("interruption point {time} is missing: {:?}", result.time));
        assert!(
            (out[index] - expected).abs() < 1.0e-12,
            "time={time} expected={expected} actual={} trace={out:?}",
            out[index]
        );
    }

    let _ = std::fs::remove_file(model);
}

#[test]
fn transient_finish_retains_the_accepted_endpoint_and_solves_final_step() {
    use rspice_core::{ModelFinishPoint, NoAbort, SimulationOutcome};
    for mixed in [false, true] {
        let source = r#"
module transient_finish(out);
    inout out; electrical out;
    real count;
    analog begin
        @(initial_step("tran")) count=1;
        @(final_step("tran")) begin count=count+10; $finish(2); end
        @(timer(2e-6)) if (count<10) $finish(1);
        V(out)<+count;
    end
endmodule
"#;
        let source = if mixed {
            source.replace(
                "real count;",
                "real count; reg marker; initial marker=1'b1;",
            )
        } else {
            source.to_owned()
        };
        let model = write_model(&format!("transient_finish_{mixed}"), &source);
        let deck = format!(
            "* finish at an accepted timer event\nX1 out transient_finish\n.va \"{}\" transient_finish\n.end\n",
            deck_path(&model)
        );
        let netlist = Netlist::parse(&deck).unwrap();
        let outcome = Engine::default()
            .run_with_outcome(&NoAbort, |engine, signal| {
                engine.run_tran_with_abort(&netlist, 10e-6, 0.2e-6, signal)
            })
            .unwrap();
        let SimulationOutcome::Finished {
            result: Some(result),
            finish,
        } = outcome
        else {
            panic!("accepted transient finish must return its partial waveform");
        };
        assert_eq!(finish.point, ModelFinishPoint::Transient { time: 2e-6 });
        assert_eq!(finish.diagnostic_level, 1);
        assert_eq!(result.time.last(), Some(&2e-6));
        let output = node_series(&result.node_names, &result.voltages, "out");
        assert_eq!(output.last(), Some(&11.0), "mixed={mixed}: {output:?}");
        assert!(output[..output.len() - 1].iter().all(|value| *value == 1.0));
        let _ = std::fs::remove_file(model);
    }
}

#[test]
fn transient_finish_at_origin_preserves_startup_constraints() {
    use rspice_core::{ModelFinishPoint, NoAbort, SimulationOutcome};
    for mixed in [false, true] {
        for startup in ["", ".ic V(out)=3\n", ".ic V(out)=3\n.tran 0.2u 10u UIC\n"] {
            let source = format!(
                r#"
module origin_finish(out);
    inout out; electrical out;
    real count;
    {}
    analog begin
        @(initial_step("tran")) begin count=count+1; $finish(1); end
        @(final_step("tran")) begin count=count+10; $finish(2); end
        I(out)<+V(out)-count;
    end
endmodule
"#,
                if mixed {
                    "reg marker; initial marker=1'b1;"
                } else {
                    ""
                }
            );
            let model = write_model(&format!("origin_finish_{mixed}"), &source);
            let netlist = Netlist::parse(&format!(
                "* finish at the accepted origin\nX1 out origin_finish\n.va \"{}\" origin_finish\n{startup}.end\n",
                deck_path(&model)
            )).unwrap();
            let outcome = Engine::default()
                .run_with_outcome(&NoAbort, |engine, signal| {
                    engine.run_tran_with_abort(&netlist, 10e-6, 0.2e-6, signal)
                })
                .unwrap();
            let SimulationOutcome::Finished {
                result: Some(result),
                finish,
            } = outcome
            else {
                panic!("origin finish must retain its accepted point");
            };
            assert_eq!(finish.point, ModelFinishPoint::Transient { time: 0.0 });
            assert_eq!(finish.diagnostic_level, 1);
            assert_eq!(result.time, [0.0]);
            let expected = if startup.is_empty() { 11.0 } else { 3.0 };
            let output = node_series(&result.node_names, &result.voltages, "out");
            assert!(
                (output[0] - expected).abs() < 1e-10,
                "mixed={mixed} startup={startup:?}: {output:?}"
            );
            let _ = std::fs::remove_file(model);
        }
    }
}

#[test]
fn transient_finish_refines_crossing_before_acceptance() {
    use rspice_core::{ModelFinishPoint, NoAbort, SimulationOutcome};
    for mixed in [false, true] {
        let source = format!(
            r#"
module crossing_finish(out, sense);
    inout out, sense; electrical out, sense;
    real count;
    {}
    analog begin
        @(initial_step("tran")) count=count+1;
        @(final_step("tran")) count=count+10;
        @(cross(V(sense)-0.5, 1)) if (count<10) $finish(1);
        V(out)<+count;
    end
endmodule
"#,
            if mixed {
                "reg marker; initial marker=1'b1;"
            } else {
                ""
            }
        );
        let model = write_model(&format!("crossing_finish_{mixed}"), &source);
        let netlist = Netlist::parse(&format!(
            "* refine a finish event\nV1 sense 0 PWL(0 0 1u 1)\nX1 out sense crossing_finish\n.va \"{}\" crossing_finish\n.end\n",
            deck_path(&model)
        )).unwrap();
        let outcome = Engine::default()
            .run_with_outcome(&NoAbort, |engine, signal| {
                engine.run_tran_with_abort(&netlist, 2e-6, 0.3e-6, signal)
            })
            .unwrap();
        let SimulationOutcome::Finished {
            result: Some(result),
            finish,
        } = outcome
        else {
            panic!("crossing finish must retain its accepted point");
        };
        let ModelFinishPoint::Transient { time } = finish.point else {
            panic!("wrong finish point")
        };
        assert!((time - 0.5e-6).abs() < 1e-15, "mixed={mixed}: {time}");
        assert_eq!(result.time.last(), Some(&time));
        let output = node_series(&result.node_names, &result.voltages, "out");
        assert_eq!(output.last(), Some(&11.0));
        assert!(output[..output.len() - 1].iter().all(|value| *value == 1.0));
        let _ = std::fs::remove_file(model);
    }
}

#[test]
fn mixed_analog_timestep_controls_and_uic_lifecycle_match_the_runtime_device() {
    for uic in [false, true] {
        let mut reference: Option<rspice_core::engine::TransientResult> = None;
        for mixed in [false, true] {
            let source = format!(
                r#"
module timestep_controls(out);
    inout out; electrical out;
    real count;
    {}
    analog begin
        @(initial_step("tran")) count=count+1;
        @(final_step("tran")) count=count+10;
        $bound_step(0.1e-6);
        if ($abstime>=0.25e-6) $discontinuity(0);
        I(out)<+V(out)-count;
    end
endmodule
"#,
                if mixed {
                    "reg marker; initial marker=1'b1;"
                } else {
                    ""
                }
            );
            let model = write_model(&format!("timestep_controls_{mixed}_{uic}"), &source);
            let netlist = Netlist::parse(&format!(
                "* timestep controls\nX1 out timestep_controls\n.va \"{}\" timestep_controls\n.tran 0.5u 1u {}\n.end\n",
                deck_path(&model), if uic { "UIC" } else { "" }
            )).unwrap();
            let result = Engine::default().run_tran(&netlist, 1e-6, 0.5e-6).unwrap();
            assert!(
                result
                    .step_sizes
                    .iter()
                    .all(|dt| *dt <= 0.1e-6 * (1.0 + 1e-12))
            );
            let output = node_series(&result.node_names, &result.voltages, "out");
            assert!((output[0] - if uic { 0.0 } else { 1.0 }).abs() < 1e-10);
            assert!((output.last().unwrap() - 11.0).abs() < 1e-10);
            assert!(
                output[1..output.len() - 1]
                    .iter()
                    .all(|value| (*value - 1.0).abs() < 1e-10)
            );
            if let Some(reference) = &reference {
                assert_eq!(result.time, reference.time);
                assert_eq!(result.step_sizes, reference.step_sizes);
            } else {
                reference = Some(result);
            }
            let _ = std::fs::remove_file(model);
        }
    }
}

/// A model's `$finish` completes a checkpointed run at the finish: it takes
/// no checkpoint after it, which a resume would carry past the finish, and a
/// schedule keeps only the checkpoints captured before it.
#[test]
fn transient_finish_completes_the_run_and_stops_future_captures() {
    use rspice_core::engine::{TransientEnd, TransientStartupMode};
    use rspice_core::{ModelFinishPoint, NoAbort, SimulationOutcome};
    let model = write_model(
        "checkpoint_finish",
        r#"
module checkpoint_finish(out);
    inout out; electrical out;
    real count;
    analog begin
        @(initial_step("tran")) count=1;
        @(timer(2e-6)) $finish(1);
        @(final_step("tran")) count=count+10;
        V(out)<+count;
    end
endmodule
"#,
    );
    let netlist = Netlist::parse(&format!(
        "* finish checkpoint state\nX1 out checkpoint_finish\n.va \"{}\" checkpoint_finish\n.end\n",
        deck_path(&model)
    ))
    .unwrap();
    let engine = Engine::default();
    let final_capture = engine
        .run_with_outcome(&NoAbort, |engine, signal| {
            engine.run_tran_checkpointed_with_abort(&netlist, 10e-6, 0.2e-6, signal)
        })
        .unwrap();
    let SimulationOutcome::Finished {
        result: Some((result, TransientEnd::Finished(end))),
        finish,
    } = final_capture
    else {
        panic!("finish must complete the checkpointed run, got {final_capture:?}");
    };
    assert_eq!(end, finish);
    assert_eq!(end.point, ModelFinishPoint::Transient { time: 2e-6 });
    assert_eq!(result.time.last(), Some(&2e-6));
    let refusal = TransientEnd::Finished(end)
        .into_checkpoint()
        .unwrap_err()
        .to_string();
    assert!(
        refusal.contains("the run already finished at 2e-6 s"),
        "{refusal}"
    );
    let out = node_series(&result.node_names, &result.voltages, "out");
    assert_eq!(out.last(), Some(&11.0));
    let scheduled = engine
        .run_with_outcome(&NoAbort, |engine, signal| {
            engine.run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                &netlist,
                10e-6,
                0.2e-6,
                TransientStartupMode::OperatingPoint,
                &[1e-6, 3e-6],
                signal,
            )
        })
        .unwrap();
    let SimulationOutcome::Finished {
        result: Some((result, checkpoints)),
        ..
    } = scheduled
    else {
        panic!("finish must retain earlier scheduled checkpoints");
    };
    assert_eq!(result.time.last(), Some(&2e-6));
    assert_eq!(checkpoints.len(), 1);
    let _ = std::fs::remove_file(model);
}

#[test]
fn portless_transient_models_execute_time_events_and_finish() {
    use rspice_core::engine::SpiceDialect;
    use rspice_core::{ModelFinishPoint, NoAbort, SimulationOutcome};
    for mixed in [false, true] {
        for (event, endpoint) in [
            ("timer(2e-6)", 2e-6),
            ("initial_step(\"tran\")", 0.0),
            ("final_step(\"tran\")", 10e-6),
        ] {
            let source = format!(
                r#"
module portless_finish;
    {}
    analog @({event}) $finish(1);
endmodule
"#,
                if mixed {
                    "reg marker; initial marker=1'b1;"
                } else {
                    ""
                }
            );
            let model = write_model(&format!("portless_finish_{mixed}"), &source);
            let netlist = Netlist::parse(&format!(
            "* a model does not need terminals to execute\nX1 portless_finish\n.va \"{}\" portless_finish\n.end\n",
            deck_path(&model)
        )).unwrap();
            for dialect in [SpiceDialect::Ngspice, SpiceDialect::Xyce] {
                let engine = Engine::new(SimulationConfig {
                    spice_dialect: dialect,
                    ..SimulationConfig::default()
                });
                let outcome = engine
                    .run_with_outcome(&NoAbort, |engine, signal| {
                        engine.run_tran_with_abort(&netlist, 10e-6, 0.2e-6, signal)
                    })
                    .unwrap();
                let SimulationOutcome::Finished {
                    result: Some(result),
                    finish,
                } = outcome
                else {
                    panic!("portless model must finish at {event}");
                };
                assert_eq!(finish.point, ModelFinishPoint::Transient { time: endpoint });
                assert_eq!(result.time.last(), Some(&endpoint));
                assert!(result.node_names.is_empty());
                assert!(result.voltages.is_empty());
                if !mixed {
                    // A finished run has nothing left to resume, so a
                    // checkpointed one ends finished, with no checkpoint.
                    let (_, end) = engine
                        .run_tran_checkpointed_with_abort(
                            &netlist,
                            10e-6,
                            0.2e-6,
                            &rspice_core::NoAbort,
                        )
                        .unwrap();
                    let rspice_core::engine::TransientEnd::Finished(end) = end else {
                        panic!("a checkpoint after the finish at {event}");
                    };
                    assert_eq!(end.point, finish.point);
                }
            }
            let _ = std::fs::remove_file(model);
        }
    }
}

#[test]
fn transient_finish_retains_authored_fft_windows_and_partial_waveforms() {
    use rspice_core::{NoAbort, SimulationOutcome};
    let model = write_model(
        "fft_finish",
        r#"
module fft_finish(out);
    inout out; electrical out;
    analog begin
        @(timer(2e-6)) $finish(1);
        V(out)<+1;
    end
endmodule
"#,
    );
    let netlist = Netlist::parse(&format!(
        "* partial FFT history\nX1 out fft_finish\n.va \"{}\" fft_finish\n.fft V(out) NP=8 STOP=10u WINDOW=RECT FORMAT=UNORM\n.fft V(out) NP=8 STOP=1u WINDOW=RECT FORMAT=UNORM\n.fft V(out) NP=8 WINDOW=RECT FORMAT=UNORM\n.end\n",
        deck_path(&model)
    )).unwrap();
    let outcome = Engine::default()
        .run_with_outcome(&NoAbort, |engine, signal| {
            engine.run_tran_with_abort(&netlist, 10e-6, 0.2e-6, signal)
        })
        .expect("an unavailable FFT must not discard the accepted waveform");
    let SimulationOutcome::Finished {
        result: Some(result),
        ..
    } = outcome
    else {
        panic!("finish must retain its partial waveform");
    };
    assert_eq!(result.time.last(), Some(&2e-6));
    assert_eq!(result.fft_results.len(), 3);
    assert_eq!(
        Some(result.fft_results[0].stop_time),
        netlist.fft_analyses[0].stop
    );
    assert_eq!(
        Some(result.fft_results[1].stop_time),
        netlist.fft_analyses[1].stop
    );
    assert_eq!(result.fft_results[2].stop_time, 10e-6);
    for (index, fft) in result.fft_results.iter().enumerate() {
        fft.validate_status().unwrap();
        if index == 1 {
            assert!(fft.status.is_complete());
            assert!((fft.bins[0].real - 1.0).abs() < 1e-12);
            assert!(fft.bins[1..].iter().all(|bin| bin.magnitude < 1e-12));
        } else {
            assert_eq!(
                fft.status,
                rspice_core::engine::TransientFftStatus::IncompleteHistory {
                    available_start: 0.0,
                    available_stop: 2e-6
                }
            );
            assert!(fft.bins.is_empty());
            assert!(fft.metrics.is_none());
        }
    }
    let compressed = Engine::default()
        .run_tran_compressed_with_startup_mode_and_abort(
            &netlist,
            10e-6,
            0.2e-6,
            rspice_core::engine::TransientStartupMode::OperatingPoint,
            rspice_core::engine::CompressionConfig::default(),
            &rspice_core::NoAbort,
        )
        .expect("partial FFT status survives waveform compression");
    assert_eq!(compressed.post_results.fft, result.fft_results);
    let expanded = compressed.try_into_transient().unwrap();
    assert_eq!(expanded.time.last(), result.time.last());
    assert_eq!(expanded.fft_results, result.fft_results);
    let _ = std::fs::remove_file(model);
}

#[test]
fn transient_finish_fft_uses_the_last_required_sample_not_the_exclusive_stop() {
    for (name, event, endpoint, complete) in [
        ("fft_origin_finish", "initial_step", 0.0, false),
        ("fft_last_sample_finish", "timer(7.0)", 7.0, true),
    ] {
        let model = write_model(
            name,
            &format!(
                "module {name}(out);\ninout out; electrical out;\nanalog begin\n@({event}) $finish(1);\nV(out)<+1;\nend\nendmodule\n"
            ),
        );
        let netlist = Netlist::parse(&format!(
            "* stop-exclusive FFT boundary\nX1 out {name}\n.va \"{}\" {name}\n.fft V(out) NP=8 WINDOW=RECT FORMAT=UNORM\n.end\n",
            deck_path(&model)
        )).unwrap();
        let result = Engine::default().run_tran(&netlist, 8.0, 1.0).unwrap();
        assert_eq!(result.time.last(), Some(&endpoint));
        let fft = &result.fft_results[0];
        assert_eq!(fft.start_time, 0.0);
        assert_eq!(fft.stop_time, 8.0);
        assert_eq!(fft.sample_interval, 1.0);
        assert_eq!(fft.status.is_complete(), complete);
        fft.validate_status().unwrap();
        if complete {
            assert!((fft.bins[0].real - 1.0).abs() < 1e-12);
            assert!(fft.bins[1..].iter().all(|bin| bin.magnitude < 1e-12));
        } else {
            assert_eq!(
                fft.status,
                rspice_core::engine::TransientFftStatus::IncompleteHistory {
                    available_start: 0.0,
                    available_stop: 0.0,
                }
            );
        }
        let compressed = Engine::default()
            .run_tran_compressed_with_startup_mode_and_abort(
                &netlist,
                8.0,
                1.0,
                rspice_core::engine::TransientStartupMode::OperatingPoint,
                rspice_core::engine::CompressionConfig::default(),
                &rspice_core::NoAbort,
            )
            .unwrap();
        assert_eq!(compressed.post_results.fft, result.fft_results);
        assert_eq!(
            compressed.try_into_transient().unwrap().time.last(),
            Some(&endpoint)
        );
        let _ = std::fs::remove_file(model);
    }
}

#[test]
fn checkpoint_resume_does_not_repeat_model_nodeset_startup() {
    let model = write_model(
        "resume_nodeset",
        r#"
module resume_nodeset(out);
    inout out; electrical out;
    real started;
    analog begin
        @(timer(1e-6)) started=1;
        if ((analysis("nodeset") || $abstime<1e-6) && started>0)
            I(out)<+sqrt(-1-abs(V(out)));
        else I(out)<+V(out)-(1+started);
    end
endmodule
"#,
    );
    let deck = format!(
        "* accepted event state must not enter startup again\nX1 out resume_nodeset\n.va \"{}\" resume_nodeset\n.end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).unwrap();
    let engine = Engine::default();
    let continuous = engine.run_tran(&netlist, 4e-6, 0.2e-6).unwrap();
    let (_, checkpoint) = engine
        .run_tran_checkpointed_with_abort(&netlist, 2e-6, 0.2e-6, &rspice_core::NoAbort)
        .unwrap();
    let checkpoint = checkpoint.into_checkpoint().unwrap();
    assert!(checkpoint.to_text().contains("linearized_startup 0\n"));
    let checkpoint = TransientCheckpoint::from_text(&checkpoint.to_text()).unwrap();
    let (resumed, _) = engine
        .run_tran_resume_with_abort(&netlist, &checkpoint, 4e-6, 0.2e-6, &rspice_core::NoAbort)
        .expect("accepted model state must resume without a nodeset solve");
    let expected = node_series(&continuous.node_names, &continuous.voltages, "out");
    let actual = node_series(&resumed.node_names, &resumed.voltages, "out");
    assert_eq!(
        actual.last().unwrap().to_bits(),
        expected.last().unwrap().to_bits()
    );
    assert!(actual.iter().all(|value| (*value - 2.0).abs() < 1e-10));
    let _ = std::fs::remove_file(model);
}

#[test]
fn veriloga_zi_iir_checkpoint_resume_is_bit_identical_on_and_between_edges() {
    let model = write_model(
        "zi_checkpoint",
        r#"
`include "disciplines.vams"
module va_zi_checkpoint(p, n);
    inout p, n;
    electrical p, n;
    real sampled;
    analog begin
        sampled = zi_nd(1.0, '{0.5, 0.25}, '{1.0, -0.5}, 1.0e-6, 0.0);
        V(p, n) <+ sampled;
    end
endmodule
"#,
    );
    let deck = format!(
        "* Zi checkpoint/resume\n\
         X1 out 0 va_zi_checkpoint\n\
         .va \"{}\" va_zi_checkpoint\n\
         .end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).expect("parse Zi checkpoint deck");
    let engine = Engine::default();
    let continuous = engine
        .run_tran(&netlist, 3.5e-6, 0.2e-6)
        .expect("continuous Zi reference run");
    let expected = node_series(&continuous.node_names, &continuous.voltages, "out")
        .last()
        .copied()
        .expect("continuous endpoint");

    for checkpoint_time in [1.0e-6, 1.3e-6] {
        let (_, checkpoint) = engine
            .run_tran_checkpointed_with_abort(
                &netlist,
                checkpoint_time,
                0.2e-6,
                &rspice_core::NoAbort,
            )
            .expect("Zi checkpoint segment solves");
        let checkpoint = checkpoint.into_checkpoint().unwrap();
        let serialized = TransientCheckpoint::from_text(&checkpoint.to_text())
            .expect("runtime Verilog-A state survives portable text");
        let (resumed, _) = engine
            .run_tran_resume_with_abort(
                &netlist,
                &serialized,
                3.5e-6,
                0.2e-6,
                &rspice_core::NoAbort,
            )
            .expect("Zi checkpoint resumes");
        let actual = node_series(&resumed.node_names, &resumed.voltages, "out")
            .last()
            .copied()
            .expect("resumed endpoint");
        assert_eq!(
            actual.to_bits(),
            expected.to_bits(),
            "Zi IIR endpoint differs after checkpoint at {checkpoint_time:.3e}"
        );
    }

    let _ = std::fs::remove_file(model);
}

/// Optional trailing terminals must remain observable to Verilog-A through
/// `$port_connected`; omitting `opt` below selects the weak conductance path.
#[test]
fn veriloga_optional_trailing_terminal_is_marked_unconnected() {
    let model = write_model(
        "optg",
        r#"
`include "disciplines.vams"
module va_optional_g(p, n, opt);
    inout p, n, opt;
    electrical p, n, opt;
    analog I(p, n) <+ ($port_connected(opt) ? 1e-3 : 1e-6) * V(p, n);
endmodule
"#,
    );

    let deck = format!(
        "* veriloga optional terminal\n\
         V1 in 0 1.0\n\
         R1 in out 1k\n\
         XG1 out 0 va_optional_g\n\
         .va \"{}\" va_optional_g\n\
         .end\n",
        deck_path(&model)
    );

    let netlist = Netlist::parse(&deck).expect("parse");
    let result = Engine::default()
        .run_tran(&netlist, 1e-4, 1e-5)
        .expect("transient run");

    let out = node_series(&result.node_names, &result.voltages, "out");
    let v_final = *out.last().expect("samples");
    let expected = 1.0e6 / (1.0e3 + 1.0e6);
    assert!(
        (v_final - expected).abs() < 1e-6,
        "omitted optional terminal should select weak path: got {v_final}, want {expected}"
    );

    let _ = std::fs::remove_file(model);
}

#[test]
fn veriloga_runtime_stamp_errors_are_simulation_errors_not_panics() {
    let model = write_model(
        "runtime_oob",
        r#"
`include "disciplines.vams"

module va_runtime_oob(p, n);
    inout p, n;
    electrical p, n;
    real w[1:4];
    integer i;
    analog begin
        i = (V(p, n) > 0.5) ? 5 : 1;
        w[i] = 1.0e-3;
        I(p, n) <+ w[i] * V(p, n);
    end
endmodule
"#,
    );

    let deck = format!(
        "* veriloga runtime diagnostic\n\
         V1 in 0 1.0\n\
         XBAD in 0 va_runtime_oob\n\
         .va \"{}\" va_runtime_oob\n\
         .end\n",
        deck_path(&model)
    );

    let netlist = Netlist::parse(&deck).expect("parse");
    let result = std::panic::catch_unwind(|| Engine::default().run_dc_op(&netlist));

    let _ = std::fs::remove_file(model);

    let result = result.expect("Verilog-A runtime stamp errors must not panic");
    let err = result.expect_err("runtime stamp error must be reported to the caller");
    let text = err.to_string();
    assert!(
        text.contains("Verilog-A") && (text.contains("Array index 5") || text.contains("[1:4]")),
        "diagnostic should identify the Verilog-A array bounds error, got: {text}"
    );
}

#[test]
fn veriloga_dependent_parameter_default_errors_are_simulation_errors_not_zeroed() {
    let source = r#"
`include "disciplines.vams"
module va_bad_default(p, n);
    inout p, n;
    electrical p, n;
    parameter real w = 1.0 from (0:inf);
    parameter real r = 10.0 / w from (0:inf);
    analog I(p, n) <+ V(p, n) / r;
endmodule
"#;
    let model_path = write_model("bad_default", source);
    let mut compiled = VerilogACompiler::new(CompilerOptions::default())
        .compile(source)
        .expect("model compiles before cache corruption");
    #[cfg(feature = "veriloga-native")]
    let canonical_ir = VerilogACompiler::new(CompilerOptions::default())
        .compile_canonical_ir(source)
        .expect("canonical IR compiles before cache corruption");
    compiled.parameters[1].default_program = Some(BytecodeProgram {
        instructions: vec![Instruction::PushParam(99)],
    });
    #[cfg(not(feature = "veriloga-native"))]
    register_precompiled_veriloga_model(&model_path, compiled)
        .expect("register corrupted precompiled model");
    #[cfg(feature = "veriloga-native")]
    register_precompiled_veriloga_runtime_with_dependencies(
        &model_path,
        std::slice::from_ref(&model_path),
        compiled,
        canonical_ir,
    )
    .expect("register corrupted precompiled runtime artifact");

    let deck = format!(
        "* veriloga dependent default diagnostic\n\
         V1 in 0 DC 1\n\
         XBAD in 0 va_bad_default\n\
         .va \"{}\" va_bad_default\n\
         .end\n",
        deck_path(&model_path)
    );

    let netlist = Netlist::parse(&deck).expect("parse");
    let result = std::panic::catch_unwind(|| Engine::default().run_dc_op(&netlist));

    let _ = std::fs::remove_file(model_path);

    let result = result.expect("dependent default runtime errors must not panic");
    #[cfg(feature = "veriloga-native")]
    {
        let op = result.expect("native canonical defaults must ignore stale bytecode defaults");
        assert_eq!(op.branch_currents.len(), 1);
        assert!(
            (op.branch_currents[0] + 0.1).abs() < 1.0e-12,
            "canonical r = 10/w default should set source current to -0.1 A, got {:?}",
            op.branch_currents
        );
    }
    #[cfg(not(feature = "veriloga-native"))]
    {
        // The seam reports through one typed refusal, so this branches on the
        // kind rather than on the word "Verilog-A": the prose no longer has to
        // repeat the subject the rendering already prints, and a rename of it
        // is not a regression. A compiled artifact whose dependent default the
        // bytecode cannot evaluate is the engine failing a binding step it
        // expected to complete — there is no deck edit that fixes it — so the
        // kind is `Internal`, and the runtime's own reason still rides in the
        // detail where a bug report can read it.
        let err = result.expect_err("dependent default runtime error must be reported");
        let text = err.to_string();
        let rspice_core::SimulationError::Elaboration(refusal) = &err else {
            panic!("the seam must report a typed elaboration error, got: {text}");
        };
        assert_eq!(
            refusal.kind,
            rspice_core::ElaborationErrorKind::Internal,
            "a dependent default the compiled artifact cannot evaluate is an engine \
             failure, not a deck edit: {refusal:?}"
        );
        assert_eq!(refusal.instance.as_deref(), Some("XBAD"));
        assert!(
            text.contains("missing parameter slot"),
            "the refusal dropped the runtime's own reason: {text}"
        );
    }
}

#[test]
#[cfg(all(
    feature = "veriloga-native",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn veriloga_native_builder_uses_canonical_ir_without_bytecode_fallback() {
    let source = r#"
`include "disciplines.vams"
module va_canonical_required(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ V(p, n);
endmodule
"#;
    let model = write_model("canonical_required", source);
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let compiled = compiler.compile(source).expect("compile bytecode model");
    let canonical_ir = canonical_artifact_with_unsupported_root(&compiler, source);
    register_precompiled_veriloga_runtime_with_dependencies(
        &model,
        std::slice::from_ref(&model),
        compiled,
        canonical_ir,
    )
    .expect("register unsupported canonical sentinel");

    let deck = format!(
        "* native canonical IR path diagnostic\n\
         V1 in 0 DC 1\n\
         X1 in 0 va_canonical_required\n\
         .VERILOGA \"{}\" va_canonical_required\n\
         .end\n",
        deck_path(&model)
    );

    let netlist = Netlist::parse(&deck).expect("parse");
    let err = Engine::default()
        .build_circuit(&netlist)
        .expect_err("native builder must use canonical IR instead of bytecode-native fallback");
    let text = err.to_string();

    let _ = std::fs::remove_file(model);

    assert!(
        text.contains("native JIT")
            && text.contains("expression kind string")
            && text.contains("no interpreter fallback"),
        "diagnostic should prove the canonical native path hard-failed, got: {text}"
    );
}

#[test]
#[cfg(all(
    feature = "veriloga-native",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
fn veriloga_native_builder_runs_assignment_fed_canonical_ir_without_bytecode_fallback() {
    let model = write_model(
        "canonical_assignment_fed",
        r#"
`include "disciplines.vams"
module va_canonical_assignment_fed(p, n);
    inout p, n;
    electrical p, n;
    real g;
    analog begin
        g = 1.0e-3;
        I(p, n) <+ g * V(p, n);
    end
endmodule
"#,
    );

    let deck = format!(
        "* native canonical IR path assignment-fed variable\n\
         V1 in 0 DC 1\n\
         R1 in out 1k\n\
         X1 out 0 va_canonical_assignment_fed\n\
         .VERILOGA \"{}\" va_canonical_assignment_fed\n\
         .end\n",
        deck_path(&model)
    );

    let netlist = Netlist::parse(&deck).expect("parse");
    let result = Engine::default()
        .run_dc_op(&netlist)
        .expect("native builder must use canonical IR and solve assignment-fed model");

    let _ = std::fs::remove_file(model);

    let out_idx = result
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .unwrap_or_else(|| panic!("node out not found in {:?}", result.node_names));
    let vout = result.node_voltages[out_idx];
    let expected = 0.5;
    assert!(
        (vout - expected).abs() < 1.0e-9,
        "canonical native assignment-fed conductance divider: got {vout}, want {expected}"
    );
}

/// RC charging: native 1k resistor, Verilog-A 1uF capacitor (ddt-based).
/// v(out) follows 1 - exp(-t/tau) with tau = 1 ms.
#[test]
fn veriloga_capacitor_rc_charge_matches_analytic() {
    let model = write_model(
        "cap",
        r#"
`include "disciplines.vams"
module va_cap(p, n);
    inout p, n;
    electrical p, n;
    parameter real c = 1e-6 from (0:inf);
    analog I(p, n) <+ ddt(c * V(p, n));
endmodule
"#,
    );

    let deck = format!(
        "* veriloga RC charge\n\
         V1 in 0 PULSE(0 1 0 1u 1u 1 2)\n\
         R1 in out 1k\n\
         XC1 out 0 va_cap c=1u\n\
         .va \"{}\" va_cap\n\
         .end\n",
        deck_path(&model)
    );

    let netlist = Netlist::parse(&deck).expect("parse");
    let result = Engine::default()
        .run_tran(&netlist, 3e-3, 5e-6)
        .expect("transient run");

    let out = node_series(&result.node_names, &result.voltages, "out");
    let tau = 1e-3;

    // Compare against the analytic charging curve away from the pulse edge.
    let mut checked = 0usize;
    for (i, &t) in result.time.iter().enumerate() {
        if t < 5.0 * 5e-6 {
            continue; // skip the source ramp
        }
        let expected = 1.0 - (-(t - 1e-6) / tau).exp();
        let got = out[i];
        assert!(
            (got - expected).abs() < 0.02,
            "RC charge at t={t}: got {got}, want {expected}"
        );
        checked += 1;
    }
    assert!(
        checked > 50,
        "expected many compared samples, got {checked}"
    );

    // Near-final value should be close to 1 V
    let v_final = *out.last().expect("samples");
    assert!(
        (v_final - 1.0).abs() < 0.06,
        "RC settles to the source voltage, got {v_final}"
    );

    let _ = std::fs::remove_file(model);
}

/// A Verilog-A voltage contribution drives a node through a branch-current
/// unknown: V(p,n) <+ level must force v(out) = level.
#[test]
fn veriloga_voltage_source_drives_node() {
    let model = write_model(
        "vsrc",
        r#"
`include "disciplines.vams"
module va_vsrc(p, n);
    inout p, n;
    electrical p, n;
    parameter real level = 1.0;
    analog V(p, n) <+ level;
endmodule
"#,
    );

    let deck = format!(
        "* veriloga voltage source\n\
         XV1 out 0 va_vsrc level=2.5\n\
         R1 out 0 1k\n\
         .va \"{}\" va_vsrc\n\
         .end\n",
        deck_path(&model)
    );

    let netlist = Netlist::parse(&deck).expect("parse");
    let result = Engine::default()
        .run_tran(&netlist, 1e-4, 1e-5)
        .expect("transient run");

    let out = node_series(&result.node_names, &result.voltages, "out");
    let v_final = *out.last().expect("samples");
    assert!(
        (v_final - 2.5).abs() < 1e-9,
        "Verilog-A voltage source must pin the node, got {v_final}"
    );

    let _ = std::fs::remove_file(model);
}

/// An impedance-form resistor (V <+ I*r, the BSIM4 substrate-network
/// pattern) divides correctly against a native resistor.
#[test]
fn veriloga_impedance_resistor_divider() {
    let model = write_model(
        "zres",
        r#"
`include "disciplines.vams"
module va_zres(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 1.0 from (0:inf);
    analog V(p, n) <+ I(p, n) * r;
endmodule
"#,
    );

    // 1 V through native 1k on top, impedance-form 2k on the bottom:
    // v(out) = 2/3 V
    let deck = format!(
        "* veriloga impedance divider\n\
         V1 in 0 1.0\n\
         R1 in out 1k\n\
         XZ1 out 0 va_zres r=2k\n\
         .va \"{}\" va_zres\n\
         .end\n",
        deck_path(&model)
    );

    let netlist = Netlist::parse(&deck).expect("parse");
    let result = Engine::default()
        .run_tran(&netlist, 1e-4, 1e-5)
        .expect("transient run");

    let out = node_series(&result.node_names, &result.voltages, "out");
    let v_final = *out.last().expect("samples");
    let expected = 2.0 / 3.0;
    assert!(
        (v_final - expected).abs() < 1e-6,
        "impedance-form resistor divider: got {v_final}, want {expected}"
    );

    let _ = std::fs::remove_file(model);
}

/// Runtime (parameter-bounded) loops evaluate correctly through the
/// engine: conductance accumulated over nf iterations.
#[test]
fn veriloga_runtime_loop_conductance() {
    let model = write_model(
        "nfres",
        r#"
`include "disciplines.vams"
module va_nfres(p, n);
    inout p, n;
    electrical p, n;
    parameter integer nf = 1 from [1:inf);
    integer i;
    real g;
    analog begin
        g = 0.0;
        for (i = 0; i < nf; i = i + 1)
            g = g + 1.0e-3;
        I(p, n) <+ g * V(p, n);
    end
endmodule
"#,
    );

    // nf=4 fingers of 1mS each = 4mS = 250 ohm against 1k:
    // v(out) = 1 * 250/(1000+250) = 0.2 V
    let deck = format!(
        "* veriloga runtime loop\n\
         V1 in 0 1.0\n\
         R1 in out 1k\n\
         XN1 out 0 va_nfres nf=4\n\
         .va \"{}\" va_nfres\n\
         .end\n",
        deck_path(&model)
    );

    let netlist = Netlist::parse(&deck).expect("parse");
    let result = Engine::default()
        .run_tran(&netlist, 1e-4, 1e-5)
        .expect("transient run");

    let out = node_series(&result.node_names, &result.voltages, "out");
    let v_final = *out.last().expect("samples");
    assert!(
        (v_final - 0.2).abs() < 1e-9,
        "nf=4 runtime loop conductance: got {v_final}, want 0.2"
    );

    let _ = std::fs::remove_file(model);
}

/// Nonlinear Verilog-A conductance in a feedback divider converges via
/// Newton with the companion stamps: I = g*V^2 against a series resistor.
#[test]
fn veriloga_square_law_converges() {
    let model = write_model(
        "sql",
        r#"
`include "disciplines.vams"
module va_sql(p, n);
    inout p, n;
    electrical p, n;
    parameter real g = 1.0 from (0:inf);
    real vd;
    analog begin
        vd = V(p, n);
        I(p, n) <+ g * vd * vd;
    end
endmodule
"#,
    );

    // 1 V source, 1k resistor, square-law device to ground:
    // KCL at out: (1 - v)/1000 = 1e-3 * v^2  =>  v^2 + v - 1 = 0
    // v = (sqrt(5) - 1)/2 ~= 0.61803
    let deck = format!(
        "* veriloga square law\n\
         V1 in 0 1.0\n\
         R1 in out 1k\n\
         XQ1 out 0 va_sql g=1m\n\
         .va \"{}\" va_sql\n\
         .end\n",
        deck_path(&model)
    );

    let netlist = Netlist::parse(&deck).expect("parse");
    let result = Engine::default()
        .run_tran(&netlist, 1e-4, 1e-5)
        .expect("transient run");

    let out = node_series(&result.node_names, &result.voltages, "out");
    let v_final = *out.last().expect("samples");
    let expected = (5.0_f64.sqrt() - 1.0) / 2.0;
    assert!(
        (v_final - expected).abs() < 1e-4,
        "square-law operating point: got {v_final}, want {expected}"
    );

    let _ = std::fs::remove_file(model);
}

/// A Verilog-A evaluation that returns NaN at a Newton TRIAL iterate is a
/// rejected iterate, not a run-ending fault.
///
/// `ln(V(p,n)+0.1)` is defined at every accepted point of this deck: the
/// operating point sits at V(p) ~ 0.504 V and the driven endpoint at
/// V(p) ~ -0.0926 V. It is undefined only at the iterate plain Newton
/// proposes when the whole -5 V edge lands inside one step, which is exactly
/// the iterate Spectre and ngspice throw away before cutting dt and retrying.
///
/// The edge has to outrun the stepper's own breakpoint spacing to get there.
/// A 1 ns ramp does not: the stepper walks it in 80 ps steps whose Newton
/// corrections never leave the domain, so that deck proves nothing. A 1 fs
/// edge is the whole -5 V swing inside the first step the stepper offers, so
/// its first trial iterate is V(p) ~ -1.38 V.
#[test]
fn a_nonfinite_verilog_a_transient_trial_is_rejected_and_the_step_retried() {
    let model = write_model(
        "nonfinite_trial",
        r#"
module nonfinite_trial(p, n);
    inout p, n; electrical p, n;
    analog I(p,n) <+ 1.0e-3*ln(V(p,n) + 0.1);
endmodule
"#,
    );
    let deck = format!(
        "* a Newton trial overshoots a log singularity\n\
         V1 in 0 PULSE(0 -5 0 1e-15 1e-15 1 2)\n\
         R1 in p 1k\n\
         X1 p 0 nonfinite_trial\n\
         .va \"{}\" nonfinite_trial\n\
         .end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).expect("parse");
    // The configured first step spans the whole source edge, so the first
    // Newton iterate is V(p) ~ -1.38 V and ln() leaves its domain. Cutting dt
    // puts the same timepoint back on the physical branch.
    let engine = Engine::new(SimulationConfig {
        transient_initial_timestep: Some(1.0e-9),
        ..Default::default()
    });
    let result = engine
        .run_tran(&netlist, 3.0e-9, 1.0e-9)
        .expect("a non-finite trial iterate must reject the iterate, not the run");

    let output = node_series(&result.node_names, &result.voltages, "p");
    let source = |time: f64| -> f64 {
        if time >= 1.0e-15 {
            -5.0
        } else {
            -5.0 * time / 1.0e-15
        }
    };
    // The stepper first attempts the 1 fs edge itself, where the source has
    // already swung the whole -5 V. The first point it accepts is 1.25e-16 s
    // -- that step times the 0.125 rejection factor -- so a point finer than
    // the edge is the timestep cut the rejected trial asked for.
    assert!(
        result.time.get(1).copied().unwrap_or(1.0) < 5.0e-16,
        "the rejected trial must have cut the step: {:?}",
        &result.time[..result.time.len().min(4)]
    );
    for (&time, &voltage) in result.time.iter().zip(output) {
        assert!(
            voltage > -0.1,
            "t={time}: accepted V(p)={voltage} is outside the model's domain"
        );
        // The deck is resistive, so every accepted point solves
        // (V - Vin)/1k + 1e-3*ln(V + 0.1) = 0 exactly.
        let residual = (voltage - source(time)) * 1.0e-3 + 1.0e-3 * (voltage + 0.1).ln();
        assert!(
            residual.abs() < 1.0e-6,
            "t={time}: V(p)={voltage} leaves KCL residual {residual}"
        );
    }
    assert!(
        result.time.last().copied().unwrap_or(0.0) >= 3.0e-9 - 1.0e-18,
        "the run must reach tstop: {:?}",
        result.time.last()
    );

    let _ = std::fs::remove_file(model);
}

/// A variable the analog block reads before it assigns it keeps its value
/// from the last accepted time point (VAMS-2023 sections 4.5.10 and 5.10.2).
/// `points` counts the evaluations that reach acceptance and `changes` counts
/// the accepted points at which `sense` moves across `vth`. Both read
/// themselves before writing, so a Newton iterate, a rejected step or an
/// observation pass that leaked into accepted state would show up as a count
/// the accepted waveform cannot explain.
const RETAINED_COUNTER: &str = r#"
`include "disciplines.vams"
module va_retained_counter(sense, points_out, changes_out);
    inout sense, points_out, changes_out;
    electrical sense, points_out, changes_out;
    parameter real vth = 0.5;
    real points, changes, was_above, above;
    analog begin
        points = points + 1;
        above = V(sense) > vth;
        if (above != was_above)
            changes = changes + 1;
        was_above = above;
        V(points_out) <+ points;
        V(changes_out) <+ changes;
    end
endmodule
"#;

/// Check a counter run against the accepted waveform it produced.
///
/// A fresh run's first accepted point is the operating point, where
/// `was_above` still holds its initial zero. A resumed run's first sample is
/// the checkpoint's own point, which must carry the segment's last counts
/// unchanged. Every later point adds exactly one to `points`, and adds one to
/// `changes` exactly when the accepted `sense` crossed `vth` between the
/// previous accepted point and this one.
fn assert_counter_follows_accepted_points(
    result: &rspice_core::engine::TransientResult,
    vth: f64,
    route: &str,
    resumed_from: Option<&rspice_core::engine::TransientResult>,
) -> f64 {
    let sense = node_series(&result.node_names, &result.voltages, "sense");
    let points = node_series(&result.node_names, &result.voltages, "points");
    let changes = node_series(&result.node_names, &result.voltages, "changes");
    let mut was_above = false;
    let mut expected_points = 0.0;
    let mut expected_changes = 0.0;
    let mut first = 0;
    if let Some(segment) = resumed_from {
        let last = |node| {
            node_series(&segment.node_names, &segment.voltages, node)
                .last()
                .copied()
                .expect("segment endpoint")
        };
        expected_points = last("points");
        expected_changes = last("changes");
        was_above = last("sense") > vth;
        assert_eq!(
            [points[0], changes[0]],
            [expected_points, expected_changes],
            "{route}: the resumed run must start from the checkpoint's counts"
        );
        first = 1;
    }
    for (index, &time) in result.time.iter().enumerate().skip(first) {
        let above = sense[index] > vth;
        if above != was_above {
            expected_changes += 1.0;
        }
        was_above = above;
        expected_points += 1.0;
        assert!(
            (points[index] - expected_points).abs() < 1.0e-9,
            "{route}: t={time:e}: accepted point {index} read points={} where only \
             {expected_points} points were accepted",
            points[index]
        );
        assert!(
            (changes[index] - expected_changes).abs() < 1.0e-9,
            "{route}: t={time:e}: changes={} but the accepted sense waveform crossed \
             {expected_changes} times",
            changes[index]
        );
    }
    expected_changes
}

#[test]
fn retained_variables_count_accepted_points_and_ignore_a_rejected_trial() {
    let model = write_model("retained_counter_rejected", RETAINED_COUNTER);
    let guard = write_model(
        "retained_counter_guard",
        r#"
module retained_counter_guard(p, n);
    inout p, n; electrical p, n;
    analog I(p,n) <+ 1.0e-3*ln(V(p,n) + 0.1);
endmodule
"#,
    );
    // The guard is the fixture of
    // `a_nonfinite_verilog_a_transient_trial_is_rejected_and_the_step_retried`:
    // the first trial spans the whole 1 fs edge, its Newton iterate leaves the
    // logarithm's domain, and the step is cut. At that rejected trial `sense`
    // already sits at -5 V, below the threshold, so a candidate that leaked
    // would count a crossing the accepted waveform does not have yet.
    let deck = format!(
        "* retained variables across a rejected trial\n\
         V1 sense 0 PULSE(0 -5 0 1e-15 1e-15 1 2)\n\
         R1 sense p 1k\n\
         XG p 0 retained_counter_guard\n\
         X1 sense points changes va_retained_counter vth=-2\n\
         .va \"{}\" va_retained_counter\n\
         .va \"{}\" retained_counter_guard\n\
         .end\n",
        deck_path(&model),
        deck_path(&guard)
    );
    let netlist = Netlist::parse(&deck).expect("parse");
    let result = Engine::new(SimulationConfig {
        transient_initial_timestep: Some(1.0e-9),
        ..Default::default()
    })
    .run_tran(&netlist, 3.0e-9, 1.0e-9)
    .expect("a rejected trial must not fail the run");
    assert!(
        result.time.get(1).copied().unwrap_or(1.0) < 5.0e-16,
        "the fixture must reject its first trial: {:?}",
        &result.time[..result.time.len().min(4)]
    );
    let changes = assert_counter_follows_accepted_points(&result, -2.0, "rejected trial", None);
    // Above the threshold at the operating point, below it after the edge.
    assert_eq!(changes, 2.0);

    let _ = std::fs::remove_file(model);
    let _ = std::fs::remove_file(guard);
}

fn retained_counter_rc_deck(model: &std::path::Path) -> Netlist {
    let deck = format!(
        "* retained variables on an adaptive RC run\n\
         V1 in 0 PULSE(0 1 2n 1n 1n 3n 10n)\n\
         R1 in sense 1k\n\
         C1 sense 0 1p\n\
         X1 sense points changes va_retained_counter vth=0.5\n\
         .va \"{}\" va_retained_counter\n\
         .end\n",
        deck_path(model)
    );
    Netlist::parse(&deck).expect("parse")
}

#[test]
fn retained_variables_count_the_crossings_of_an_adaptive_run() {
    let model = write_model("retained_counter_rc", RETAINED_COUNTER);
    let netlist = retained_counter_rc_deck(&model);
    let result = Engine::default()
        .run_tran(&netlist, 40.0e-9, 0.5e-9)
        .expect("adaptive counter run");
    // Four pulses, each crossing the threshold once up and once down.
    assert_eq!(
        assert_counter_follows_accepted_points(&result, 0.5, "adaptive", None),
        8.0
    );

    let _ = std::fs::remove_file(model);
}

/// A checkpoint carries retained values exactly. The resumed run starts from
/// the segment's last counts, adds one point per accepted point from there,
/// and sees the same crossings as an unsegmented run. A resume that lost the
/// state would restart `points` at one, and would count a spurious change
/// wherever `sense` sits above the threshold at the seam.
#[test]
fn retained_variables_resume_from_a_checkpoint_with_their_accepted_values() {
    let model = write_model("retained_counter_checkpoint", RETAINED_COUNTER);
    let netlist = retained_counter_rc_deck(&model);
    let engine = Engine::default();
    let continuous = engine
        .run_tran(&netlist, 40.0e-9, 0.5e-9)
        .expect("continuous counter run");
    let crossings = assert_counter_follows_accepted_points(&continuous, 0.5, "continuous", None);
    // The first seam sits on a pulse's high plateau, the second between pulses.
    for checkpoint_time in [5.0e-9, 19.0e-9] {
        let (segment, checkpoint) = engine
            .run_tran_checkpointed_with_abort(
                &netlist,
                checkpoint_time,
                0.5e-9,
                &rspice_core::NoAbort,
            )
            .expect("counter checkpoint segment");
        let checkpoint = checkpoint.into_checkpoint().unwrap();
        assert_counter_follows_accepted_points(&segment, 0.5, "segment", None);
        let serialized = TransientCheckpoint::from_text(&checkpoint.to_text())
            .expect("retained Verilog-A state survives portable text");
        let (resumed, _) = engine
            .run_tran_resume_with_abort(
                &netlist,
                &serialized,
                40.0e-9,
                0.5e-9,
                &rspice_core::NoAbort,
            )
            .expect("counter resumes");
        assert_eq!(
            assert_counter_follows_accepted_points(&resumed, 0.5, "resumed", Some(&segment)),
            crossings,
            "a resume at {checkpoint_time:e} must see the unsegmented run's crossings"
        );
    }

    let _ = std::fs::remove_file(model);
}

#[test]
fn a_retained_sample_and_hold_keeps_its_sample_between_clock_pulses() {
    let model = write_model(
        "retained_hold",
        r#"
`include "disciplines.vams"
module va_retained_hold(in_node, clk, out_node);
    inout in_node, clk, out_node;
    electrical in_node, clk, out_node;
    real held;
    analog begin
        if (V(clk) > 0.5)
            held = V(in_node);
        V(out_node) <+ held;
    end
endmodule
"#,
    );
    let deck = format!(
        "* retained sample and hold\n\
         V1 in 0 SIN(0 1 70meg)\n\
         V2 clk 0 PULSE(0 1 1n 0.1n 0.1n 1n 5n)\n\
         X1 in clk out va_retained_hold\n\
         .va \"{}\" va_retained_hold\n\
         .end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).expect("parse");
    let result = Engine::default()
        .run_tran(&netlist, 30.0e-9, 0.2e-9)
        .expect("sample-and-hold run");
    let input = node_series(&result.node_names, &result.voltages, "in");
    let clock = node_series(&result.node_names, &result.voltages, "clk");
    let output = node_series(&result.node_names, &result.voltages, "out");
    let mut sampled = 0.0;
    let mut held_points = 0;
    for (index, &time) in result.time.iter().enumerate() {
        if clock[index] > 0.5 {
            sampled = input[index];
        } else {
            held_points += 1;
        }
        assert!(
            (output[index] - sampled).abs() < 1.0e-9,
            "t={time:e}: out={} but the last accepted sample was {sampled}",
            output[index]
        );
    }
    assert!(
        held_points > 10,
        "the clock must spend accepted points low: {held_points}"
    );
    let holds = output
        .windows(2)
        .zip(clock.windows(2))
        .filter(|(out, clk)| clk[0] > 0.5 && clk[1] <= 0.5 && out[1].abs() > 1.0e-3)
        .count();
    assert!(
        holds >= 4,
        "the fixture must hold a nonzero sample after each pulse: {holds}"
    );

    let _ = std::fs::remove_file(model);
}

/// `.ic` and `.nodeset` reach a Verilog-A module's internal node under either
/// spelling the output publishes it by.
///
/// The module's internal node `x` is a 1 kOhm, 1 nF RC to ground, published as
/// `v(x1.x)`. `.ic v(x1.x)=0.5` was dropped at parse time ("ignored undefined
/// node(s): X1.X"), because the node exists only once the module is compiled,
/// and the run started from 0 V. It now starts at 0.5 V and decays as
/// `0.5 e^(-t / 1 us)`, as the same RC in a deck subcircuit does.
#[test]
fn startup_cards_reach_a_verilog_a_internal_node_under_both_spellings() {
    let model = write_model(
        "internal_ic",
        "`include \"disciplines.vams\"\n\
         module icm(p, o); inout p; output o; electrical p, o, x;\n\
         analog begin\n\
         \x20 I(x) <+ V(x) / 1k + ddt(1n * V(x));\n\
         \x20 I(p) <+ V(p) / 1k;\n\
         \x20 V(o) <+ V(x);\n\
         end\n\
         endmodule\n",
    );
    for spelling in ["x1.x", "x1:x"] {
        let netlist = Netlist::parse(&format!(
            "* internal-node startup cards\n\
             x1 p o icm\n\
             .va \"{}\" icm\n\
             .ic v({spelling})=0.5\n\
             .nodeset v({spelling})=0.5\n\
             .end\n",
            deck_path(&model)
        ))
        .expect("parse");
        assert!(
            !netlist
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("undefined node")),
            "{spelling}: the internal node is not undefined: {:?}",
            netlist.diagnostics
        );
        let result = Engine::default()
            .run_tran(&netlist, 5e-6, 10e-9)
            .unwrap_or_else(|error| panic!("{spelling}: {error}"));
        let x = result
            .try_voltage_waveform_named("x1.x")
            .unwrap_or_else(|| panic!("{spelling}: v(x1.x) is published"));
        for (time, voltage) in result.time.iter().zip(x) {
            let expected = 0.5 * (-time / 1e-6).exp();
            assert!(
                (voltage - expected).abs() <= 2e-3,
                "{spelling}: v(x1.x) at {time:e} is {voltage}, expected {expected}"
            );
        }
    }
    let _ = std::fs::remove_file(model);
}

/// A startup card naming a node a compiled module does not have still warns.
///
/// Parse time keeps `.ic v(xmis.y)` because `xmis` is a Verilog-A instance
/// whose internal nodes exist only once the module is compiled; the module
/// has `x`, not `y`. The build, which has compiled it, warns that the card
/// was ignored, as parse time does for any other undefined node, while the
/// card on `x` applies without a warning.
#[test]
fn a_startup_card_on_a_missing_verilog_a_internal_node_warns() {
    let model = write_model(
        "internal_ic_missing",
        "`include \"disciplines.vams\"\n\
         module icmis(p, o); inout p; output o; electrical p, o, x;\n\
         analog begin\n\
         \x20 I(x) <+ V(x) / 1k + ddt(1n * V(x));\n\
         \x20 I(p) <+ V(p) / 1k;\n\
         \x20 V(o) <+ V(x);\n\
         end\n\
         endmodule\n",
    );
    let netlist = Netlist::parse(&format!(
        "* misspelled internal-node startup cards\n\
         xmis p o icmis\n\
         .va \"{}\" icmis\n\
         .ic v(xmis.x)=0.5 v(xmis.y)=0.5\n\
         .nodeset v(xmis:y)=0.25\n\
         .end\n",
        deck_path(&model)
    ))
    .expect("parse");
    let before = warnings_mentioning("XMIS.");
    let result = Engine::default()
        .run_tran(&netlist, 1e-6, 10e-9)
        .expect("transient");
    let warnings = warnings_mentioning("XMIS.")
        .into_iter()
        .skip(before.len())
        .collect::<Vec<_>>();
    assert_eq!(
        warnings,
        [
            ".IC ignored undefined node(s): XMIS.Y",
            ".NODESET ignored undefined node(s): XMIS.Y"
        ],
        "the cards on the missing node warn, once each"
    );
    let x = result
        .try_voltage_waveform_named("xmis.x")
        .expect("v(xmis.x) is published");
    assert!(
        (x[0] - 0.5).abs() <= 1e-9,
        "the card on the existing node applies: v(xmis.x) starts at {}",
        x[0]
    );
    let _ = std::fs::remove_file(model);
}

/// A node a Verilog-A module drives is not reported as floating, and a
/// topology warning prints once per run.
///
/// `V(o) <+ x` holds the module's output from ground, but the deck's DC
/// topology walk cannot see inside the module, so with any grounded element
/// in the deck it warned "Voltage Node (VO4OUT) does not have a DC path to
/// ground". Every topology warning also printed twice, because the result's
/// topology fingerprint rebuilds the circuit after the run. A floating
/// capacitor midpoint is still reported, once.
#[test]
fn a_verilog_a_driven_node_is_not_reported_floating_and_warnings_print_once() {
    let model = write_model(
        "driven_output",
        "`include \"disciplines.vams\"\n\
         module vo4(in, o); input in; output o; electrical in, o;\n\
         real x;\n\
         analog begin @(cross(V(in) - 0.5, +1)) x = 1; V(o) <+ x; end\n\
         endmodule\n",
    );
    let netlist = Netlist::parse(&format!(
        "* module output beside a floating capacitor midpoint\n\
         .va \"{}\" vo4\n\
         v1 in 0 sin(0 1 1k)\n\
         xvo in vo4out vo4\n\
         c1 in vo4mid 1n\n\
         c2 vo4mid 0 1n\n\
         .end\n",
        deck_path(&model)
    ))
    .expect("parse");
    let before = warnings_mentioning("VO4").len();
    let engine = Engine::default();
    let result = engine.run_tran(&netlist, 1e-3, 10e-6).expect("transient");
    rspice_core::execution::topology_fingerprint(&engine, &netlist)
        .expect("the result's topology fingerprint");
    let warnings = warnings_mentioning("VO4")
        .into_iter()
        .skip(before)
        .collect::<Vec<_>>();
    assert_eq!(
        warnings,
        ["Voltage Node (VO4MID) does not have a DC path to ground"],
        "only the capacitor midpoint is reported, once"
    );
    let output = result
        .try_voltage_waveform_named("vo4out")
        .expect("v(vo4out) is published");
    let last = output.last().copied().expect("samples");
    assert!((last - 1.0).abs() <= 1e-9, "the crossing set x = 1: {last}");
    let _ = std::fs::remove_file(model);
}

/// A module's branch between two of its terminals connects those two, and a
/// terminal it only reads not at all. A pair of nodes that has nothing else
/// to ground is measured from one of them, and `V(on) <+` beside the pair
/// holds it from ground.
#[test]
fn a_pair_of_nodes_a_module_drives_against_each_other_is_isolated() {
    for (held, isolated) in [("", true), ("V(on) <+ 1.0;", false)] {
        let model = write_model(
            "isolated_pair",
            &format!(
                "`include \"disciplines.vams\"\n\
                 module pair(in, op, on); inout in, op, on; electrical in, op, on;\n\
                 analog begin V(op, on) <+ 2.0 * V(in); {held} end\n\
                 endmodule\n"
            ),
        );
        let deck = format!(
            "* module with a pair of outputs\n\
             .va \"{}\" pair\n\
             v1 in 0 sin(0 1 1k)\n\
             xp in iso_p iso_n pair\n\
             r1 iso_p iso_n 1k\n\
             c1 iso_p iso_n 1n\n\
             .end\n",
            deck_path(&model)
        );
        let netlist = Netlist::parse(&deck).expect("parse");
        let before = warnings_mentioning("ISO_").len();
        let result = Engine::default()
            .run_tran(&netlist, 1e-3, 10e-6)
            .unwrap_or_else(|error| panic!("{held}: {error}"));
        let warnings = warnings_mentioning("ISO_").split_off(before);
        assert_eq!(
            warnings,
            if isolated {
                vec!["Nodes ISO_P, ISO_N have no connection to ground; V(ISO_P) is taken as 0 V."]
            } else {
                Vec::new()
            },
            "{held}"
        );
        let [input, p, n] = ["in", "iso_p", "iso_n"].map(|node| {
            result
                .try_voltage_waveform_named(node)
                .expect("node voltage")
        });
        for ((input, p), n) in input.iter().zip(p).zip(n) {
            assert!(
                (p - n - 2.0 * input).abs() < 1e-9,
                "{held}: {p} {n} {input}"
            );
            let (level, expected) = if isolated { (*p, 0.0) } else { (*n, 1.0) };
            assert!((level - expected).abs() < 1e-9, "{held}: {level}");
        }
        let _ = std::fs::remove_file(model);
    }
}

/// The value at `time` on the run's piecewise-linear trace, as `.meas FIND AT`
/// reads it.
fn trace_at(times: &[f64], values: &[f64], time: f64) -> f64 {
    let index = times.partition_point(|&sample| sample <= time);
    if index == 0 {
        return values[0];
    }
    if index == times.len() {
        return values[index - 1];
    }
    let (t0, t1) = (times[index - 1], times[index]);
    let fraction = (time - t0) / (t1 - t0);
    values[index - 1] + fraction * (values[index] - values[index - 1])
}

/// A 10 ps pulse would fit between accepted points without the delayed
/// breakpoints. Isolate each expression so a correct site cannot supply
/// missing breakpoints for another one.
fn assert_absdelay_pulse(name: &str, expression: &str) -> rspice_core::engine::TransientResult {
    let model = write_model(
        name,
        &format!(
            "module {name}(q,p,en);
             inout q,p,en;
             electrical q,p,en;
             analog V(q) <+ {expression};
             endmodule"
        ),
    );
    let netlist = Netlist::parse(&format!(
        "* guarded transport delay\n\
         X1 q p en {name}\n\
         Vp p 0 PWL(0 0 1.125n 0 1.130n 1 1.135n 0 2n 0)\n\
         Ven en 0 1\n\
         R1 q 0 1k\n\
         .va \"{}\" {name}\n.end\n",
        deck_path(&model)
    ))
    .unwrap();
    let result = Engine::default().run_tran(&netlist, 2e-9, 1e-9).unwrap();
    let q = node_series(&result.node_names, &result.voltages, "q");
    for (time, expected) in [(1.425e-9, 0.), (1.430e-9, 1.), (1.435e-9, 0.)] {
        assert!(
            result.time.iter().any(|&t| (t - time).abs() < 1e-21),
            "{expression} missed {time:e}: {:?}",
            result.time
        );
        let actual = trace_at(&result.time, q, time);
        assert!(
            (actual - expected).abs() < 1e-9,
            "{expression} at {time:e}: {actual}"
        );
    }
    let _ = std::fs::remove_file(model);
    result
}

#[test]
fn absdelay_feedback_keeps_the_echo_of_a_real_input_corner() {
    let result = assert_absdelay_pulse("delay_feedback", "absdelay(V(p)+0.5*V(q),300p)");
    let q = node_series(&result.node_names, &result.voltages, "q");
    for (time, expected) in [(1.725e-9, 0.), (1.730e-9, 0.5), (1.735e-9, 0.)] {
        let actual = trace_at(&result.time, q, time);
        assert!(
            (actual - expected).abs() < 1e-9,
            "feedback at {time:e}: {actual}"
        );
    }
}

#[test]
fn absdelay_preserves_each_conditional_signal_arm() {
    assert_absdelay_pulse("delay_then", "absdelay(V(en)>0.5 ? V(p) : 0, 300p)");
    assert_absdelay_pulse("delay_else", "absdelay(V(en)<0.5 ? 0 : V(p), 300p)");
    assert_absdelay_pulse(
        "delay_nested",
        "absdelay(2*(V(en)<0.5 ? 0 : V(en)>0.5 ? V(p) : 0)/2, 300p)",
    );
}

#[test]
fn absdelay_parameter_guard_is_local_to_each_instance() {
    let model = write_model(
        "gated_delay",
        "module gated_delay(q,p); inout q,p; electrical q,p;
         parameter real k=0;
         analog V(q) <+ absdelay(k>0 ? V(p) : 0, 300p); endmodule",
    );
    let deck = Netlist::parse(&format!(
        "* opposite guards on one compiled model\n\
         X1 a p gated_delay k=0\nX2 b p gated_delay k=1\n\
         R1 a 0 1k\nR2 b 0 1k\n\
         Vp p 0 PWL(0 0 1.125n 0 1.130n 1 1.135n 0 2n 0)\n\
         .va \"{}\" gated_delay\n.end\n",
        deck_path(&model)
    ))
    .unwrap();
    let result = Engine::default().run_tran(&deck, 2e-9, 1e-9).unwrap();
    let a = node_series(&result.node_names, &result.voltages, "a");
    let b = node_series(&result.node_names, &result.voltages, "b");
    assert!(a.iter().all(|v| v.abs() < 1e-9));
    assert!((trace_at(&result.time, b, 1.430e-9) - 1.).abs() < 1e-9);
    let _ = std::fs::remove_file(model);
}

#[test]
fn absdelay_samples_a_changing_enable_at_the_input_time() {
    let model = write_model(
        "enabled_pulses",
        "module enabled_pulses(q,p,en); inout q,p,en; electrical q,p,en;
         analog V(q) <+ absdelay(V(en)>0.5 ? V(p) : 0, 300p); endmodule",
    );
    // Only the first triangle is enabled. At the two arrival times the
    // enable has the opposite value to the one at the corresponding input.
    let deck = Netlist::parse(&format!(
        "* changing enable\nX1 q p en enabled_pulses\nR1 q 0 1k\n\
         Vp p 0 PWL(0 0 0.995n 0 1n 1 1.005n 0 1.495n 0 1.5n 1 1.505n 0 2n 0)\n\
         Ven en 0 PWL(0 1 1.1n 1 1.11n 0 1.6n 0 1.61n 1)\n\
         .va \"{}\" enabled_pulses\n.end\n",
        deck_path(&model)
    ))
    .unwrap();
    let result = Engine::default().run_tran(&deck, 2e-9, 1e-9).unwrap();
    let q = node_series(&result.node_names, &result.voltages, "q");
    assert!((trace_at(&result.time, q, 1.3e-9) - 1.).abs() < 1e-9);
    for (&t, &value) in result.time.iter().zip(q) {
        if t > 1.4e-9 {
            assert!(value.abs() < 1e-9, "spurious output {value} at {t}");
        }
    }
    let _ = std::fs::remove_file(model);
}

#[test]
fn absdelay_selects_the_duration_from_the_dc_guard() {
    assert_absdelay_pulse(
        "delay_dc_true",
        "absdelay(V(p), V(en)>0.5 ? 300p : 100p, 500p)",
    );
    assert_absdelay_pulse(
        "delay_dc_false",
        "absdelay(V(p), V(en)<0.5 ? 100p : 300p, 500p)",
    );
    assert_absdelay_pulse(
        "delay_dc_nested",
        "absdelay(V(p), V(en)==1 ? (V(en)>0 ? 300p : 200p) : 100p, 500p)",
    );
}

#[test]
fn absdelay_siblings_do_not_reschedule_each_other_on_a_plateau() {
    for (name, expression, between) in [
        ("delay_pair", "absdelay(y,100p)+absdelay(y,107p)", 1.),
        (
            "delay_guarded_pair",
            "absdelay(y>0 ? 1 : 0,100p)+absdelay(y,107p)",
            1.,
        ),
        (
            "delay_coincident",
            "absdelay(absdelay(y,100p),7p)+absdelay(y,107p)",
            0.,
        ),
    ] {
        let model = write_model(
            name,
            &format!(
                "module {name}(q);
                 inout q; electrical q; integer y;
                 analog begin
                   @(timer(1n)) y=1;
                   V(q) <+ {expression};
                 end
                 endmodule"
            ),
        );
        let netlist = Netlist::parse(&format!(
            "* two transports of the same event\nX1 q {name}\nR1 q 0 1k\n.va \"{}\" {name}\n.end\n",
            deck_path(&model)
        ))
        .unwrap();
        let result = Engine::default().run_tran(&netlist, 15e-9, 1e-9).unwrap();
        let q = node_series(&result.node_names, &result.voltages, "q");
        for (time, expected) in [
            (1.099e-9, 0.),
            (1.104e-9, between),
            (1.110e-9, 2.),
            (15e-9, 2.),
        ] {
            let actual = trace_at(&result.time, q, time);
            assert!(
                (actual - expected).abs() < 1e-9,
                "{name} at {time:e}: {actual}"
            );
        }
        assert!(
            result.time.len() < 200,
            "{name} scheduled {} points",
            result.time.len()
        );
        let _ = std::fs::remove_file(model);
    }
}

const EVENT_STEP_MODEL: &str = r#"
`include "disciplines.vams"
module va_event_step(a, ti, tr, ad);
    output a, ti, tr, ad;
    electrical a, ti, tr, ad;
    real x;
    analog begin
        @(initial_step) x = 0;
        @(timer(500e-6)) x = 1;
        V(a) <+ x;
        V(ti) <+ idt(x, 0) * 1e3;
        V(tr) <+ transition(x, 0, 100u);
        V(ad) <+ absdelay(x, 50u);
    end
endmodule
"#;

fn event_step_deck(model: &std::path::Path) -> Netlist {
    let deck = format!(
        "* an analog event's step takes effect at its instant\n\
         X1 a ti tr ad va_event_step\n\
         R1 a c 1k\n\
         C1 c 0 100n\n\
         .va \"{}\" va_event_step\n\
         .end\n",
        deck_path(model)
    );
    Netlist::parse(&deck).expect("parse event-step deck")
}

/// A value an analog event assigns acts from the event's instant, as a
/// digital reg's step does: the point at the event solves the left limit, the
/// new value is solved one edge completion (1 ps) later, and every operator
/// sees a step there. `V(a) <+ x` into 1 kOhm and 100 nF, with x set to 1 by
/// a timer at 500 us, against the closed forms: the capacitor 0 at 500 us and
/// 1 - exp(-1) at 600 us; idt(x)·1e3 0 and 0.1; transition(x, 0, 100u) 0 and
/// 0.5 at 550 us; absdelay(x, 50u) 0 at 549.999 us and 1 at 550.001 us.
#[test]
fn an_analog_event_takes_effect_at_its_instant() {
    let model = write_model("event_step", EVENT_STEP_MODEL);
    let netlist = event_step_deck(&model);
    let result = Engine::default()
        .run_tran(&netlist, 1.0e-3, 1.0e-6)
        .expect("event-step transient run");
    let series = |name: &str| node_series(&result.node_names, &result.voltages, name);
    let (a, c, ti, tr, ad) = (
        series("a"),
        series("c"),
        series("ti"),
        series("tr"),
        series("ad"),
    );
    let times = &result.time;
    let event = times
        .iter()
        .position(|&time| time == 500.0e-6)
        .unwrap_or_else(|| panic!("no point at the timer: {times:?}"));
    // The point at the event is the left limit.
    assert_eq!(a[event], 0.0, "V(a) at the event");
    assert_eq!(c[event], 0.0, "the capacitor at the event");
    assert_eq!(ti[event], 0.0, "idt at the event");
    // The step is solved one edge completion later.
    let completion = times[event + 1] - times[event];
    assert!(
        completion > 0.0 && completion <= 1.0e-12 * (1.0 + 1.0e-9),
        "the step completes within 1 ps: {completion:e}"
    );
    assert_eq!(a[event + 1], 1.0, "V(a) after the completion");
    let close = |actual: f64, expected: f64, tolerance: f64, what: &str| {
        assert!(
            (actual - expected).abs() <= tolerance,
            "{what}: {actual:.9e}, expected {expected:.9e}"
        );
    };
    let arrival = times
        .iter()
        .position(|&time| time == 550.0e-6)
        .unwrap_or_else(|| panic!("no point at the delayed arrival: {times:?}"));
    // The delayed arrival at 550 us and the transition's end at 600 us are
    // events too, and the steps that land on them hold nothing of the change,
    // so they keep order two. A trapezoidal step h leaves the capacitor
    // (h / RC)^3 / 12 of what it still has to charge out, and a backward Euler
    // step (h / RC)^2 / 2. Only the two steps that leave an event, its
    // completion and the one after, are of order one. The sum over the steps
    // taken is about 3.2e-6 at 600 us; landing on either event at order one
    // would add 1e-5.
    let left_out: f64 = times
        .windows(2)
        .enumerate()
        .skip(event)
        .take_while(|(_, step)| step[1] <= 600.0e-6)
        .map(|(from, step)| {
            let h = (step[1] - step[0]) / 1.0e-4;
            if [event, arrival]
                .iter()
                .any(|&at| from == at || from == at + 1)
            {
                h.powi(2) / 2.0
            } else {
                h.powi(3) / 12.0
            }
        })
        .sum();
    close(
        trace_at(times, c, 600.0e-6),
        1.0 - (-1.0f64).exp(),
        left_out * (-1.0f64).exp(),
        "capacitor at 600 us",
    );
    close(trace_at(times, ti, 600.0e-6), 0.1, 1.0e-9, "idt at 600 us");
    close(
        trace_at(times, tr, 550.0e-6),
        0.5,
        1.0e-9,
        "transition at 550 us",
    );
    close(
        trace_at(times, ad, 549.999e-6),
        0.0,
        0.0,
        "absdelay before arrival",
    );
    close(
        trace_at(times, ad, 550.001e-6),
        1.0,
        0.0,
        "absdelay after arrival",
    );
    assert_eq!(ad[arrival], 0.0, "the arrival solves its left limit");

    let _ = std::fs::remove_file(model);
}

/// Producers of analog events whose change waits for the step that leaves
/// their instant, each at an instant of its own. V(in) is time over 100 us.
const LEFT_LIMIT_EVENTS: &str = r#"
`include "disciplines.vams"
module va_left_limit(in, timed, crossed, passed, ramp, slewed, caught, sampled, delayed, compared, late);
  input in;
  output timed, crossed, passed, ramp, slewed, caught, sampled, delayed, compared, late;
  electrical in, timed, crossed, passed, ramp, slewed, caught, sampled, delayed, compared, late;
  real t, c, a, x, y, l;
  analog begin
    @(timer(10u)) t = 1;
    @(cross(V(in) - 0.15, +1)) c = 1;
    @(above(V(in) - 0.2)) a = 1;
    @(timer(25u)) x = 1;
    @(cross(V(in) - 0.6, +1)) ;
    y = V(in) > 0.6;
    @(timer(65u)) l = 1;
    @(timer(68u)) ;
    V(timed) <+ t;
    V(crossed) <+ c;
    V(passed) <+ a;
    V(ramp) <+ transition(x, 5u, 10u);
    V(slewed) <+ slew(x, 100k, -100k);
    V(caught) <+ slew(x * (1 - (V(in) - 0.25) * 4.0 / 3.0), 20k, -20k);
    V(sampled) <+ zi_nd(V(in), {1.0}, {1.0}, 45u, 3u, 0);
    V(delayed) <+ absdelay(x, 25u);
    V(compared) <+ transition(y, 0, 3u);
    V(late) <+ l;
  end
endmodule
"#;

/// A step that lands on an analog event is solved at order two where the
/// landing solve still holds the value from before the event, and at order one
/// where it can already hold the event's change, which the trapezoidal rule
/// would average into the interval and carry on past it. Of two events at one
/// instant the more cautious decides.
///
/// Read the order at left limits off a resistor and capacitor beside the
/// modules. Over a step h the backward Euler rule leaves 1 / (1 + h/RC) of
/// the charge still to come and the trapezoidal rule (1 - h/2RC) / (1 + h/2RC).
/// For an in-place change, read it off the current into a known capacitance.
#[test]
fn a_step_onto_an_analog_event_drops_its_order_only_where_the_event_can_act_in_it() {
    // Producers whose change is in the landing solve, and when they act.
    let in_place = [
        (
            // Beside the timer `late` waits for.
            "timed_condition",
            65.0e-6,
            "@(timer(65u)) ;\n V(out) <+ ($abstime >= 65u) ? 1 : 0;",
        ),
        (
            // Its crossing is a few ulps before the timer of the other module
            // at 68 us, so only the solve that lands there finds it.
            "found_crossing",
            68.0e-6,
            "@(cross(V(in) - 0.679999999999999, +1)) ;\n \
             V(out) <+ (V(in) > 0.679999999999999) ? 1 : 0;",
        ),
        (
            "comparator",
            72.0e-6,
            "@(cross(V(in) - 0.72, +1)) ;\n V(out) <+ (V(in) > 0.72) ? 1 : 0;",
        ),
        (
            "last_crossing",
            77.0e-6,
            "@(cross(V(in) - 0.77, +1)) ;\n V(out) <+ last_crossing(V(in) - 0.77, +1) > 0;",
        ),
        (
            "instant_ramp",
            80.0e-6,
            "@(timer(70u)) x = 1;\n V(out) <+ transition(x, 10u);",
        ),
        (
            "instant_sample",
            85.0e-6,
            "x = zi_nd(V(in) > 0.8, {1.0}, {1.0}, 85u, 0, 0);\n V(out) <+ x;",
        ),
        ("final_step", 95.0e-6, "@(final_step) x = 1;\n V(out) <+ x;"),
    ];
    let mut files = vec![write_model("left_limit_events", LEFT_LIMIT_EVENTS)];
    let mut deck = format!(
        "* steps onto analog events\n\
         Vin in 0 PWL(0 0 100u 1)\n\
         Vs s 0 PWL(0 0 1u 1)\n\
         Rq s q 1k\n\
         Cq q 0 20n\n\
         X1 in timed crossed passed ramp slewed caught sampled delayed compared late va_left_limit\n\
         .va \"{}\" va_left_limit\n",
        deck_path(&files[0])
    );
    for (name, _, body) in in_place {
        // The directive leaves a `transition` without times no duration.
        let file = write_model(
            &format!("in_place_{name}"),
            &format!(
                "`include \"disciplines.vams\"\n`default_transition 0\n\
                 module va_{name}(in, out);\n input in; output out;\n electrical in, out;\n \
                 real x;\n analog begin\n {body}\n end\nendmodule\n"
            ),
        );
        deck.push_str(&format!(
            "X{name} in {name} va_{name}\n.va \"{}\" va_{name}\n\
             Vsense_{name} {name} sense_{name} 0\nCsense_{name} sense_{name} 0 1f\n",
            deck_path(&file)
        ));
        files.push(file);
    }
    deck.push_str(".end\n");
    let netlist = Netlist::parse(&deck).expect("parse event landing deck");
    let result = Engine::default()
        .run_tran(&netlist, 95.0e-6, 1.0e-6)
        .expect("event landing transient run");
    for file in files {
        let _ = std::fs::remove_file(file);
    }

    let times = &result.time;
    let charge = node_series(&result.node_names, &result.voltages, "q");
    // Whether the step onto `instant` was of order two, and `node` before the
    // landing and at it.
    let landing = |node: &str, instant: f64| {
        // A crossing is landed a few ulps past its root and a slew ends an
        // edge completion late.
        let at = times
            .iter()
            .position(|&time| (time - instant).abs() <= 2.0e-12)
            .unwrap_or_else(|| panic!("{node}: no point at {instant:e}: {times:?}"));
        let step = (times[at] - times[at - 1]) / 2.0e-5;
        let left = (1.0 - charge[at]) / (1.0 - charge[at - 1]);
        let euler = (left - 1.0 / (1.0 + step)).abs();
        let trapezoid = (left - (1.0 - 0.5 * step) / (1.0 + 0.5 * step)).abs();
        assert!(
            euler.min(trapezoid) <= 1.0e-3 * euler.max(trapezoid),
            "{node}: a step of {step:e} RC follows neither rule: {euler:e}, {trapezoid:e}"
        );
        let output = node_series(&result.node_names, &result.voltages, node);
        (trapezoid < euler, output[at - 1], output[at])
    };

    for (node, instant, value) in [
        ("timed", 10.0e-6, 0.0),
        ("crossed", 15.0e-6, 0.0),
        ("passed", 20.0e-6, 0.0),
        ("ramp", 30.0e-6, 0.0),
        ("slewed", 35.0e-6, 1.0),
        ("ramp", 40.0e-6, 1.0),
        ("sampled", 45.0e-6, 0.0),
        ("delayed", 50.0e-6, 0.0),
        // Its input falls towards it: they meet at 0.6 V.
        ("caught", 55.0e-6, 0.6),
        ("compared", 60.0e-6, 0.0),
    ] {
        let (order_two, _, at) = landing(node, instant);
        assert!(order_two, "{node} at {instant:e}: dropped to order one");
        assert!(
            (at - value).abs() <= 1.0e-6,
            "{node} at {instant:e}: {at}, expected {value}"
        );
    }
    for (name, instant, _) in in_place {
        // A near-side verification point can precede the crossing by
        // attoseconds. The RC voltage cannot distinguish the orders on
        // that interval. At the actual 1 V step, I*h/C is 1 with backward
        // Euler and 2 with trapezoidal integration, even on the tiny step.
        let output = node_series(&result.node_names, &result.voltages, name);
        let at = output.iter().position(|&v| v != 0.0).expect(name);
        assert!(at > 0, "{name} already high at startup");
        assert!(
            (times[at] - instant).abs() <= 2.0e-12,
            "{name}: {}",
            times[at]
        );
        assert_eq!((output[at - 1], output[at]), (0.0, 1.0), "{name}");
        if name == "found_crossing" {
            let input = node_series(&result.node_names, &result.voltages, "in");
            assert!(input[at - 1] <= 0.679999999999999 && input[at] > 0.679999999999999);
        }
        let current = node_series(
            &result.branch_names,
            &result.branch_currents,
            &format!("Vsense_{name}"),
        );
        assert_eq!(current[at - 1], 0.0, "{name}: current before the step");
        let jump = current[at] * result.step_sizes[at] / 1e-15;
        assert!(
            (jump - 1.0).abs() < 1e-8,
            "{name}: normalized current {jump}"
        );
    }
    let (_, _, late) = landing("late", 65.0e-6);
    assert_eq!(late, 0.0, "a timer's own value waits beside a condition's");
}

/// A run checkpointed before an analog event, at its instant (with the event
/// due but not yet acting), at its edge completion or after it resumes to the
/// uninterrupted run bit for bit, every accepted point of the suffix: the
/// event lane, the step the event left for the next trial (its transition
/// origin) and the delayed arrival all travel with the checkpoint. Each
/// checkpoint is captured inside the uninterrupted run, so observing it adds
/// no endpoint to the grid it is compared against.
#[test]
fn an_analog_event_survives_a_checkpoint_bit_identically() {
    use rspice_core::engine::TransientStartupMode;
    let model = write_model("event_step_checkpoint", EVENT_STEP_MODEL);
    let netlist = event_step_deck(&model);
    let engine = Engine::default();
    let stop = 700.0e-6;
    for split in [
        450.0e-6,
        500.0e-6,
        500.0e-6 + 1.0e-12,
        520.0e-6,
        550.0e-6,
        600.0e-6,
    ] {
        let (full, scheduled) = engine
            .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
                &netlist,
                stop,
                1.0e-6,
                TransientStartupMode::OperatingPoint,
                &[split],
                &NoAbort,
            )
            .expect("the uninterrupted run");
        assert_eq!(scheduled.len(), 1, "one checkpoint at {split:e}");
        let checkpoint = TransientCheckpoint::from_text(&scheduled[0].checkpoint.to_text())
            .expect("the event state survives portable text");
        let start = full
            .time
            .iter()
            .position(|time| time.to_bits() == checkpoint.time.to_bits())
            .expect("the checkpoint is an accepted point");
        let (resumed, _) = engine
            .run_tran_resume_with_abort(&netlist, &checkpoint, stop, 1.0e-6, &NoAbort)
            .expect("event-step resume");
        let bits = |values: &[f64]| {
            values
                .iter()
                .map(|value| value.to_bits())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            bits(&resumed.time),
            bits(&full.time[start..]),
            "the accepted grid differs after a checkpoint at {:e}",
            checkpoint.time
        );
        for (column, (actual, expected)) in resumed.voltages.iter().zip(&full.voltages).enumerate()
        {
            assert_eq!(
                bits(actual),
                bits(&expected[start..]),
                "column {column} differs after a checkpoint at {:e}",
                checkpoint.time
            );
        }
    }

    let _ = std::fs::remove_file(model);
}

/// The comparator idiom: "the event shall occur after the threshold crossing"
/// (VAMS-LRM 2.4 5.10.3.1), so inside a `cross` or `above` event the crossing
/// expression is on its far side and `V(in) > th` holds after a rising
/// crossing and fails after a falling one. A triangle through 0.5 V, whose
/// rising crossing lands exactly on a grid point.
///
/// Each crossing is first found by a trial past its root, which defers the
/// event, asks for the root and is rejected; the landing re-solves it. The
/// count proves the rejected trial left nothing behind: each crossing runs
/// its body once.
#[test]
fn a_crossing_event_reads_its_expression_past_the_threshold() {
    let model = write_model(
        "comparator_idiom",
        r#"
`include "disciplines.vams"
module va_comparator(in, qa, qb, e, n);
    input in;
    output qa, qb, e, n;
    electrical in, qa, qb, e, n;
    parameter real th = 0.5;
    real a, b, seen;
    integer k;
    analog begin
        @(initial_step) begin a = 0; b = 0; seen = 0; k = 0; end
        @(cross(V(in) - th, 0)) begin
            a = (V(in) > th) ? 1.0 : 0.0;
            seen = V(in) - th;
            k = k + 1;
        end
        @(above(V(in) - th)) b = (V(in) > th) ? 1.0 : 0.0;
        V(qa) <+ a;
        V(qb) <+ b;
        V(e) <+ seen * 1e9;
        V(n) <+ k;
    end
endmodule
"#,
    );
    for th in ["0.5", "0.31415926"] {
        let deck = format!(
            "* comparator idiom\n\
             V1 in 0 PWL(0 0 100n 1 200n 0)\n\
             X1 in qa qb e n va_comparator th={th}\n\
             .va \"{}\" va_comparator\n\
             .end\n",
            deck_path(&model)
        );
        let netlist = Netlist::parse(&deck).expect("parse comparator deck");
        let result = Engine::default()
            .run_tran(&netlist, 200.0e-9, 0.1e-9)
            .expect("comparator transient run");
        let series = |name: &str| node_series(&result.node_names, &result.voltages, name);
        let (qa, qb, e, n) = (series("qa"), series("qb"), series("e"), series("n"));
        let times = &result.time;
        assert_eq!(
            trace_at(times, qa, 99.0e-9),
            1.0,
            "th={th}: cross after the rise"
        );
        assert_eq!(
            trace_at(times, qb, 99.0e-9),
            1.0,
            "th={th}: above after the rise"
        );
        assert_eq!(
            trace_at(times, qa, 199.0e-9),
            0.0,
            "th={th}: cross after the fall"
        );
        assert_eq!(
            trace_at(times, n, 99.0e-9),
            1.0,
            "th={th}: one rising event"
        );
        assert_eq!(n[n.len() - 1], 2.0, "th={th}: one event per crossing");
        // Inside the falling event the expression is already negative.
        assert!(
            e[e.len() - 1] < 0.0,
            "th={th}: V(in) - th in the falling event: {}",
            e[e.len() - 1]
        );
        // Each event fires at a landing strictly past its root: the closed
        // forms th * 100 ns rising and 200 ns - th * 100 ns falling. The
        // event's own point reads the left limit and the count steps at the
        // completion 1 ps on, so the event is the point before `n` steps.
        // An off-grid root lands within the crossing's default tolerance, 64
        // ulps of the root. A root sitting exactly on an accepted grid point
        // has no interior to land in: the event fires at the first point the
        // solver can take past it, one floor (1e-20 s) on and rounded to a
        // representable instant, which is acceptable although wider than
        // that tolerance.
        let level: f64 = th.parse().expect("threshold");
        let roots = [level * 100.0e-9, 200.0e-9 - level * 100.0e-9];
        let events: Vec<f64> = (1..n.len())
            .filter(|&index| n[index] != n[index - 1])
            .map(|index| times[index - 1])
            .collect();
        assert_eq!(events.len(), 2, "th={th}: two event points: {events:?}");
        for (event, root) in events.into_iter().zip(roots) {
            let on_grid = times
                .iter()
                .any(|time| (time - root).abs() <= f64::EPSILON * root);
            let bound = if on_grid {
                rspice_veriloga_runtime::GENERATED_DDT_TIMESTEP_FLOOR + f64::EPSILON * root
            } else {
                64.0 * f64::EPSILON * root
            };
            assert!(
                event > root && event - root <= bound,
                "th={th}: the event at {event:e} for the root at {root:e} (on grid: {on_grid})"
            );
        }
    }

    let _ = std::fs::remove_file(model);
}

/// The shipped EKV 2.6 source with each `ddt` taking one physical
/// terminal's charge, as RSpice once shipped it: the contributions no longer
/// trade rows with `Mode`, so each site's own history integrates its row.
fn ekv26_per_terminal(source: &str) -> String {
    let edit = |text: String, old: &str, new: &str| {
        assert_eq!(text.matches(old).count(), 1, "the source has `{old}` once");
        text.replacen(old, new, 1)
    };
    let mut text = source.replace("\r\n", "\n");
    text = edit(
        text,
        "        ddt_QD = ddt(QD);\n        ddt_QS = ddt(QS);\n",
        "        ddt_QD = ddt((Mode == `FWD) ? QD : QS);\n\
         \x20       ddt_QS = ddt((Mode == `FWD) ? QS : QD);\n\
         \x20       I(db) <+ TYPE * ddt_QD;\n\
         \x20       I(sb) <+ TYPE * ddt_QS;\n",
    );
    for routed in [
        "            I(db) <+ TYPE * ddt_QD;         // wg 22/04/08 corrected for device TYPE\n",
        "            I(sb) <+ TYPE * ddt_QS;\n",
        "            I(sb) <+ TYPE * ddt_QD;         // wg 22/04/08 corrected for device TYPE\n",
        "            I(db) <+ TYPE * ddt_QS;\n",
    ] {
        text = edit(text, routed, "");
    }
    text
}

#[test]
fn switched_gain_cannot_inject_charge_from_a_constant_input() {
    for (case, task) in [
        ("plain", ""),
        ("printed", r#"@(final_step) $display("%g", rate);"#),
    ] {
        let model = write_model(
            &format!("switched_{case}"),
            &format!(
                "module switched(a,b,y); inout a,b,y; electrical a,b,y; real rate;
                 analog begin
                   rate=ddt(1p*V(a));
                   I(y)<+-((V(b)>0.5?1.0:0.0)*rate);
                   {task}
                 end endmodule"
            ),
        );
        for method in ["trap", "gear"] {
            let deck = format!(
                "* gate a constant derivative\n.va \"{}\" switched\n\
                 V1 a 0 1\nV2 b 0 PWL(0 0 2n 2)\nX1 a b y switched\nRy y 0 1k\n\
                 .options method={method}\n.tran 0.01n 2n 0 0.01n\n.end\n",
                deck_path(&model)
            );
            let result = Engine::default()
                .run_tran(&Netlist::parse(&deck).unwrap(), 2.0e-9, 1.0e-11)
                .unwrap_or_else(|err| panic!("{method} {case}: {err}"));
            let y = result.try_voltage_waveform_named("y").unwrap();
            assert!(!y.is_empty());
            for (&t, &v) in result.time.iter().zip(y) {
                assert!(v.abs() < 1e-8, "{method} {case}: V(y)={v} at {t}");
            }
        }
        let _ = std::fs::remove_file(model);
    }
}

#[test]
fn a_user_loaded_ekv_inverter_integrates_each_terminals_charge_through_its_mode_flips() {
    // The shipped EKV 2.6 source takes `ddt` of its effective drain's and
    // source's charges and routes them to the physical terminals by `Mode`.
    // The runtime route integrates each terminal row's summed charge, so the
    // source runs as its per-terminal edit does; integrating each operand's
    // history instead carried one terminal's charge into the other's current
    // at every flip and left V(out) 20 mV off at this step.
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let source =
        std::fs::read_to_string(root.join("models/veriloga/ekv26_2.6/ekv26_SDext_Verilog-A.va"))
            .expect("the shipped EKV 2.6 source");
    let routed = source.replacen(
        "module ekv_va(",
        "(* rspice_terminal_charges *) module ekv26_routed(",
        1,
    );
    assert_ne!(routed, source, "the source declares module ekv_va");
    let per_terminal =
        ekv26_per_terminal(&source).replacen("module ekv_va(", "module ekv26_per_terminal(", 1);
    let routed = write_model("ekv26_routed", &routed);
    let per_terminal = write_model("ekv26_per_terminal", &per_terminal);
    // Four pairs of 5 ps input edges, 100 ps apart: into 1 fF the output
    // swings past both rails on every edge, so each transistor trades drain
    // and source twice an edge. Every terminal is metered.
    let mut input = String::from("0 0");
    for pulse in 0..4 {
        let start = 20 + 100 * pulse;
        input.push_str(&format!(
            " {start}p 0 {}p 1.8 {}p 1.8 {}p 0",
            start + 5,
            start + 50,
            start + 55
        ));
    }
    let meters = ["vpd", "vpg", "vps", "vpb", "vnd", "vng", "vns", "vnb"];
    let stop = 0.5e-9;
    let run = |model: &std::path::Path, module: &str| {
        let deck = format!(
            "* inverter through its mode flips\n.hdl \"{}\"\nVDD vdd 0 1.8\nVIN in 0 PWL({input})\n\
             VPD out pd 0\nVPG in pg 0\nVPS vdd ps 0\nVPB vdd pb 0\n\
             VND out nd 0\nVNG in ng 0\nVNS 0 ns 0\nVNB 0 nb 0\nCL out 0 1f\n\
             XMP pd pg ps pb {module} TYPE=-1 VTO=-0.6 GAMMA=0.5 PHI=0.7 KP=50e-6 E0=1e12 \
             UCRIT=2e6 LAMBDA=0.5 COX=3.45e-3 W=2u L=0.5u\n\
             XMN nd ng ns nb {module} TYPE=1 VTO=0.5 GAMMA=0.6 PHI=0.7 KP=150e-6 E0=1e12 \
             UCRIT=2e6 LAMBDA=0.5 COX=3.45e-3 W=1u L=0.5u\n.tran 1p 0.5n\n.end\n",
            deck_path(model)
        );
        let result = Engine::default()
            .run_tran(&Netlist::parse(&deck).expect("parse"), stop, stop / 1024.0)
            .unwrap_or_else(|error| panic!("the {module} inverter runs: {error}"));
        let mut waves = vec![
            result
                .try_voltage_waveform_named("out")
                .expect("V(out)")
                .to_vec(),
        ];
        waves.extend(meters.iter().map(|meter| {
            result
                .try_branch_current_waveform_named(meter)
                .unwrap_or_else(|| panic!("I({meter})"))
                .to_vec()
        }));
        (result.time.clone(), waves)
    };
    let (routed_time, routed_waves) = run(routed.as_path(), "ekv26_routed");
    let (time, waves) = run(per_terminal.as_path(), "ekv26_per_terminal");
    let _ = std::fs::remove_file(&routed);
    let _ = std::fs::remove_file(&per_terminal);
    let flips = waves[0]
        .windows(2)
        .filter(|pair| pair[0] >= 0.0 && pair[1] < 0.0)
        .count();
    assert!(
        flips >= 4,
        "{flips} reverse-mode entries: the n-channel device flips on every edge"
    );
    assert_eq!(
        routed_time.len(),
        time.len(),
        "the routed source takes the per-terminal edit's time points"
    );
    for (index, (routed, per_terminal)) in routed_waves.iter().zip(&waves).enumerate() {
        let scale = per_terminal
            .iter()
            .fold(0.0_f64, |peak, value| peak.max(value.abs()));
        let worst = routed
            .iter()
            .zip(per_terminal.iter())
            .fold(0.0_f64, |worst, (a, b)| worst.max((a - b).abs()));
        let label = if index == 0 {
            "V(out)"
        } else {
            meters[index - 1]
        };
        assert!(
            worst <= 1e-6 * scale,
            "{label}: the routed source is {worst:e} off its per-terminal edit, of {scale:e} peak"
        );
    }
}
