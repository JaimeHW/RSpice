use rspice_core::{Engine, Netlist};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static FIXTURE_ID: AtomicU64 = AtomicU64::new(0);

fn write_model(source: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!(
        "rspice_coherent_noise_{}_{}_{}.va",
        std::process::id(),
        std::thread::current()
            .name()
            .unwrap_or("test")
            .replace("::", "_"),
        FIXTURE_ID.fetch_add(1, Ordering::Relaxed),
    ));
    let mut file = std::fs::File::create(&path).expect("create Verilog-A noise fixture");
    file.write_all(source.as_bytes())
        .expect("write Verilog-A noise fixture");
    path
}

fn dynamic_range_source() -> &'static str {
    r#"
`include "disciplines.vams"
module dynamic_range_noise(p, n);
    inout p, n;
    electrical p, n;
    real process;
    analog begin
        process = white_noise(1.0, "residual");
        I(p, n) <+ 1.0e16 * process;
        I(p, n) <+ process;
        I(p, n) <+ -1.0e16 * process;
    end
endmodule
"#
}

fn deck_path(path: &std::path::Path) -> String {
    path.display().to_string().replace('\\', "/")
}

fn shared_twice_source() -> &'static str {
    r#"
`include "disciplines.vams"
module shared_twice(p, n);
    inout p, n;
    electrical p, n;
    real process;
    analog begin
        process = white_noise(1.0, "shared");
        I(p, n) <+ process;
        I(p, n) <+ process;
    end
endmodule
"#
}

/// Output amplitude densities at V(a)=2. Each inline occurrence is a
/// separate unit process. Two uses of b are one coherent sample.
#[test]
fn inline_noise_transfers_match_their_zero_noise_derivatives() {
    let frequencies = [1., 10.];
    let omega = frequencies.map(|f| f * std::f64::consts::TAU);
    let lp = omega.map(|w| 1. / (1. + (0.25 * w).powi(2)).sqrt());
    let sample = r#"white_noise(1,"thermal")"#;
    for (expression, density) in [
        ("@", [1.; 2]),
        ("(1+@)*V(a)", [2.; 2]),
        ("(1+@)*(1+@)", [2.; 2]),
        ("pow(2+@,2)", [4.; 2]),
        ("sin(1+@)", [1.0f64.cos(); 2]),
        ("exp(1+@)", [std::f64::consts::E; 2]),
        (r#"$table_model(1+@,"0 0;2 8")"#, [4.; 2]),
        ("2/(1+@)", [2.; 2]),
        ("ddt(@)", omega),
        ("absdelay(@,0.125)", [1.; 2]),
        ("laplace_nd(@,{1},{1,0.25})", lp),
        ("ddt(absdelay(@,0.125))", omega),
        (
            "laplace_nd(ddt(@),{1},{1,0.25})",
            [omega[0] * lp[0], omega[1] * lp[1]],
        ),
        ("(V(a)>0 ? @ : 0)", [1.; 2]),
        ("@-@", [0.; 2]),
        ("@+@", [2.; 2]),
    ] {
        for inline in [true, false] {
            let pre = if inline {
                String::new()
            } else {
                format!("b={sample};")
            };
            let value = expression.replace('@', if inline { sample } else { "b" });
            let model = write_model(&format!(
                "module dut(a,y); inout a,y; electrical a,y; real b;
                 analog begin {pre} V(y)<+V(a)+({value}); end endmodule"
            ));
            let deck = Netlist::parse(&format!(
                "* nonlinear noise\nVa a 0 DC 2 AC 1\nX1 a y dut\nRy y 0 1k\n.va \"{}\" dut\n.end\n",
                deck_path(&model)
            )).unwrap();
            let engine = Engine::default();
            let output = engine
                .build_circuit(&deck)
                .unwrap()
                .get_node_by_name("y")
                .unwrap();
            let points = engine
                .run_noise(&deck, output, &frequencies, 300.15)
                .unwrap();
            let _ = std::fs::remove_file(model);
            let expected = if inline && expression.matches('@').count() == 2 {
                [std::f64::consts::SQRT_2; 2]
            } else {
                density
            };
            assert_eq!(points.len(), expected.len());
            for (point, expected) in points.iter().zip(expected) {
                let actual = point.output_noise_density.sqrt();
                assert!(
                    (actual - expected).abs() < 1e-9 + 1e-6 * expected,
                    "{pre} {value}: {actual} vs {expected}"
                );
            }
        }
    }
}

#[test]
fn ordinary_adjoint_sums_reused_process_injections_before_squaring() {
    let model = write_model(shared_twice_source());
    let deck = format!(
        "* coherent Verilog-A output noise\nR1 out 0 1\nX1 out 0 shared_twice\n.va \"{}\" shared_twice\n.end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).expect("coherent noise deck parses");
    let circuit = Engine::default()
        .build_circuit(&netlist)
        .expect("coherent noise circuit builds");
    let output = circuit.get_node_by_name("out").expect("output node");
    let result = Engine::default()
        .run_noise(&netlist, output, &[1.0e3], 300.15)
        .expect("ordinary noise succeeds");
    assert_eq!(result.len(), 1);
    assert!(
        (result[0].output_noise_density - 4.0).abs() < 1.0e-10,
        "expected |1+1|^2 = 4 V^2/Hz, got {}",
        result[0].output_noise_density
    );
    let _ = std::fs::remove_file(model);
}

#[test]
fn port_covariance_uses_the_same_coherent_process_amplitude() {
    let model = write_model(shared_twice_source());
    let deck = format!(
        "* coherent Verilog-A port noise\nVPORT out 0 0\nX1 out 0 shared_twice\n.va \"{}\" shared_twice\n.end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).expect("coherent port-noise deck parses");
    let result = Engine::default()
        .run_port_noise_correlation_with_abort(
            &netlist,
            &["VPORT".to_string()],
            &[1.0e3],
            300.15,
            &rspice_core::NoAbort,
        )
        .expect("port-noise covariance succeeds");
    let covariance = result[0].current_correlation[0][0];
    assert!(covariance.im.abs() < 1.0e-12);
    assert!(
        (covariance.re - 4.0).abs() < 1.0e-10,
        "expected |1+1|^2 = 4 A^2/Hz, got {covariance:?}"
    );
    let _ = std::fs::remove_file(model);
}

#[test]
fn ordinary_adjoint_retains_small_residual_between_large_injections() {
    let model = write_model(dynamic_range_source());
    let deck = format!(
        "* compensated coherent Verilog-A output noise\nR1 out 0 1\nX1 out 0 dynamic_range_noise\n.va \"{}\" dynamic_range_noise\n.end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).expect("dynamic-range noise deck parses");
    let circuit = Engine::default()
        .build_circuit(&netlist)
        .expect("dynamic-range noise circuit builds");
    let output = circuit.get_node_by_name("out").expect("output node");
    let result = Engine::default()
        .run_noise(&netlist, output, &[1.0e3], 300.15)
        .expect("dynamic-range ordinary noise succeeds");
    assert!(
        (result[0].output_noise_density - 1.0).abs() < 1.0e-10,
        "expected retained unit residual, got {}",
        result[0].output_noise_density
    );
    let _ = std::fs::remove_file(model);
}

#[test]
fn port_covariance_retains_small_residual_between_large_injections() {
    let model = write_model(dynamic_range_source());
    let deck = format!(
        "* compensated coherent Verilog-A port noise\nVPORT out 0 0\nX1 out 0 dynamic_range_noise\n.va \"{}\" dynamic_range_noise\n.end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).expect("dynamic-range port deck parses");
    let result = Engine::default()
        .run_port_noise_correlation_with_abort(
            &netlist,
            &["VPORT".to_string()],
            &[1.0e3],
            300.15,
            &rspice_core::NoAbort,
        )
        .expect("dynamic-range port covariance succeeds");
    let covariance = result[0].current_correlation[0][0];
    assert!(covariance.im.abs() < 1.0e-12);
    assert!(
        (covariance.re - 1.0).abs() < 1.0e-10,
        "expected retained unit residual, got {covariance:?}"
    );
    let _ = std::fs::remove_file(model);
}

#[test]
fn grouped_engine_prepass_does_not_evaluate_untaken_invalid_psd() {
    let model = write_model(
        r#"
`include "disciplines.vams"
module inactive_invalid_noise(p, n);
    inout p, n; electrical p, n;
    parameter real enable = 0.0;
    real hidden;
    analog begin
        if (enable) hidden = white_noise(-1.0, "inactive");
        I(p, n) <+ hidden;
    end
endmodule
"#,
    );
    let deck = format!(
        "* inactive grouped noise\nR1 out 0 1\nX1 out 0 inactive_invalid_noise\n.va \"{}\" inactive_invalid_noise\n.end\n",
        deck_path(&model)
    );
    let netlist = Netlist::parse(&deck).expect("inactive noise deck parses");
    let circuit = Engine::default()
        .build_circuit(&netlist)
        .expect("inactive noise circuit builds");
    let output = circuit.get_node_by_name("out").expect("output node");
    let result = Engine::default()
        .run_noise(&netlist, output, &[1.0e3], 300.15)
        .expect("untaken invalid PSD never reaches the eager scalar prepass");
    assert!(
        result[0].contribution_catalog.iter().any(|identity| {
            identity.device.eq_ignore_ascii_case("X1")
                && identity
                    .mechanism
                    .as_deref()
                    .is_some_and(|mechanism| mechanism.eq_ignore_ascii_case("INACTIVE"))
        }),
        "inactive structural process must remain in the contribution catalog: {:?}",
        result[0].contribution_catalog
    );
    let _ = std::fs::remove_file(model);
}

#[test]
fn schema_zero_scalar_noise_remains_visible_to_ordinary_and_port_analysis() {
    let source = r#"
`include "disciplines.vams"
module legacy_scalar_noise(p, n);
    inout p, n; electrical p, n;
    analog I(p, n) <+ white_noise(2.0, "legacy");
endmodule
"#;
    let model_path = write_model(source);
    let compiler =
        rspice_veriloga::VerilogACompiler::new(rspice_veriloga::CompilerOptions::default());
    let mut model = compiler.compile(source).expect("legacy model compiles");
    model.noise_process_schema = 0;
    for noise in &mut model.noise_sources {
        noise.process_id = 0;
        noise.injections.clear();
    }
    #[cfg(not(feature = "veriloga-native"))]
    rspice_core::register_precompiled_veriloga_model(&model_path, model)
        .expect("portable legacy model registers without canonical IR");
    #[cfg(feature = "veriloga-native")]
    {
        let canonical = compiler
            .compile_canonical_ir(source)
            .expect("legacy canonical IR compiles");
        rspice_core::register_precompiled_veriloga_runtime_with_dependencies(
            &model_path,
            std::slice::from_ref(&model_path),
            model,
            canonical,
        )
        .expect("native legacy runtime registers");
    }

    let ordinary_deck = format!(
        "* legacy scalar ordinary noise\nR1 out 0 1\nX1 out 0 legacy_scalar_noise\n.va \"{}\" legacy_scalar_noise\n.end\n",
        deck_path(&model_path)
    );
    let ordinary = Netlist::parse(&ordinary_deck).expect("ordinary legacy deck parses");
    let circuit = Engine::default()
        .build_circuit(&ordinary)
        .expect("ordinary legacy circuit builds");
    let output = circuit.get_node_by_name("out").expect("output node");
    let result = Engine::default()
        .run_noise(&ordinary, output, &[1.0e3], 300.15)
        .expect("ordinary legacy scalar noise succeeds");
    assert!((result[0].output_noise_density - 2.0).abs() < 1.0e-10);

    let port_deck = format!(
        "* legacy scalar port noise\nVPORT out 0 0\nX1 out 0 legacy_scalar_noise\n.va \"{}\" legacy_scalar_noise\n.end\n",
        deck_path(&model_path)
    );
    let port = Netlist::parse(&port_deck).expect("port legacy deck parses");
    let result = Engine::default()
        .run_port_noise_correlation_with_abort(
            &port,
            &["VPORT".to_string()],
            &[1.0e3],
            300.15,
            &rspice_core::NoAbort,
        )
        .expect("port legacy scalar noise succeeds");
    assert!((result[0].current_correlation[0][0].re - 2.0).abs() < 1.0e-10);
    let _ = std::fs::remove_file(model_path);
}

// A reused random process is one source. Its direct and delayed paths
// cancel at 100 kHz and reinforce at 150 kHz. A distinct process with the
// same label leaves a known floor at the null. Check the two quadratures
// of the deterministic transfer independently of the density calculation.
#[test]
fn coherent_delay_notches_keep_the_independent_floor_and_complex_gain() {
    use rspice_core::NoAbort;

    let model = write_model(
        r#"
        module echo(a,y);
            inout a,y; electrical a,y;
            real x;
            analog begin
                x=white_noise(1e-12,"thermal");
                V(y)<+2*V(a)-absdelay(V(a),10e-6)
                     +x-absdelay(x,10e-6)+white_noise(1e-24,"thermal");
            end
        endmodule"#,
    );
    let deck = Netlist::parse(&format!(
        "* coherent echo\nVa a 0 DC 0.25 AC 1\nX1 a y echo\nRy y 0 1k\n.va \"{}\" echo\n.end\n",
        deck_path(&model)
    ))
    .unwrap();
    let engine = Engine::default();
    let frequencies = [
        1., 12345., 99999.998, 100000., 100000.002, 150000., 199999., 227331.,
    ];
    let circuit = engine.build_circuit(&deck).unwrap();
    let y = circuit.get_node_by_name("y").unwrap();
    let tf = engine
        .run_transfer_function_with_abort(&deck, "y", None, false, "Va", &NoAbort)
        .unwrap();
    assert!((tf.gain - 1.).abs() < 1e-12);
    let ac = engine.run_ac(&deck, &frequencies).unwrap();
    let noise = engine.run_noise(&deck, y, &frequencies, 300.15).unwrap();
    let _ = std::fs::remove_file(model);
    assert_eq!(ac.len(), frequencies.len());
    assert_eq!(noise.len(), frequencies.len());
    for ((f, point), density) in frequencies.into_iter().zip(ac).zip(noise) {
        let index = point
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("y"))
            .unwrap();
        let response = point.voltages[index];
        let phase = std::f64::consts::TAU * f / 100000.;
        assert!(
            (response.re - (2. - phase.cos())).abs() < 2e-12,
            "real at {f} Hz: {response:?}"
        );
        assert!(
            (response.im - phase.sin()).abs() < 2e-12,
            "imaginary at {f} Hz: {response:?}"
        );
        let target = 1e-24 + 4e-12 * (phase / 2.).sin().powi(2);
        let actual = density.output_noise_density;
        assert!(
            (actual - target).abs() <= 1e-31 + 2e-9 * target,
            "at {f} Hz: {actual:e} vs {target:e} V²/Hz"
        );
    }
}
