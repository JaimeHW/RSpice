use rspice_veriloga::{CompilerOptions, VerilogACompiler};

#[test]
fn noise_gain_rounds_array_indices_once_at_half_integers() {
    use rspice_veriloga::device::VerilogADevice;

    for (declaration, setup) in [
        ("real a[-2:2];", "a[-2]=1; a[-1]=2; a[0]=3; a[1]=5; a[2]=7;"),
        ("parameter real a[-2:2]='{1,2,3,5,7};", ""),
    ] {
        let source = format!(
            r#"module probe(p,q); inout p,q; electrical p,q;
            {declaration}
            analog begin
                {setup}
                I(p)<+V(p)+a[V(q)]*white_noise(1.0,"index");
            end endmodule"#
        );
        let report = VerilogACompiler::default()
            .compile_runtime(&source, None)
            .unwrap();
        let mut d = VerilogADevice::try_new_with_canonical_ir(
            "X",
            report.model,
            &report.canonical_ir,
            &[1, 2],
        )
        .unwrap();
        d.set_analysis_type(3);
        for half in [-1.5_f64, -0.5, 0.5, 1.5] {
            for q in [half.next_down(), half, half.next_up()] {
                let noise = d.try_noise_processes_at_frequency(&[1., q], 1e3).unwrap();
                let expected = [1., 2., 3., 5., 7.][(q.round() + 2.) as usize];
                assert_eq!(
                    noise[0].injections[0].gain.re, -expected,
                    "{declaration} {q}"
                );
            }
        }
    }
}

#[test]
fn a_scaled_source_at_either_end_of_a_long_sum_keeps_its_power_and_gain() {
    use rspice_veriloga::device::VerilogADevice;

    let sum = "V(p)+".repeat(128);
    let noise = r#"2*white_noise(3.0,"thermal")"#;
    for expr in [format!("{noise}+{sum}0.0"), format!("{sum}{noise}")] {
        let source =
            format!("module tap(p); inout p; electrical p; analog I(p)<+{expr}; endmodule");
        let report = VerilogACompiler::default()
            .compile_runtime(&source, None)
            .unwrap();
        assert_eq!(report.canonical_ir.noise_sources.sources.len(), 1);
        let mut device = VerilogADevice::try_new_with_canonical_ir(
            "X",
            report.model,
            &report.canonical_ir,
            &[1],
        )
        .unwrap();
        device.try_set_analysis_type(3).unwrap();
        let processes = device
            .try_noise_processes_at_frequency(&[0.125], 1e3)
            .unwrap();
        assert_eq!(processes.len(), 1);
        assert_eq!(processes[0].psd, 3.0);
        assert_eq!(processes[0].injections.len(), 1);
        assert_eq!(processes[0].injections[0].gain.re, -2.0);
        assert_eq!(processes[0].injections[0].gain.im, 0.0);
    }
}

fn compile(source: &str) -> rspice_veriloga::CompiledModel {
    VerilogACompiler::new(CompilerOptions::default())
        .compile(source)
        .expect("noise process model compiles")
}

/// [`compile`] with each contribution statement its own equation, for a test
/// counting the injections of statements written on one branch.
fn compile_per_statement(source: &str) -> rspice_veriloga::CompiledModel {
    VerilogACompiler::new(CompilerOptions {
        equation_per_statement: true,
        ..CompilerOptions::default()
    })
    .compile(source)
    .expect("noise process model compiles")
}

#[test]
fn frequency_sources_start_from_the_accepted_equilibrium_event_state() {
    use rspice_veriloga::device::VerilogADevice;
    use rspice_veriloga_runtime::AnalogAnalysisPhase::{Equilibrium, Point};

    // The accepted voltage, not a rejected Newton trial or the voltage of
    // a later probe, selects the resistance for both small-signal sources.
    let report = VerilogACompiler::default()
        .compile_runtime(
            r#"
        module held(p); inout p; electrical p;
        real r;
        analog begin
            @(initial_step) r = 1e3 * V(p);
            I(p) <+ V(p) / r;
            I(p) <+ ac_stim("ac",1.0/r);
            I(p) <+ white_noise(1e-17/r, "held");
        end endmodule"#,
            None,
        )
        .unwrap();
    let mut dev =
        VerilogADevice::try_new_with_canonical_ir("held", report.model, &report.canonical_ir, &[1])
            .unwrap();
    for (analysis, voltage) in [(1, 1.0), (3, 2.0), (1, 0.25), (3, 0.5)] {
        dev.try_begin_analysis_in_phase(analysis, Equilibrium)
            .unwrap();
        dev.try_set_analysis_step(true, false).unwrap();
        assert!(dev.try_stamp(&[0.], |_, _, _| {}, |_, _| {}).is_err());
        dev.try_stamp(&[3.0], |_, _, _| {}, |_, _| {}).unwrap();
        dev.try_stamp(&[voltage], |_, _, _| {}, |_, _| {}).unwrap();
        dev.try_advance_state().unwrap();
        dev.try_set_analysis_phase(Point).unwrap();
        dev.try_set_analysis_step(false, false).unwrap();
        for frequency in [10.0, 1e6] {
            let r = 1e3 * voltage;
            if analysis == 1 {
                let obs = dev
                    .try_ac_stimulus(&[0.75])
                    .unwrap()
                    .injections_at(frequency)
                    .unwrap();
                assert_eq!(obs.len(), 1);
                assert!((obs[0].gain.re * r + 1.0).abs() < 1e-12, "{obs:?}");
            } else {
                let obs = dev
                    .try_small_signal_noise(&[0.75])
                    .unwrap()
                    .processes_at(frequency)
                    .unwrap();
                assert_eq!(obs.len(), 1);
                assert!((obs[0].psd * r / 1e-17 - 1.0).abs() < 1e-12, "{obs:?}");
            }
        }
    }
}

#[test]
fn metadata_only_integrators_do_not_create_noise_transfer_poles() {
    for (body, expected_gain) in [
        (
            r#"I(p,n)<+V(p,n)+white_noise(limexp(V(p,n)+d),"input");"#,
            -1.0,
        ),
        (
            r#"gain=V(p,n); process=white_noise(limexp(V(p,n)+d),"input");
            shaped=gain*process; I(p,n)<+V(p,n)+shaped;"#,
            -2.0,
        ),
        (
            r#"gain=d; process=white_noise(limexp(V(p,n)+d),"input");
            shaped=gain*process; I(p,n)<+V(p,n)+shaped;"#,
            -3.0,
        ),
        (
            r#"gain=1.0; for(i=0;i<count;i=i+1) gain=gain*2.0;
            process=white_noise(limexp(V(p,n)+d),"input");
            I(p,n)<+V(p,n)+gain*process;"#,
            -8.0,
        ),
    ] {
        let source = format!(
            "module metadata_integrator(p,n); inout p,n; electrical p,n;
            parameter integer count=3; integer i; real d,gain,process,shaped;
            analog begin d=idt(V(p,n),3.0); {body} end endmodule"
        );
        let report = VerilogACompiler::default()
            .compile_runtime(&source, None)
            .unwrap();
        let mut device = rspice_veriloga::device::VerilogADevice::try_new_with_canonical_ir(
            "NOISE",
            report.model,
            &report.canonical_ir,
            &[1, 0],
        )
        .unwrap();
        device.try_set_analysis_type(3).unwrap();
        for frequency in [0.0, 1.0, 1e6] {
            let processes = device
                .try_noise_processes_at_frequency(&[2.0], frequency)
                .unwrap_or_else(|error| panic!("{body}: {error}"));
            assert_eq!(processes.len(), 1, "{body}");
            assert!(
                (processes[0].psd / 5.0_f64.exp() - 1.0).abs() < 1e-14,
                "{body}"
            );
            assert_eq!(processes[0].injections.len(), 1, "{body}");
            assert_eq!(processes[0].injections[0].gain.re, expected_gain, "{body}");
            assert_eq!(processes[0].injections[0].gain.im, 0.0, "{body}");
        }
    }
}

/// A noise power that reads a `$limit`ed value, or the model's own `ddx`, is
/// evaluated at the operating point: the limited value has converged to its
/// argument there, and the derivative is the one the stamp uses. So a diode's
/// shot and flicker powers are 2qI and kf*I at the bias it is solved at, and a
/// power written from its conductance, 2q*vt*gd, is 2q*(I + is).
#[test]
fn noise_powers_read_a_limited_bias_and_its_derivative_at_the_operating_point() {
    // constants.vams' default `P_Q (NIST 1998) and the runtime's k/q at 27 C.
    const P_Q: f64 = 1.602176462e-19;
    let vt: f64 = 300.15 * 1_380_649.0 / 16_021_766_340.0;
    let (is, kf): (f64, f64) = (1e-14, 1e-12);
    for limit in [
        r#"$limit(V(a, c), "pnjlim", vt, vt*ln(vt/(`M_SQRT2*is)))"#,
        "$limit(V(a, c), step_limit)",
    ] {
        let source = format!(
            r#"`include "disciplines.vams"
`include "constants.vams"
module dio(a, c);
    inout a, c; electrical a, c;
    parameter real is = 1e-14 from (0:inf);
    parameter real cj0 = 1p;
    parameter real kf = 1e-12;
    real id, gd, vd, vt;
    analog function real step_limit;
        input vnew, vold; real vnew, vold;
        step_limit = (vnew - vold > 0.1) ? vold + 0.1 : vnew;
    endfunction
    analog begin
        vt = $vt;
        vd = {limit};
        id = is*(limexp(vd/vt) - 1);
        gd = ddx(id, V(a));
        I(a, c) <+ id + ddt(cj0*vd);
        I(a, c) <+ white_noise(2*`P_Q*abs(id), "shot");
        I(a, c) <+ flicker_noise(kf*abs(id), 1.0, "flicker");
        I(a, c) <+ white_noise(2*`P_Q*vt*gd, "conductance");
    end
endmodule
"#
        );
        let report = VerilogACompiler::default()
            .compile_runtime(&source, None)
            .unwrap_or_else(|error| panic!("{limit}: {error}"));
        let mut device = rspice_veriloga::device::VerilogADevice::try_new_with_canonical_ir(
            "D1",
            report.model,
            &report.canonical_ir,
            &[1, 0],
        )
        .unwrap();
        device.try_set_analysis_type(3).unwrap();
        // 0.6928878324 V is where `a08.cir` (5 V through 1 kOhm) solves.
        for bias in [0.6928878324, 0.6, -0.5] {
            let id = is * ((bias / vt).exp() - 1.0);
            let processes = device
                .try_noise_processes_at_frequency(&[bias], 1.0e3)
                .unwrap_or_else(|error| panic!("{limit} at {bias} V: {error}"));
            let names: Vec<_> = processes
                .iter()
                .map(|process| process.name.as_str())
                .collect();
            assert_eq!(names, ["shot", "flicker", "conductance"], "{limit}");
            for (process, expected, exponent) in [
                (&processes[0], 2.0 * P_Q * id.abs(), None),
                (&processes[1], kf * id.abs(), Some(1.0)),
                (&processes[2], 2.0 * P_Q * is * (bias / vt).exp(), None),
            ] {
                assert!(
                    (process.psd / expected - 1.0).abs() < 1e-12,
                    "{limit} at {bias} V: {} = {:e}, expected {expected:e}",
                    process.name,
                    process.psd
                );
                assert_eq!(process.exponent, exponent, "{}", process.name);
            }
        }
    }
}

#[test]
fn shared_noise_gain_bytecode_is_evaluated_without_expanding_a_tree() {
    use rspice_veriloga::codegen::Instruction::{Add, LoadLocal, PushVoltage, StoreLocal};
    use rspice_veriloga::device::VerilogADevice;

    let source = r#"module shared(p,n); inout p,n; electrical p,n;
        analog I(p,n)<+V(p,n)+4294967296.0*V(p,n)*white_noise(1.0,"scaled");
        endmodule"#;
    let mut report = VerilogACompiler::default()
        .compile_runtime(source, None)
        .unwrap();
    // Express the same factor of 2^32 with one doubling per saved value.
    let gain = &mut report.model.noise_sources[0].injections[0].gain_program;
    gain.instructions = vec![PushVoltage(0, 1)];
    for slot in 0..32 {
        gain.instructions
            .extend([StoreLocal(slot), LoadLocal(slot), LoadLocal(slot), Add]);
    }
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("X", report.model, &report.canonical_ir, &[1, 0])
            .unwrap();
    device.try_set_analysis_type(3).unwrap();
    for bias in [-0.5, 0.0, 0.25] {
        let noise = device
            .try_noise_processes_at_frequency(&[bias], 1e3)
            .unwrap();
        assert_eq!(noise[0].injections[0].gain.re, -4294967296.0 * bias);
    }
}

/// A noise gain the native backend cannot compile refuses the module's noise
/// analysis and nothing else: the image is built, the module evaluates, and a
/// noise analysis names the module it cannot use. The compiler never emits
/// such a gain, so one is doctored in: a voltage of a node the module does not
/// have.
#[cfg(feature = "native")]
#[test]
fn an_uncompilable_noise_gain_refuses_only_the_noise_analysis() {
    let source = r#"`include "disciplines.vams"
module refused_gain(p, n);
    inout p, n;
    electrical p, n;
    analog begin
        I(p, n) <+ V(p, n) / 1k;
        I(p, n) <+ V(p, n) * white_noise(1e-20, "scaled");
    end
endmodule
"#;
    let mut report = VerilogACompiler::default()
        .compile_runtime(source, None)
        .expect("the module compiles");
    report.model.noise_sources[0].injections[0]
        .gain_program
        .instructions = vec![rspice_veriloga::codegen::Instruction::PushVoltage(99, 98)];
    let mut device = rspice_veriloga::device::VerilogADevice::try_new_with_canonical_ir(
        "G1",
        report.model,
        &report.canonical_ir,
        &[1, 0],
    )
    .expect("the image is built without the gain");
    device.try_update_all_voltages(&[0.5]).unwrap();
    let currents = device.try_evaluate().expect("the module evaluates");
    assert!(
        currents
            .iter()
            .any(|current| (current.abs() - 0.5e-3).abs() < 1e-15),
        "{currents:?}"
    );
    device.try_set_analysis_type(3).unwrap();
    let refusal = device
        .try_noise_processes_at_frequency(&[0.5], 1.0e3)
        .expect_err("the noise analysis refuses");
    assert_eq!(
        refusal.to_string(),
        "Noise analysis cannot use module 'refused_gain': RSpice could not compile its noise \
         sources."
    );
}

#[test]
fn noise_replay_preserves_active_integrator_poles_at_zero_gain() {
    for route in [
        "if(enabled>0) I(p,n)<+gain*idt(source,0.0); else I(p,n)<+source;",
        "if(enabled>0) routed=gain*idt(source,0.0); else routed=source; I(p,n)<+routed;",
        "routed=enabled>0 ? gain*idt(source,0.0) : source; I(p,n)<+routed;",
        // The integral runs even when the inner branch discards its result.
        "if(enabled>0) begin routed=idt(source,0.0); I(p,n)<+(gain>0?routed:0); end else I(p,n)<+source;",
        "if(enabled>0) routed=gain*idt(source,0.0); else routed=source; for(k=0;k<enabled;k=k+1) source=routed; I(p,n)<+source;",
    ] {
        let source = format!(
            "module noise_integrator_activation(p,n); inout p,n; electrical p,n;
            parameter integer enabled=0; parameter real gain=1; real source,routed; integer k;
            analog begin source=white_noise(1.0,\"input\"); {route} end endmodule"
        );
        let report = VerilogACompiler::default()
            .compile_runtime(&source, None)
            .unwrap();
        let mut device = rspice_veriloga::device::VerilogADevice::try_new_with_canonical_ir(
            "NOISE",
            report.model,
            &report.canonical_ir,
            &[1, 0],
        )
        .unwrap();
        device.try_set_analysis_type(3).unwrap();
        for enabled in [0.0, 1.0, 0.0] {
            for gain in [1.0, 0.0] {
                device.try_set_parameter("enabled", enabled).unwrap();
                device.try_set_parameter("gain", gain).unwrap();
                device.try_resolve_parameter_defaults().unwrap();
                for frequency in [0.0, 1.0] {
                    let result = device.try_noise_processes_at_frequency(&[1.0], frequency);
                    if enabled > 0.0 && frequency == 0.0 {
                        let error = result.expect_err(
                            "an executed integral remains singular with a zero coefficient",
                        );
                        assert!(error.to_string().contains("singular"), "{route}: {error}");
                    } else {
                        let processes = result.unwrap_or_else(|error| panic!("{route}: {error}"));
                        assert_eq!(processes.len(), 1, "{route}");
                        let actual = processes[0]
                            .injections
                            .iter()
                            .map(|injection| injection.gain)
                            .sum::<num_complex::Complex64>();
                        let expected = if enabled > 0.0 {
                            (0.0, gain / std::f64::consts::TAU)
                        } else {
                            (-1.0, 0.0)
                        };
                        assert_eq!((actual.re, actual.im), expected, "{route}");
                    }
                }
            }
        }
    }
}

#[test]
fn noise_gain_arrays_do_not_block_scalar_metadata() {
    for (body, accumulate_power) in [
        (
            "for(i=0;i<count;i=i+1) gains[i]=i+V(p,n); gain=gains[count-1];",
            false,
        ),
        (
            "for(i=0;i<count;i=i+1) begin gains[i]=i+V(p,n); power=power*2.0; end gain=gains[count-1];",
            true,
        ),
        (
            "for(i=0;i<count;i=i+1) gains[i]=i+V(p,n); if(gains[count-1]>3.0) gain=4.0; else gain=3.0;",
            false,
        ),
    ] {
        let source = format!(
            "module array_noise_gain(p,n); inout p,n; electrical p,n;
            parameter integer count=3; integer i; real power,gain,process,gains[0:2];
            analog begin power=V(p,n); {body}
            process=white_noise(power,\"input\"); I(p,n)<+V(p,n)+gain*process; end endmodule"
        );
        let report = VerilogACompiler::default()
            .compile_runtime(&source, None)
            .unwrap();
        let mut device = rspice_veriloga::device::VerilogADevice::try_new_with_canonical_ir(
            "NOISE",
            report.model,
            &report.canonical_ir,
            &[1, 0],
        )
        .unwrap();
        device.try_set_analysis_type(3).unwrap();
        for count in [2, 3, 2] {
            device.try_set_parameter("count", count as f64).unwrap();
            device.try_resolve_parameter_defaults().unwrap();
            for frequency in [0.0, 1.0, 1e6] {
                let processes = device
                    .try_noise_processes_at_frequency(&[2.0], frequency)
                    .unwrap_or_else(|error| panic!("{body}: {error}"));
                assert_eq!(processes.len(), 1, "{body}");
                assert_eq!(
                    processes[0].psd,
                    if accumulate_power {
                        2.0 * 2.0_f64.powi(count)
                    } else {
                        2.0
                    }
                );
                assert_eq!(processes[0].injections.len(), 1);
                assert_eq!(
                    processes[0].injections[0].gain.re,
                    -(count as f64 + 1.0),
                    "{body}"
                );
                assert_eq!(processes[0].injections[0].gain.im, 0.0);
            }
        }
        device.try_set_parameter("count", 4.0).unwrap();
        device.try_resolve_parameter_defaults().unwrap();
        let error = device
            .try_noise_processes_at_frequency(&[2.0], 1.0)
            .expect_err("slicing metadata must retain faults from the actual model body");
        assert!(error.to_string().contains("index"), "{error}");
    }
}

#[test]
fn runtime_array_metadata_dependencies_remain_explicit() {
    for (body, guarded) in [
        (
            r#"I(p,n)<+V(p,n)+white_noise(values[index],"array_psd");"#,
            false,
        ),
        (
            r#"power=values[index]; copy=power; I(p,n)<+V(p,n)+white_noise(copy,"array_psd");"#,
            false,
        ),
        (
            r#"I(p,n)<+V(p,n); if(values[index]>3.0) I(p,n)<+white_noise(1.0,"array_guard");"#,
            true,
        ),
    ] {
        let source = format!(
            "module array_metadata(p,n); inout p,n; electrical p,n;
            parameter integer offset=0; real values[0:1],power,copy; integer index;
            analog begin index=(V(p,n)>0.0)+offset;
            values[0]=2.0; values[1]=5.0; values[index]=3.0+index;
            {body} end endmodule"
        );
        let report = VerilogACompiler::default()
            .compile_runtime(&source, None)
            .unwrap();
        let mut device = rspice_veriloga::device::VerilogADevice::try_new_with_canonical_ir(
            "NOISE",
            report.model,
            &report.canonical_ir,
            &[1, 0],
        )
        .unwrap();
        device.try_set_analysis_type(3).unwrap();
        // At the two indices the authored PSDs are 3 and 4. The guarded
        // source is active only at index 1 and then has unit PSD. Unit current
        // injection gives the same output power, including the inactive case.
        for bias in [-1.0, 1.0, -1.0] {
            let processes = device
                .try_noise_processes_at_frequency(&[bias], 1.0)
                .unwrap();
            let expected = if guarded {
                if bias > 0.0 { 1.0 } else { 0.0 }
            } else if bias > 0.0 {
                4.0
            } else {
                3.0
            };
            let power: f64 = processes
                .iter()
                .map(|process| {
                    let gain: num_complex::Complex64 = process
                        .injections
                        .iter()
                        .map(|injection| injection.gain)
                        .sum();
                    process.psd * gain.norm_sqr()
                })
                .sum();
            assert_eq!(power, expected, "{body}, bias={bias}");
            if expected > 0.0 {
                assert_eq!(processes.len(), 1);
                assert_eq!(processes[0].psd, expected);
                assert_eq!(processes[0].injections.len(), 1);
                assert_eq!(processes[0].injections[0].gain.re, -1.0);
                assert_eq!(processes[0].injections[0].gain.im, 0.0);
            }
        }
        for offset in [-2.0, 2.0] {
            device.try_set_parameter("offset", offset).unwrap();
            device.try_resolve_parameter_defaults().unwrap();
            let error = device
                .try_noise_processes_at_frequency(&[0.0], 1.0)
                .expect_err("invalid metadata indices must remain errors");
            assert!(error.to_string().contains("index"), "{body}: {error}");
        }
        device.try_set_parameter("offset", 0.0).unwrap();
        device.try_resolve_parameter_defaults().unwrap();
        let processes = device
            .try_noise_processes_at_frequency(&[1.0], 1.0)
            .unwrap();
        assert_eq!(processes[0].psd, if guarded { 1.0 } else { 4.0 });
    }
}

#[test]
fn assigned_noise_reuse_is_one_process_with_two_coherent_injections() {
    let model = compile_per_statement(
        r#"
module assigned_noise(p, n);
    inout p, n;
    electrical p, n;
    real process;
    analog begin
        process = white_noise(2.0, "shared");
        I(p, n) <+ process;
        I(p, n) <+ -process;
    end
endmodule
"#,
    );
    assert_eq!(model.noise_sources.len(), 1);
    assert_eq!(model.noise_sources[0].process_id, 0);
    assert_eq!(model.noise_sources[0].injections.len(), 2);
}

#[test]
fn equal_labels_do_not_merge_distinct_syntactic_processes() {
    let model = compile(
        r#"
module equal_labels(p, n);
    inout p, n;
    electrical p, n;
    analog begin
        I(p, n) <+ white_noise(1.0, "same");
        I(p, n) <+ -white_noise(1.0, "same");
    end
endmodule
"#,
    );
    assert_eq!(model.noise_sources.len(), 2);
    assert_eq!(model.noise_sources[0].process_id, 0);
    assert_eq!(model.noise_sources[1].process_id, 1);
    assert_eq!(model.noise_sources[0].injections.len(), 1);
    assert_eq!(model.noise_sources[1].injections.len(), 1);
}

#[test]
fn laplace_filtered_noise_is_accepted_and_keeps_a_complex_gain_program() {
    let model = compile(
        r#"
module filtered_noise(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ laplace_nd(
        white_noise(3.0, "filtered"),
        '{1.0},
        '{1.0, 1.0e-3}
    );
endmodule
"#,
    );
    assert_eq!(model.noise_sources.len(), 1);
    assert_eq!(model.noise_sources[0].injections.len(), 1);
    assert!(
        !model.noise_sources[0].injections[0]
            .gain_program
            .instructions
            .is_empty()
    );
}

#[test]
fn noise_only_assignment_replay_resolves_ddx_before_codegen() {
    let model = compile(
        r#"
module noise_ddx(p, n);
    inout p, n;
    electrical p, n;
    real gain, process, shaped;
    analog begin
        gain = ddx(V(p, n) * V(p, n), V(p, n));
        process = white_noise(1.0, "shared");
        shaped = gain * process;
        I(p, n) <+ shaped;
    end
endmodule
"#,
    );
    assert_eq!(model.noise_sources.len(), 1);
    assert_eq!(model.noise_sources[0].injections.len(), 1);
    // `shaped` reads a noise process, so this module's replay is not the
    // ordinary pass and the list has to be carried. An empty list here would
    // mean "replay the ordinary assignments", which would drop the shadows.
    assert!(!model.noise_assignment_steps.is_empty());
}

#[test]
fn distinct_noise_replay_keeps_gain_definitions_and_state_without_copying_unrelated_writes() {
    use rspice_veriloga::codegen::{AssignmentStep, Instruction};

    let source = r#"module routed(p,n); inout p,n; electrical p,n;
        real bias, slope, gain, source, a, b, signal, charge;
        analog begin
            bias=V(p,n);
            signal=bias*bias;
            charge=ddt(signal);
            slope=bias+2.0;
            gain=slope;
            source=white_noise(1.0,"shared");
            a=gain*source;
            gain=3.0*slope;
            b=gain*source;
            I(p,n)<+signal+charge+a+b;
        end endmodule"#;
    let report = VerilogACompiler::default()
        .compile_runtime(source, None)
        .unwrap();
    let model: rspice_veriloga::CompiledModel =
        serde_json::from_slice(&serde_json::to_vec(&report.model).unwrap()).unwrap();
    let writes = |steps: &[AssignmentStep], name: &str| {
        steps
            .iter()
            .filter(|step| {
                matches!(
                    step,
                    AssignmentStep::Assign(a) if model.variable_names[a.var_index] == name
                )
            })
            .count()
    };
    assert_eq!(writes(&model.assignment_steps, "signal"), 1);
    assert_eq!(writes(&model.noise_assignment_steps, "signal"), 0);
    assert_eq!(writes(&model.noise_assignment_steps, "gain"), 2);
    assert!(model.noise_assignment_steps.iter().any(|step| {
        let AssignmentStep::Assign(a) = step else {
            return false;
        };
        a.program
            .instructions
            .iter()
            .any(|op| matches!(op, Instruction::DdtState(_)))
    }));
    #[cfg(feature = "wasm-jit")]
    rspice_veriloga::wasm_jit::compile_model_value_module(&model, &report.canonical_ir).unwrap();
    let mut device = rspice_veriloga::device::VerilogADevice::try_new_with_canonical_ir(
        "X",
        model,
        &report.canonical_ir,
        &[1, 0],
    )
    .unwrap();
    device.try_set_analysis_type(3).unwrap();
    for bias in [2.0, -1.0, 0.0] {
        let noise = device
            .try_noise_processes_at_frequency(&[bias], 1e3)
            .unwrap();
        assert_eq!(noise.len(), 1);
        let gain = noise[0]
            .injections
            .iter()
            .map(|i| i.gain)
            .sum::<num_complex::Complex64>();
        assert_eq!(gain.re, -4.0 * (bias + 2.0));
        assert_eq!(gain.im, 0.0);
    }
}

#[test]
fn a_mirrored_noise_replay_is_an_empty_step_list() {
    let model = compile(
        r#"
module mirrored_noise(p, n);
    inout p, n;
    electrical p, n;
    real g;
    analog begin
        g = 1.0e-3 * V(p, n);
        I(p, n) <+ g * V(p, n);
        I(p, n) <+ white_noise(1.0e-18, "mirror");
    end
endmodule
"#,
    );
    assert_eq!(model.noise_sources.len(), 1);
    assert!(!model.assignment_steps.is_empty());
    // Nothing here reads a noise process, so the replay *is* the ordinary
    // pass and the model says so by carrying nothing: empty means "replay
    // `assignment_steps`", which both small-signal entry points resolve. The
    // copy this replaces was half the compiled size of a large compact model.
    assert!(model.noise_assignment_steps.is_empty());
}

#[test]
fn static_unroll_assigns_distinct_dense_process_ids() {
    let model = compile(
        r#"
module unrolled_noise(p, n);
    inout p, n; electrical p, n;
    integer i;
    analog begin
        for (i = 0; i < 2; i = i + 1)
            I(p, n) <+ white_noise(1.0, "unrolled");
    end
endmodule
"#,
    );
    assert_eq!(model.noise_sources.len(), 2);
    assert_eq!(model.noise_sources[0].process_id, 0);
    assert_eq!(model.noise_sources[1].process_id, 1);
}

#[test]
fn runtime_bounded_noise_loop_fails_closed() {
    let source = r#"
module runtime_loop_noise(p, n);
    inout p, n; electrical p, n;
    parameter real count = 1.0;
    integer i; real process;
    analog begin
        i = 0;
        while (i < count) begin
            process = white_noise(1.0, "runtime");
            i = i + 1;
        end
        I(p, n) <+ process;
    end
endmodule
"#;
    let error = VerilogACompiler::new(CompilerOptions::default())
        .compile(source)
        .expect_err("runtime process cardinality must be rejected");
    assert!(
        error.to_string().contains("known only during the run"),
        "{error}"
    );
}

#[test]
fn malformed_dollar_noise_arity_is_a_diagnostic_not_a_panic() {
    let source = r#"
module malformed_dollar_noise(p, n);
    inout p, n; electrical p, n;
    analog I(p, n) <+ $white_noise();
endmodule
"#;
    let error = VerilogACompiler::new(CompilerOptions::default())
        .compile(source)
        .expect_err("missing PSD operand must be rejected");
    assert!(
        error.to_string().contains("requires 1 to 2 arguments"),
        "{error}"
    );
}

#[test]
fn process_128_has_an_exact_sparse_shadow_without_aliasing_lower_processes() {
    let mut source = String::from("module many_noise(p,n); inout p,n; electrical p,n; real live");
    for index in 0..128 {
        source.push_str(&format!(", d{index}"));
    }
    source.push_str("; analog begin ");
    for index in 0..128 {
        source.push_str(&format!("d{index}=white_noise(1.0,\"dead{index}\");"));
    }
    source.push_str("live=white_noise(1.0,\"live128\"); I(p,n)<+live; end endmodule");
    let model = compile(&source);
    assert_eq!(model.noise_sources.len(), 129);
    assert_eq!(model.noise_sources[128].process_id, 128);
    assert_eq!(model.noise_sources[128].injections.len(), 1);
    assert!(
        model.noise_sources[..128]
            .iter()
            .all(|source| source.injections.is_empty())
    );
    let noise_shadows = model
        .variable_names
        .iter()
        .filter(|name| name.contains("@dN"))
        .collect::<Vec<_>>();
    assert_eq!(
        noise_shadows.len(),
        1,
        "unexpected shadows: {noise_shadows:?}"
    );
    assert!(noise_shadows[0].ends_with("@dN128"));
}

#[cfg(feature = "native")]
#[test]
fn native_backend_constructs_assignment_reuse_process_plan() {
    let source = r#"
module native_shared_noise(p, n);
    inout p, n;
    electrical p, n;
    real process;
    analog begin
        process = white_noise(1.0, "shared");
        I(p, n) <+ process;
        I(p, n) <+ laplace_nd(process, '{1.0}, '{1.0, 1.0e-3});
    end
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("native model compiles");
    let canonical = compiler
        .compile_canonical_ir(source)
        .expect("canonical model compiles");
    let mut device = rspice_veriloga::device::VerilogADevice::try_new_with_canonical_ir(
        "A1",
        model,
        &canonical,
        &[1, 0],
    )
    .expect("native grouped-noise device constructs");
    device
        .try_set_analysis_type(3)
        .expect("native noise analysis configures");
    let processes = device
        .try_noise_processes_at_frequency(&[0.0], 1.0e3)
        .expect("native scalar PSD plus shared complex gains evaluate");
    assert_eq!(processes.len(), 1);
    assert_eq!(processes[0].injections.len(), 2);
}

fn assert_noise_transfer(
    operator: &str,
    arguments: &str,
    angular_frequencies: &[f64],
    expected: impl Fn(f64) -> Option<(f64, f64)>,
) {
    for contribution in ["I", "V"] {
        for assigned in [false, true] {
            let (assignment, input) = if assigned {
                ("source=white_noise(3.0/V(p,n),\"n\");", "source")
            } else {
                ("", "white_noise(3.0/V(p,n),\"n\")")
            };
            let source = format!(
                "module noise_filter(p,n); inout p,n; electrical p,n; parameter integer enabled=1; real source; analog if(enabled>0) begin {assignment} {contribution}(p,n)<+{operator}({input}{arguments}); end endmodule"
            );
            let case = format!("{operator}({arguments}) {contribution} assigned={assigned}");
            let report = VerilogACompiler::default()
                .compile_runtime_with_qualifications(
                    &source,
                    None,
                    rspice_veriloga::RuntimeQualificationOptions {
                        generated_rust: true,
                        ..rspice_veriloga::RuntimeQualificationOptions::NONE
                    },
                )
                .unwrap_or_else(|error| panic!("{case}: {error}"));
            assert_eq!(report.abi.noise_source_count, 1, "{case}");
            // The generated Rust backend owns the frequency expansion of both
            // integrators: `idtmod` joined ordinary `idt` with the generated
            // circular integrator (8f6a36407). Coverage is asserted for the
            // operators it generates rather than by excluding the rest, so a
            // backend that learns absdelay, slew or a filter family does not
            // fail this test: each of those refusals names itself at the site
            // that raises it, which is where a closing gap has to be noticed.
            if matches!(operator, "idt" | "idtmod") {
                assert!(report.generated_rust.is_some(), "{case}");
            }
            #[cfg(feature = "wasm-jit")]
            rspice_veriloga::wasm_jit::compile_model_value_module(
                &report.model,
                &report.canonical_ir,
            )
            .unwrap_or_else(|error| panic!("{case}: {error}"));
            let mut device = rspice_veriloga::device::VerilogADevice::try_new_with_canonical_ir(
                "A1",
                report.model,
                &report.canonical_ir,
                &[1, 0],
            )
            .unwrap_or_else(|error| panic!("{case}: {error}"));
            device.try_set_analysis_type(3).unwrap();
            let sign = if contribution == "I" { -1.0 } else { 1.0 };
            for &omega in angular_frequencies {
                let evaluation =
                    device.try_noise_processes_at_frequency(&[1.0], omega / std::f64::consts::TAU);
                let Some((real, imaginary)) = expected(omega) else {
                    let error = evaluation.expect_err("a singular response must fail explicitly");
                    assert!(error.to_string().contains("singular"), "{case}: {error}");
                    continue;
                };
                let processes = evaluation.unwrap_or_else(|error| panic!("{case}: {error}"));
                assert_eq!(processes.len(), 1, "{case}");
                assert_eq!(processes[0].psd, 3.0, "{case}");
                assert_eq!(processes[0].injections.len(), 1, "{case}");
                let gain = processes[0].injections[0].gain;
                let expected_re = sign * real;
                let expected_im = sign * imaginary;
                assert!((gain.re - expected_re).abs() < 1e-13, "{case}: {gain:?}");
                assert!((gain.im - expected_im).abs() < 1e-13, "{case}: {gain:?}");
            }
            device.try_set_parameter("enabled", 0.0).unwrap();
            device.try_resolve_parameter_defaults().unwrap();
            let disabled = device
                .try_noise_processes_at_frequency(&[0.0], 0.0)
                .unwrap_or_else(|error| {
                    panic!("{case}: disabled branch evaluated singular data: {error}")
                });
            assert!(
                disabled.is_empty(),
                "{case}: disabled process remained active"
            );
        }
    }
}

#[test]
fn direct_laplace_noise_preserves_processes_and_complex_transfer() {
    // VAMS-2023 4.5.11 uses (1-s/root) for nonzero roots and permits
    // null zero vectors. H(s) = (1+numerator_slope*s)/(1+s/2).
    for (operator, coefficients, numerator_slope) in [
        ("laplace_nd", "'{1.0,1.0},'{1.0,0.5}", 1.0),
        ("laplace_np", "'{1.0,1.0},'{-2.0,0.0}", 1.0),
        ("laplace_zd", "'{-1.0,0.0},'{1.0,0.5}", 1.0),
        ("laplace_zp", "'{-1.0,0.0},'{-2.0,0.0}", 1.0),
        ("laplace_zd", ",'{1.0,0.5}", 0.0),
        ("laplace_zp", ",'{-2.0,0.0}", 0.0),
    ] {
        assert_noise_transfer(
            operator,
            &format!(",{coefficients}"),
            &[0.0, 1.0, 10.0],
            |omega| {
                Some((
                    (1.0 + 0.5 * numerator_slope * omega * omega) / (1.0 + 0.25 * omega * omega),
                    (numerator_slope - 0.5) * omega / (1.0 + 0.25 * omega * omega),
                ))
            },
        );
    }
}

#[test]
fn direct_integrated_and_delayed_noise_preserves_complex_transfer() {
    for arguments in [",0.0", ",0.25"] {
        assert_noise_transfer("idt", arguments, &[0.0, 0.1, 1.0, 1000.0], |omega| {
            (omega != 0.0).then(|| (0.0, -1.0 / omega))
        });
    }
    assert_noise_transfer("idtmod", ",0.25,2.0", &[0.0, 0.1, 1.0, 1000.0], |omega| {
        (omega != 0.0).then(|| (0.0, -1.0 / omega))
    });
    for (arguments, delay) in [
        (",1.0e-3", 1.0e-3),
        (",2.0e-3,1.0e-3", 1.0e-3),
        (",5.0e-4,1.0e-3", 5.0e-4),
    ] {
        assert_noise_transfer("absdelay", arguments, &[0.0, 1.0, 500.0, 2000.0], |omega| {
            Some(((omega * delay).cos(), -(omega * delay).sin()))
        });
    }
}

#[test]
fn direct_transition_and_limited_slew_noise_preserves_small_signal_gain() {
    // VAMS-2023 4.5.8 uses unity transmission for transition at all
    // frequencies. Section 4.5.9 gives a settled slew filter the same gain.
    for arguments in ["", ",1.0e-3", ",1.0e-3,2.0e-3", ",1.0e-3,2.0e-3,3.0e-3"] {
        assert_noise_transfer("transition", arguments, &[0.0, 1.0, 1.0e9], |_| {
            Some((1.0, 0.0))
        });
    }
    for arguments in [",1.0", ",2.0,-3.0"] {
        assert_noise_transfer("slew", arguments, &[0.0, 1.0, 1.0e9], |_| Some((1.0, 0.0)));
    }
}

#[test]
fn routed_filter_noise_observes_accepted_history_without_committing() {
    for (operator, arguments, expected_gain) in
        [("transition", ",0.0,2.0,2.0", -1.0), ("slew", ",0.5", 0.0)]
    {
        for assigned in [false, true] {
            let (assignment, input) = if assigned {
                ("source=white_noise(3.0,\"n\");", "source")
            } else {
                ("", "white_noise(3.0,\"n\")")
            };
            let source = format!(
                "module retained_filter_noise(p,n); inout p,n; electrical p,n; real source; analog begin {assignment} I(p,n)<+{operator}(V(p,n)+{input}{arguments}); end endmodule"
            );
            let case = format!("{operator} assigned={assigned}");
            let report = VerilogACompiler::default()
                .compile_runtime_with_qualifications(
                    &source,
                    None,
                    rspice_veriloga::RuntimeQualificationOptions::NONE,
                )
                .unwrap_or_else(|error| panic!("{case}: {error}"));
            let mut device = rspice_veriloga::device::VerilogADevice::try_new_with_canonical_ir(
                "A1",
                report.model,
                &report.canonical_ir,
                &[1, 0],
            )
            .unwrap_or_else(|error| panic!("{case}: {error}"));
            device.try_set_analysis_type(2).unwrap();
            device.set_time(0.0);
            device.try_update_all_voltages(&[0.0]).unwrap();
            assert_eq!(device.try_evaluate().unwrap()[0], 0.0, "{case}");
            device.try_advance_state().unwrap();
            device.set_time(1.0);
            device.try_update_all_voltages(&[2.0]).unwrap();
            let first = device.try_evaluate().unwrap()[0];
            assert_eq!(first, if operator == "slew" { 0.5 } else { 0.0 }, "{case}");
            device.try_advance_state().unwrap();
            device.try_set_analysis_type(3).unwrap();
            let accepted = device.checkpoint_state().unwrap().to_words();
            for frequency in [0.0, 1.0, 1.0e9] {
                let processes = device
                    .try_noise_processes_at_frequency(&[2.0], frequency)
                    .unwrap_or_else(|error| panic!("{case}: {error}"));
                assert_eq!(processes.len(), 1, "{case}");
                assert_eq!(processes[0].psd, 3.0, "{case}");
                assert_eq!(processes[0].injections.len(), 1, "{case}");
                let gain = processes[0].injections[0].gain;
                assert_eq!(gain.re, expected_gain, "{case}");
                assert_eq!(gain.im, 0.0, "{case}");
                assert_eq!(
                    device.checkpoint_state().unwrap().to_words(),
                    accepted,
                    "{case}"
                );
            }
        }
    }
}

#[test]
fn direct_nonlinear_noise_preserves_bias_dependent_small_signal_gain() {
    type ResponseCase = (&'static str, &'static str, fn(f64) -> f64);
    let cases: &[ResponseCase] = &[
        ("sin", "", f64::cos),
        ("cos", "", |x| -x.sin()),
        ("exp", "", f64::exp),
        ("ln", "", |x| 1.0 / x),
        ("sqrt", "", |x| 0.5 / x.sqrt()),
        ("tanh", "", |x| 1.0 / x.cosh().powi(2)),
        ("abs", "", f64::signum),
        ("pow", ",2.0", |x| 2.0 * x),
        ("hypot", ",2.0", |x| x / x.hypot(2.0)),
        ("atan2", ",2.0", |x| 2.0 / (x * x + 4.0)),
        ("max", ",0.0", |x| if x > 0.0 { 1.0 } else { 0.0 }),
    ];
    for &(operator, arguments, derivative) in cases {
        for contribution in ["I", "V"] {
            for assigned in [false, true] {
                let (assignment, input) = if assigned {
                    ("source=white_noise(2.0/V(p,n),\"n\");", "source")
                } else {
                    ("", "white_noise(2.0/V(p,n),\"n\")")
                };
                let source = format!(
                    "module nonlinear_noise(p,n); inout p,n; electrical p,n; parameter integer enabled=1; real source; analog if(enabled>0) begin {assignment} {contribution}(p,n)<+{operator}(V(p,n)+{input}{arguments}); end endmodule"
                );
                let case = format!("{operator} {contribution} assigned={assigned}");
                let report = VerilogACompiler::default()
                    .compile_runtime_with_qualifications(
                        &source,
                        None,
                        rspice_veriloga::RuntimeQualificationOptions {
                            generated_rust: true,
                            ..rspice_veriloga::RuntimeQualificationOptions::NONE
                        },
                    )
                    .unwrap_or_else(|error| panic!("{case}: {error}"));
                assert_eq!(report.abi.noise_source_count, 1, "{case}");
                assert!(report.generated_rust.is_some(), "{case}");
                report.validate_integrity().unwrap();
                #[cfg(feature = "wasm-jit")]
                rspice_veriloga::wasm_jit::compile_model_value_module(
                    &report.model,
                    &report.canonical_ir,
                )
                .unwrap();
                let mut device =
                    rspice_veriloga::device::VerilogADevice::try_new_with_canonical_ir(
                        "A1",
                        report.model,
                        &report.canonical_ir,
                        &[1, 0],
                    )
                    .unwrap_or_else(|error| panic!("{case}: {error}"));
                device.try_set_analysis_type(3).unwrap();
                let sign = if contribution == "I" { -1.0 } else { 1.0 };
                for bias in [0.5, 1.0, 3.0] {
                    for frequency in [0.0, 17.0] {
                        let processes = device
                            .try_noise_processes_at_frequency(&[bias], frequency)
                            .unwrap_or_else(|error| panic!("{case}: {error}"));
                        assert_eq!(processes.len(), 1, "{case}");
                        assert_eq!(processes[0].psd, 2.0 / bias, "{case}");
                        assert_eq!(processes[0].injections.len(), 1, "{case}");
                        let gain = processes[0].injections[0].gain;
                        let expected = sign * derivative(bias);
                        assert!(
                            (gain.re - expected).abs() <= 1.0e-13 * expected.abs().max(1.0),
                            "{case}: {gain:?}, expected {expected}"
                        );
                        assert_eq!(gain.im, 0.0, "{case}");
                    }
                }
                device.try_set_parameter("enabled", 0.0).unwrap();
                device.try_resolve_parameter_defaults().unwrap();
                assert!(
                    device
                        .try_noise_processes_at_frequency(&[0.0], 0.0)
                        .unwrap()
                        .is_empty(),
                    "{case}"
                );
            }
        }
    }
}

#[test]
fn nonlinear_noise_queries_preserve_primal_and_derivative_domain_errors() {
    for operator in ["sqrt", "ln"] {
        for assigned in [false, true] {
            let (assignment, input) = if assigned {
                ("source=white_noise(1.0,\"n\");", "source")
            } else {
                ("", "white_noise(1.0,\"n\")")
            };
            let source = format!(
                "module noise_domain(p,n); inout p,n; electrical p,n; real source; analog begin {assignment} I(p,n)<+{operator}(V(p,n)+{input}); end endmodule"
            );
            let case = format!("{operator} assigned={assigned}");
            let report = VerilogACompiler::default()
                .compile_runtime_with_qualifications(
                    &source,
                    None,
                    rspice_veriloga::RuntimeQualificationOptions::NONE,
                )
                .unwrap_or_else(|error| panic!("{case}: {error}"));
            let mut device = rspice_veriloga::device::VerilogADevice::try_new_with_canonical_ir(
                "A1",
                report.model,
                &report.canonical_ir,
                &[1, 0],
            )
            .unwrap_or_else(|error| panic!("{case}: {error}"));
            device.try_set_analysis_type(3).unwrap();
            // Negative bias is outside both primal domains. At zero, sqrt's
            // primal is valid but its noise derivative is singular. Recover
            // between errors to catch stale numerical state in either route.
            for bias in [-1.0, 1.0, 0.0, 1.0] {
                let result = device.try_noise_processes_at_frequency(&[bias], 1.0);
                if bias <= 0.0 {
                    result.expect_err(&format!("{case}: invalid bias {bias}"));
                } else {
                    let processes = result.unwrap_or_else(|error| panic!("{case}: {error}"));
                    assert_eq!(processes.len(), 1, "{case}");
                    assert_eq!(processes[0].psd, 1.0, "{case}");
                    assert_eq!(
                        processes[0].injections[0].gain.re,
                        if operator == "sqrt" { -0.5 } else { -1.0 },
                        "{case}"
                    );
                }
            }
        }
    }
}

#[test]
fn direct_zi_noise_preserves_complex_transfer() {
    // H(z)=(1+tap*z^-1)/(1-0.5*z^-1), z=exp(j*omega*T).
    for (operator, arguments, tap) in [
        ("zi_nd", ",'{1.0,0.25},'{1.0,-0.5},1.0e-3", 0.25),
        ("zi_np", ",'{1.0,0.25},'{0.5,0.0},1.0e-3", 0.25),
        ("zi_zd", ",'{-0.25,0.0},'{1.0,-0.5},1.0e-3", 0.25),
        ("zi_zp", ",'{-0.25,0.0},'{0.5,0.0},1.0e-3", 0.25),
        ("zi_zd", ",,'{1.0,-0.5},1.0e-3", 0.0),
        ("zi_zp", ",,'{0.5,0.0},1.0e-3", 0.0),
        ("zi_nd", ",'{1.0,0.25},'{1.0,-0.5},1.0e-3,1.0e-4", 0.25),
        (
            "zi_nd",
            ",'{1.0,0.25},'{1.0,-0.5},1.0e-3,1.0e-4,2.0e-3",
            0.25,
        ),
    ] {
        assert_noise_transfer(operator, arguments, &[0.0, 1.0, 500.0, 2000.0], |omega| {
            let (sin, cos) = (omega * 1.0e-3).sin_cos();
            Some((
                (1.0 - 0.5 * tap + (tap - 0.5) * cos) / (1.25 - cos),
                -(tap + 0.5) * sin / (1.25 - cos),
            ))
        });
    }
}

mod runtime {
    use rspice_veriloga::device::VerilogADevice;
    use std::sync::Arc;

    fn device(source: &str) -> VerilogADevice {
        device_with_nodes(source, &[1, 0])
    }

    fn device_with_nodes(source: &str, nodes: &[usize]) -> VerilogADevice {
        let compiler =
            rspice_veriloga::VerilogACompiler::new(rspice_veriloga::CompilerOptions::default());
        let model = compiler.compile(source).expect("noise model compiles");
        let canonical = compiler
            .compile_canonical_ir(source)
            .expect("canonical noise model compiles");
        let mut device =
            VerilogADevice::try_new_with_canonical_ir("A1", Arc::new(model), &canonical, nodes)
                .expect("noise process device constructs");
        device
            .try_set_analysis_type(3)
            .expect("noise analysis configures");
        device
    }

    #[test]
    fn noise_follows_resolved_mixed_partials_through_intermediate_writes() {
        for body in [
            "I(p)<+ddx(ddx(z,V(p)),V(q));",
            "z=ddx(z,V(q)); z=ddx(z,V(p)); I(p)<+z;",
        ] {
            let mut device = device_with_nodes(
                &format!(
                    r#"module mixed(p,q); inout p,q; electrical p,q;
                    real x,y,z; analog begin
                        x=V(p)+white_noise(4,"n");
                        y=V(q)+white_noise(9,"m");
                        z=x*y+x*x*y*y;
                        {body}
                    end endmodule"#
                ),
                &[1, 2],
            );
            // The mixed partial is 1 + 4*x*y. Each independent source
            // injects the negative of its gain into the current row.
            for (x, y) in [(-0.375, 0.125), (0.25, 0.5)] {
                let noise = device
                    .try_noise_processes_at_frequency(&[x, y], 1e3)
                    .unwrap();
                assert_eq!(noise.len(), 2, "{body}");
                for (process, (name, power, gain)) in noise
                    .iter()
                    .zip([("n", 4.0, -4.0 * y), ("m", 9.0, -4.0 * x)])
                {
                    assert_eq!(process.name, name);
                    assert_eq!(process.psd, power);
                    assert_eq!(process.injections.len(), 1);
                    let actual = process.injections[0].gain;
                    assert_eq!((actual.re, actual.im), (gain, 0.0), "{body} {name}");
                }
            }
        }
    }

    #[test]
    fn real_modulo_preserves_noise_in_either_operand() {
        for (expression, expected) in [
            ("(1.0+process)%3.75", 1.0),
            ("10.0%(3.75+process)", -2.0),
            ("(-10.0+process)%(3.75+process)", 3.0),
        ] {
            let mut device = device(&format!(
                "module remainder_noise(p,n); inout p,n; electrical p,n; real process,r; analog begin process=white_noise(2.0,\"source\"); r={expression}; I(p,n)<+r; end endmodule"
            ));
            let processes = device
                .try_noise_processes_at_frequency(&[0.0], 1.0e3)
                .unwrap();
            assert_eq!(processes.len(), 1, "{expression}");
            assert_eq!(processes[0].psd, 2.0);
            assert_eq!(processes[0].injections.len(), 1);
            let gain = processes[0].injections[0].gain;
            // Current residuals inject the negative of the authored RHS.
            assert_eq!(gain.re, -expected, "{expression}");
            assert_eq!(gain.im, 0.0);
        }
    }

    #[test]
    fn raw_metadata_uses_each_call_sites_reaching_definition() {
        let mut device = device(
            r#"
module reaching_noise(p, n);
    inout p, n; electrical p, n;
    real scale;
    analog begin
        scale = 2.0;
        I(p, n) <+ white_noise(scale, "first");
        scale = 5.0;
        I(p, n) <+ white_noise(scale, "second");
    end
endmodule
"#,
        );
        let processes = device
            .try_noise_processes_at_frequency(&[0.0], 1.0e3)
            .expect("site-local PSD metadata evaluates");
        assert_eq!(processes.len(), 2);
        assert!((processes[0].psd - 2.0).abs() < 1.0e-12);
        assert!((processes[1].psd - 5.0).abs() < 1.0e-12);
    }

    #[test]
    fn assigned_source_snapshots_operands_before_later_overwrite() {
        let mut device = device(
            r#"
module assigned_snapshot(p, n);
    inout p, n; electrical p, n;
    real scale, process;
    analog begin
        scale = 2.0;
        process = white_noise(scale, "snapshot");
        scale = 5.0;
        I(p, n) <+ process;
    end
endmodule
"#,
        );
        let processes = device
            .try_noise_processes_at_frequency(&[0.0], 1.0e3)
            .expect("assigned source snapshot evaluates");
        assert_eq!(processes.len(), 1);
        assert!((processes[0].psd - 2.0).abs() < 1.0e-12);
    }

    #[test]
    fn untaken_invalid_process_is_lazy_and_dead_invalid_process_is_ignored() {
        let mut device = device(
            r#"
module lazy_dead_noise(p, n);
    inout p, n; electrical p, n;
    real hidden, dead;
    analog begin
        if (0.0) hidden = white_noise(-1.0, "untaken");
        dead = white_noise(-2.0, "dead");
        I(p, n) <+ hidden + white_noise(3.0, "live");
    end
endmodule
"#,
        );
        let processes = device
            .try_noise_processes_at_frequency(&[0.0], 1.0e3)
            .expect("untaken/dead invalid PSDs are not evaluated");
        assert_eq!(processes.len(), 1);
        assert_eq!(processes[0].name, "live");
        assert!((processes[0].psd - 3.0).abs() < 1.0e-12);
    }

    #[test]
    fn live_zero_gain_still_validates_raw_psd() {
        let source = |power: &str| {
            format!(
                r#"
module live_zero_gain(p, n);
    inout p, n; electrical p, n;
    parameter real big = 1e308;
    real gain, process;
    analog begin
        gain = 0.0;
        process = white_noise({power}, "invalid");
        I(p, n) <+ gain * process;
    end
endmodule
"#
            )
        };
        let error = device(&source("big * 10.0"))
            .try_noise_processes_at_frequency(&[0.0], 1.0e3)
            .expect_err("live source with zero numeric gain must validate PSD");
        assert!(error.to_string().contains("inf"), "{error}");
        // A negative power is not a fault: it contributes no noise.
        let processes = device(&source("-1.0"))
            .try_noise_processes_at_frequency(&[0.0], 1.0e3)
            .expect("a negative power is not a fault");
        assert!(processes.is_empty(), "{processes:?}");
    }

    #[test]
    fn switch_branch_noise_discards_the_overwritten_source_kind() {
        let mut device = device(
            r#"
module mixed_rhs_noise(p, n);
    inout p, n; electrical p, n;
    real process;
    analog begin
        process = white_noise(1.0, "shared");
        I(p, n) <+ process;
        V(p, n) <+ process;
    end
endmodule
"#,
        );
        device.set_internal_node_indices(&[2]);
        let processes = device
            .try_noise_processes_at_frequency(&[0.0, 0.0, 0.0], 1.0e3)
            .expect("mixed RHS process evaluates");
        // The flow arm's injection into the branch's nodes stays listed, at
        // zero gain while the potential arm holds; only the potential's
        // equation carries the process.
        let live: Vec<_> = processes[0]
            .injections
            .iter()
            .filter(|injection| injection.gain.re != 0.0 || injection.gain.im != 0.0)
            .collect();
        assert_eq!(live.len(), 1, "{:?}", processes[0].injections);
        assert_eq!(live[0].gain.re, -1.0);
    }

    #[test]
    fn canonical_metadata_matches_smallsig_simparam_and_optional_port_runtime() {
        let mut device = device_with_nodes(
            r#"
module runtime_metadata(p, n, optional);
    inout p, n, optional; electrical p, n, optional;
    analog I(p, n) <+ white_noise(
        (analysis("smallsig") ? 1.0 : -100.0)
        + $simparam("gmin")
        + $simparam("ignored", 2.0)
        + ($port_connected(optional) ? -100.0 : 0.0),
        "runtime"
    );
endmodule
"#,
            &[1, 0],
        );
        let processes = device
            .try_noise_processes_at_frequency(&[0.0], 1.0e3)
            .expect("runtime metadata leaves evaluate");
        assert!((processes[0].psd - (3.0 + 1.0e-12)).abs() < 1.0e-15);
    }

    #[test]
    fn canonical_metadata_observes_noise_analysis_step_lifecycle() {
        let source = r#"
module lifecycle_noise(p, n);
    inout p, n; electrical p, n;
    real power;
    analog begin
        power = 10.0;
        @(initial_step("noise")) power = power + 1.0;
        @(final_step("noise")) power = power + 2.0;
        I(p, n) <+ white_noise(power, "lifecycle");
    end
endmodule
"#;

        for (initial, final_step, expected, phase) in [
            (false, false, 10.0, "middle point"),
            (false, true, 12.0, "final point of a multi-point analysis"),
            (true, true, 13.0, "single-point analysis"),
        ] {
            let mut device = device(source);
            device
                .try_set_analysis_step(initial, final_step)
                .expect("analysis-step lifecycle configures");

            let selected_backend = device
                .try_noise_sources(&[0.0])
                .expect("selected backend noise metadata evaluates");
            assert_eq!(selected_backend.len(), 1, "{phase}");
            assert!(
                (selected_backend[0].psd - expected).abs() < 1.0e-12,
                "{phase}"
            );

            let grouped = device
                .try_noise_processes_at_frequency(&[0.0], 1.0e3)
                .expect("canonical grouped metadata evaluates");
            assert_eq!(grouped.len(), 1, "{phase}");
            assert!((grouped[0].psd - expected).abs() < 1.0e-12, "{phase}");
        }
    }

    #[test]
    fn mismatched_canonical_artifact_is_rejected() {
        let compiler =
            rspice_veriloga::VerilogACompiler::new(rspice_veriloga::CompilerOptions::default());
        let first = "module mismatch(p,n); inout p,n; electrical p,n; analog I(p,n)<+white_noise(1.0); endmodule";
        let second = "module mismatch(p,n); inout p,n; electrical p,n; analog I(p,n)<+white_noise(2.0); endmodule";
        let model = compiler.compile(first).expect("first model compiles");
        let canonical = compiler
            .compile_canonical_ir(second)
            .expect("second artifact compiles");
        let error =
            VerilogADevice::try_new_with_canonical_ir("A1", Arc::new(model), &canonical, &[1, 0])
                .expect_err("source-mismatched artifact must fail");
        assert!(
            error.to_string().contains("artifact/model mismatch"),
            "{error}"
        );
    }

    #[test]
    fn canonical_validator_rejects_corrupt_grounded_current_stamp_endpoints() {
        use rspice_veriloga::codegen::StampIndex;

        fn compile_pair(
            source: &str,
        ) -> (
            rspice_veriloga::CompiledModel,
            rspice_veriloga::canonical_ir::CanonicalIrArtifact,
        ) {
            let compiler =
                rspice_veriloga::VerilogACompiler::new(rspice_veriloga::CompilerOptions::default());
            (
                compiler
                    .compile(source)
                    .expect("grounded current model compiles"),
                compiler
                    .compile_canonical_ir(source)
                    .expect("grounded current canonical IR compiles"),
            )
        }

        for (module_name, contribution) in [
            ("current_to_ground", "I(p, 0) <+ V(p, 0)"),
            ("current_from_ground", "I(0, p) <+ V(p, 0)"),
        ] {
            let source = format!(
                "module {module_name}(p, spare); inout p, spare; electrical p, spare; analog {contribution}; endmodule"
            );
            let (model, canonical) = compile_pair(&source);
            VerilogADevice::try_new_with_canonical_ir(
                "Avalid",
                Arc::new(model.clone()),
                &canonical,
                &[1, 2],
            )
            .expect("valid grounded current stamp matches canonical endpoints");

            let source_row = model.stamp_programs[0]
                .stamp_locations
                .iter()
                .position(|location| !matches!(location.row, StampIndex::Ground))
                .expect("grounded current stamp has one circuit row");

            for corrupt_row in [
                StampIndex::Terminal(1),
                StampIndex::Terminal(usize::MAX),
                StampIndex::Branch(0),
            ] {
                let mut corrupt = model.clone();
                corrupt.stamp_programs[0].stamp_locations[source_row].row = corrupt_row;
                let error = VerilogADevice::try_new_with_canonical_ir(
                    "Acorrupt",
                    Arc::new(corrupt),
                    &canonical,
                    &[1, 2],
                )
                .expect_err("corrupt grounded current endpoint must be rejected");
                let message = error.to_string();
                assert!(
                    message.contains("artifact/model mismatch")
                        || message.contains("invalid canonical IR"),
                    "{error}"
                );
            }

            let mut reversed = model;
            reversed.stamp_programs[0].stamp_locations[source_row].sign *= -1.0;
            let error = VerilogADevice::try_new_with_canonical_ir(
                "Areversed",
                Arc::new(reversed),
                &canonical,
                &[1, 2],
            )
            .expect_err("reversed grounded current endpoint must be rejected");
            let message = error.to_string();
            assert!(
                message.contains("artifact/model mismatch")
                    || message.contains("invalid canonical IR"),
                "{error}"
            );
        }
    }

    #[test]
    fn canonical_validator_rejects_corrupt_grouped_noise_injection_routing() {
        use rspice_veriloga::codegen::StampIndex;

        let source = r#"
module corrupt_noise_routing(p, n);
    inout p, n; electrical p, n;
    analog I(p, n) <+ white_noise(1.0, "routing");
endmodule
"#;
        let compiler =
            rspice_veriloga::VerilogACompiler::new(rspice_veriloga::CompilerOptions::default());
        let model = compiler.compile(source).expect("noise model compiles");
        let canonical = compiler
            .compile_canonical_ir(source)
            .expect("canonical noise model compiles");
        VerilogADevice::try_new_with_canonical_ir(
            "Avalid",
            Arc::new(model.clone()),
            &canonical,
            &[1, 0],
        )
        .expect("uncorrupted grouped-noise routing constructs");

        let assert_rejected = |corrupt: rspice_veriloga::CompiledModel, defect: &str| {
            let error = VerilogADevice::try_new_with_canonical_ir(
                "Acorrupt",
                Arc::new(corrupt),
                &canonical,
                &[1, 0],
            )
            .expect_err(defect);
            assert!(
                error.to_string().contains("artifact/model mismatch"),
                "{defect}: {error}"
            );
        };

        let mut endpoint_redirect = model.clone();
        endpoint_redirect.noise_sources[0].injections[0].pos = StampIndex::Terminal(1);
        assert_rejected(endpoint_redirect, "redirected endpoint must be rejected");

        let mut out_of_bounds_program = model.clone();
        out_of_bounds_program.noise_sources[0].injections[0].program_idx =
            out_of_bounds_program.stamp_programs.len();
        assert_rejected(
            out_of_bounds_program,
            "out-of-bounds program identity must be rejected",
        );

        let mut wrong_kind = model.clone();
        wrong_kind.noise_sources[0].injections[0].is_current = false;
        assert_rejected(wrong_kind, "mismatched contribution kind must be rejected");

        let mut wrong_ordinal = model.clone();
        wrong_ordinal.noise_sources[0].injections[0].branch_ordinal = Some(0);
        assert_rejected(wrong_ordinal, "mismatched branch ordinal must be rejected");

        let mut wrong_sign = model;
        wrong_sign.noise_sources[0].injections[0].rhs_sign = 1.0;
        assert_rejected(wrong_sign, "wrong RHS sign must be rejected");
    }

    #[test]
    fn contribution_current_suffix_preserves_solver_feedback() {
        let source = r#"
module current_suffix_feedback(p, n);
    inout p, n; electrical p, n;
    real sensed, required;
    analog begin
        sensed = I(p, n);
        required = 0.5 * sensed + V(p,n);
        I(p, n) <+ required + white_noise(1.0, "live");
    end
endmodule
"#;
        let compiler =
            rspice_veriloga::VerilogACompiler::new(rspice_veriloga::CompilerOptions::default());
        let model = compiler.compile(source).expect("feedback model compiles");
        let canonical = compiler
            .compile_canonical_ir(source)
            .expect("feedback canonical IR compiles");
        let mut device =
            VerilogADevice::try_new_with_canonical_ir("A1", Arc::new(model), &canonical, &[1, 0])
                .expect("current-dependent assignments use the solver current");
        device.set_internal_node_indices(&[2]);
        device.update_all_voltages(&[1.0, -2.0]);
        assert_eq!(device.try_evaluate().unwrap(), [2.0, -2.0, -2.0]);
        device.observe_variables(&canonical).unwrap();
        assert_eq!(device.variable("sensed"), Some(2.0));
        let sources = device.try_noise_sources(&[1.0, -2.0]).unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].psd, 1.0);
    }

    #[test]
    fn mixed_deterministic_noise_operator_metadata_dependency_fails_closed() {
        let source = r#"
module mixed_operator_metadata(p, n);
    inout p, n; electrical p, n;
    real mixed;
    analog begin
        mixed = absdelay(V(p, n) + white_noise(1.0, "inner"), 1.0e-9);
        I(p, n) <+ white_noise(mixed, "outer");
    end
endmodule
"#;
        let compiler =
            rspice_veriloga::VerilogACompiler::new(rspice_veriloga::CompilerOptions::default());
        let model = compiler
            .compile(source)
            .expect("mixed operator model compiles");
        let canonical = compiler
            .compile_canonical_ir(source)
            .expect("mixed operator canonical IR compiles");
        // The artifact matches the model, so the instance is sound for every
        // analysis that does not read noise metadata and must construct. What
        // the CFG cannot lower is the metadata itself, and that refusal
        // belongs to noise.
        let mut device =
            VerilogADevice::try_new_with_canonical_ir("A1", Arc::new(model), &canonical, &[1, 0])
                .expect("unlowerable noise metadata must not block construction");
        device
            .try_set_analysis_type(3)
            .expect("noise analysis configures");
        let error = device
            .try_noise_processes_at_frequency(&[0.0], 1.0e3)
            .expect_err("zero-primal substitution must not corrupt later PSD metadata");
        assert_eq!(
            error.to_string(),
            "Noise analysis cannot use module 'mixed_operator_metadata': RSpice could not \
             compile its noise sources."
        );
    }

    #[test]
    #[cfg(feature = "native")]
    fn indexed_noise_shadows_require_a_declared_process_identity() {
        let source = r#"module bad_noise(p,n); inout p,n; electrical p,n;
            real values[0:1]; integer index;
            analog begin index=V(p,n)>0.0; values[index]=white_noise(1.0,"source");
                I(p,n)<+values[index]; end endmodule"#;
        let compiler = rspice_veriloga::VerilogACompiler::default();
        let mut model = compiler.compile(source).unwrap();
        let canonical = compiler.compile_canonical_ir(source).unwrap();
        let shadow = model
            .variable_names
            .iter_mut()
            .find(|name| name.contains("@dN0"))
            .expect("fixture carries an array noise shadow");
        *shadow = shadow.replace("@dN0", "@dN999999").into();
        let Err(error) =
            VerilogADevice::try_new_with_canonical_ir("A1", Arc::new(model), &canonical, &[1, 0])
        else {
            panic!("an undeclared noise identity must not be discarded");
        };
        assert!(
            error.to_string().contains("malformed derivative shadow"),
            "{error}"
        );
    }

    #[test]
    fn runtime_indexed_noise_assignment_preserves_power_and_index_errors() {
        let source = r#"
module indexed_noise_metadata(p, n);
    inout p, n; electrical p, n;
    parameter integer offset=0; real values[0:1]; integer index;
    analog begin
        index = (V(p, n) > 0.0)+offset;
        values[index] = white_noise(1.0+index, "indexed");
        I(p, n) <+ (2.0+index)*values[index];
    end
endmodule
"#;
        let compiler =
            rspice_veriloga::VerilogACompiler::new(rspice_veriloga::CompilerOptions::default());
        let model = compiler.compile(source).expect("indexed model compiles");
        let canonical = compiler
            .compile_canonical_ir(source)
            .expect("indexed canonical IR compiles");
        let mut device =
            VerilogADevice::try_new_with_canonical_ir("A1", Arc::new(model), &canonical, &[1, 0])
                .unwrap();
        device.try_set_analysis_type(3).unwrap();
        // PSD times squared injection gain gives 1*2^2=4 and 2*3^2=18.
        for (bias, psd, gain, power) in [
            (-1.0, 1.0, -2.0, 4.0),
            (1.0, 2.0, -3.0, 18.0),
            (-1.0, 1.0, -2.0, 4.0),
        ] {
            let processes = device
                .try_noise_processes_at_frequency(&[bias], 1.0e3)
                .unwrap();
            assert_eq!(processes.len(), 1);
            assert_eq!(processes[0].psd, psd);
            assert_eq!(processes[0].injections.len(), 1);
            let injection = &processes[0].injections[0];
            assert_eq!(injection.gain.re, gain);
            assert_eq!(injection.gain.im, 0.0);
            assert_eq!(processes[0].psd * injection.gain.norm_sqr(), power);
        }
        for offset in [-2.0, 2.0] {
            device.try_set_parameter("offset", offset).unwrap();
            device.try_resolve_parameter_defaults().unwrap();
            let error = device
                .try_noise_processes_at_frequency(&[0.0], 1.0e3)
                .expect_err("invalid noise assignment indices must remain errors");
            assert!(error.to_string().contains("index"), "{error}");
        }
        device.try_set_parameter("offset", 0.0).unwrap();
        device.try_resolve_parameter_defaults().unwrap();
        let processes = device
            .try_noise_processes_at_frequency(&[1.0], 1.0e3)
            .unwrap();
        assert_eq!(processes[0].psd, 2.0);
        assert_eq!(processes[0].injections[0].gain.re, -3.0);
    }

    #[test]
    fn reused_opposite_injections_cancel_before_power_is_taken() {
        let mut device = device(
            r#"
module cancel_noise(p, n);
    inout p, n;
    electrical p, n;
    real process;
    analog begin
        process = white_noise(2.0, "shared");
        I(p, n) <+ process;
        I(p, n) <+ -process;
    end
endmodule
"#,
        );
        let processes = device
            .try_noise_processes_at_frequency(&[0.0], 1.0e3)
            .expect("coherent process evaluates");
        assert_eq!(processes.len(), 1);
        let gain = processes[0]
            .injections
            .iter()
            .map(|injection| injection.gain)
            .sum::<num_complex::Complex64>();
        assert!(gain.norm() < 1.0e-12, "residual gain {gain:?}");
    }

    #[test]
    fn direct_and_delayed_reuse_cancel_at_half_period() {
        let delay = 1.0e-3;
        let mut device = device(
            r#"
module delayed_cancel(p, n);
    inout p, n;
    electrical p, n;
    real process;
    analog begin
        process = white_noise(1.0, "shared");
        I(p, n) <+ process + absdelay(process, 1.0e-3, 1.0e-3);
    end
endmodule
"#,
        );
        let processes = device
            .try_noise_processes_at_frequency(&[0.0], 0.5 / delay)
            .expect("delayed process evaluates");
        let gain = processes[0].injections[0].gain;
        assert!(gain.norm() < 1.0e-10, "residual delayed gain {gain:?}");
    }

    #[test]
    fn multiplicity_scales_current_and_potential_injection_amplitudes() {
        let mut device = device(
            r#"
module mixed_mfactor(p, n);
    inout p, n;
    electrical p, n;
    branch(p,n) current_source, voltage_source;
    real process;
    analog begin
        process = white_noise(1.0, "shared");
        I(current_source) <+ process;
        V(voltage_source) <+ process;
    end
endmodule
"#,
        );
        device.set_multiplicity(4.0);
        let processes = device
            .try_noise_processes_at_frequency(&[0.0, 0.0], 1.0e3)
            .expect("mixed multiplicity process evaluates");
        assert_eq!(processes.len(), 1);
        assert_eq!(processes[0].injections.len(), 2);
        let mut magnitudes = processes[0]
            .injections
            .iter()
            .map(|injection| injection.gain.norm())
            .collect::<Vec<_>>();
        magnitudes.sort_by(f64::total_cmp);
        assert!((magnitudes[0] - 0.5).abs() < 1.0e-12);
        assert!((magnitudes[1] - 2.0).abs() < 1.0e-12);
    }

    #[test]
    fn legacy_two_source_artifact_gets_distinct_dense_process_ids() {
        let source = r#"
module legacy_noise(p, n);
    inout p, n;
    electrical p, n;
    analog begin
        I(p, n) <+ white_noise(2.0, "first");
        I(p, n) <+ white_noise(3.0, "second");
    end
endmodule
"#;
        let compiler =
            rspice_veriloga::VerilogACompiler::new(rspice_veriloga::CompilerOptions::default());
        let mut model = compiler.compile(source).expect("legacy model compiles");
        let canonical = compiler
            .compile_canonical_ir(source)
            .expect("legacy canonical model compiles");
        for source in &mut model.noise_sources {
            source.process_id = 0;
            source.injections.clear();
        }
        model.noise_process_schema = 0;
        let mut device =
            VerilogADevice::try_new_with_canonical_ir("A1", Arc::new(model), &canonical, &[1, 0])
                .expect("legacy noise device constructs");
        device
            .try_set_analysis_type(3)
            .expect("noise analysis configures");
        let processes = device
            .try_noise_processes_at_frequency(&[0.0], 1.0e3)
            .expect("legacy sources migrate independently");
        assert_eq!(processes.len(), 2);
        assert_eq!(processes[0].process_id, 0);
        assert_eq!(processes[1].process_id, 1);
        assert_eq!(processes[0].name, "first");
        assert_eq!(processes[1].name, "second");
        assert!((processes[0].psd - 2.0).abs() < 1.0e-12);
        assert!((processes[1].psd - 3.0).abs() < 1.0e-12);
    }

    #[test]
    fn indirect_current_constraint_uses_branch_row_and_voltage_multiplicity() {
        let source = r#"
module indirect_current_noise(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n): V(p, n) == -white_noise(1.0, "constraint");
endmodule
"#;
        let compiler =
            rspice_veriloga::VerilogACompiler::new(rspice_veriloga::CompilerOptions::default());
        let model = compiler.compile(source).expect("noise model compiles");
        assert!(model.stamp_programs[0].indirect);
        assert!(model.noise_sources[0].is_current);
        assert_eq!(model.noise_sources[0].branch_ordinal, Some(0));
        let canonical = compiler
            .compile_canonical_ir(source)
            .expect("canonical noise model compiles");
        let mut device =
            VerilogADevice::try_new_with_canonical_ir("A1", Arc::new(model), &canonical, &[1, 0])
                .expect("indirect-current noise device constructs");
        device.set_branch_current_indices(&[2]);
        device.set_multiplicity(4.0);
        device
            .try_set_analysis_type(3)
            .expect("noise analysis configures");
        let processes = device
            .try_noise_processes_at_frequency(&[0.0, 0.0, 0.0], 1.0e3)
            .expect("indirect-current noise evaluates");
        assert_eq!(processes.len(), 1);
        assert_eq!(processes[0].injections.len(), 1);
        assert_eq!(processes[0].injections[0].node_pos, 2);
        assert_eq!(processes[0].injections[0].node_neg, 0);
        assert!((processes[0].injections[0].gain.norm() - 0.5).abs() < 1.0e-12);
    }
}

#[test]
fn noise_metadata_resolves_derivatives_at_the_source_definition() {
    for (body, expected) in [
        (
            r#"I(y)<+white_noise(ddx(V(x)*V(x),V(x)),"direct");"#,
            vec![2.],
        ),
        (
            r#"I(y)<+white_noise(4.0+ddx(ddx(V(x)*V(x),V(x)),V(x)),"nested");"#,
            vec![6.],
        ),
        (
            r#"t=ddx(V(x)*V(x),V(x)); I(y)<+white_noise(t,"temp");"#,
            vec![2.],
        ),
        (
            r#"t=ddx(V(x)*V(x),V(x)); I(y)<+t+white_noise(t,"temp");"#,
            vec![2.],
        ),
        (
            r#"t=V(x)*V(x); I(y)<+t+white_noise(ddx(t,V(x)),"variable");"#,
            vec![2.],
        ),
        (
            r#"t=V(x)*V(x); I(y)<+white_noise(t,"a"); t=5.0; I(y)<+white_noise(t,"b");"#,
            vec![1., 5.],
        ),
        (
            r#"t=V(x)*V(x); I(y)<+white_noise(t,"a")+white_noise(1+t,"b");"#,
            vec![1., 2.],
        ),
        (
            r#"t=V(x)*V(x); I(y)<+white_noise(ddx(t,V(x)),"a"); t=5.0*V(x); I(y)<+white_noise(ddx(t,V(x)),"b");"#,
            vec![2., 5.],
        ),
    ] {
        let source = format!(
            "module metadata(x,y); inout x,y; electrical x,y; real t; analog begin {body} end endmodule"
        );
        let report = VerilogACompiler::default()
            .compile_runtime(&source, None)
            .unwrap();
        let mut device = rspice_veriloga::device::VerilogADevice::try_new_with_canonical_ir(
            "X",
            report.model,
            &report.canonical_ir,
            &[1, 2],
        )
        .unwrap();
        device.try_set_analysis_type(3).unwrap();
        let sources = device.try_noise_sources(&[1., 0.]).unwrap();
        assert_eq!(sources.len(), expected.len(), "{body}");
        for (index, (source, psd)) in sources.iter().zip(&expected).enumerate() {
            assert_eq!(source.process_id, index);
            assert_eq!(source.psd, *psd, "{body}");
        }
    }
    let source = r#"module metadata(x,y); inout x,y; electrical x,y;
        real t,src; analog begin
            t=V(x)*V(x);
            src=flicker_noise(ddx(t,V(x)),ddx(t,V(x)),"shared");
            I(y)<+src;
            I(x)<+2.0*src;
            t=7.0;
        end endmodule"#;
    let report = VerilogACompiler::default()
        .compile_runtime(source, None)
        .unwrap();
    let mut device = rspice_veriloga::device::VerilogADevice::try_new_with_canonical_ir(
        "X",
        report.model,
        &report.canonical_ir,
        &[1, 2],
    )
    .unwrap();
    device.try_set_analysis_type(3).unwrap();
    let raw = device.try_noise_sources(&[1., 0.]).unwrap();
    assert_eq!(raw.len(), 1);
    assert_eq!((raw[0].psd, raw[0].exponent), (2.0, Some(2.0)));
    for frequency in [1.0, 2.0, 4.0] {
        let sources = device
            .try_noise_processes_at_frequency(&[1., 0.], frequency)
            .unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].injections.len(), 2);
        assert_eq!((sources[0].psd, sources[0].exponent), (2.0, Some(2.0)));
    }
}
