use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

use rspice_veriloga::{
    CompileDiagnosticPhase, CompileDiagnosticSeverity, CompileError, CompileSourcePosition,
    CompilerOptions, PhaseTiming, PipelineControl, PipelineMetrics, PipelinePhase,
    RuntimeAbiParameterValue, RuntimeArtifactIntegrityError, RuntimeQualificationOptions,
    RuntimeTarget, RuntimeTargetMaturity, RuntimeTargetReadiness, VerilogACompiler,
    compile_diagnostics,
};

/// Portable generated Rust is required; the interpreter is refused.
const GENERATED_RUST_REQUIRED: RuntimeQualificationOptions = RuntimeQualificationOptions {
    generated_rust: true,
    interpreter_fallback: rspice_veriloga::InterpreterFallbackPolicy::Reject,
    ..RuntimeQualificationOptions::NONE
};

/// The host-native JIT is required; the interpreter is refused.
const NATIVE_REQUIRED: RuntimeQualificationOptions = RuntimeQualificationOptions {
    native_x64_jit: true,
    interpreter_fallback: rspice_veriloga::InterpreterFallbackPolicy::Reject,
    ..RuntimeQualificationOptions::NONE
};

const SENSOR_BRIDGE_SOURCE: &str = "`include \"constants.vams\"\nmodule sensor_bridge(out, inp, inn);\n  parameter real gain = 100.0 from (0:inf);\n  analog V(out) <+ gain * (V(inp)-V(inn));\nendmodule\n";

const ZI_STATE_SOURCE: &str = r#"
module zi_state(p, n);
  inout p, n;
  electrical p, n;
  real sampled;
  analog begin
    sampled = zi_nd(V(p, n), '{1.0, 0.25}, '{1.0, -0.5}, 1.0e-6, 0.0);
    I(p, n) <+ sampled;
  end
endmodule
"#;

fn compiler() -> VerilogACompiler {
    VerilogACompiler::new(CompilerOptions::default())
}

#[test]
fn expression_lowering_errors_retain_the_innermost_authored_span() {
    // Semantic analysis refuses an undeclared name; code generation, a
    // call it cannot lower.
    for (expression, offending, phase) in [
        (
            "V(p,n) + missing",
            "missing",
            CompileDiagnosticPhase::Semantic,
        ),
        (
            "exp2(V(p,n))",
            "exp2(V(p,n))",
            CompileDiagnosticPhase::Semantic,
        ),
        (
            "ddx(exp2(V(p,n)),V(p,n))",
            "exp2(V(p,n))",
            CompileDiagnosticPhase::Semantic,
        ),
        (
            "V(p,n) + $vt(1,2)",
            "$vt(1,2)",
            CompileDiagnosticPhase::CodeGeneration,
        ),
    ] {
        let source = format!(
            "module bad(p,n);\ninout p,n; electrical p,n;\nanalog I(p,n) <+ {expression};\nendmodule\n"
        );
        for runtime in [false, true] {
            let error = if runtime {
                compiler().compile_runtime(&source, None).unwrap_err()
            } else {
                compiler().compile(&source).unwrap_err()
            };
            let diagnostics = compile_diagnostics(&source, &error);
            assert_eq!(diagnostics.len(), 1, "{error}");
            let diagnostic = &diagnostics[0];
            assert_eq!(diagnostic.phase, phase);
            let span = diagnostic.span.as_ref().expect("authored expression span");
            assert_eq!(
                &source[span.byte_start as usize..span.byte_end as usize],
                offending
            );
        }
    }
}

#[test]
fn parameter_setup_qualifies_with_context_queries_and_checked_expressions() {
    let source = r#"module setup(p,n); inout p,n; electrical p,n;
        parameter real g=2;
        parameter real array_values[0:1]={g,4};
        parameter integer k=1;
        parameter real x=$simparam("tnom",$simparam("imax"));
        parameter real y=array_values[k] from [0:limexp(g)];
        parameter real z=$temperature+$vt(g)+$mfactor+($port_connected(n)?1:0);
        analog I(p,n)<+(x+y+z)*V(p,n);
        endmodule"#;
    let settings = RuntimeQualificationOptions {
        native_x64_jit: cfg!(all(feature = "native", target_arch = "x86_64")),
        ..GENERATED_RUST_REQUIRED
    };
    let report = compiler()
        .compile_runtime_with_qualifications(source, None, settings)
        .unwrap();
    report.validate_integrity().unwrap();
    #[cfg(feature = "wasm-jit")]
    rspice_veriloga::wasm_jit::compile_model_value_module(&report.model, &report.canonical_ir)
        .unwrap();
}

#[test]
fn runtime_noise_count_tracks_processes_and_checks_both_artifacts() {
    for (body, expected) in [
        (
            "source=white_noise(1,\"same\"); I(p,n)<+source; V(q,n)<+2*source;",
            1,
        ),
        (
            "I(p,n)<+ddt(white_noise(1,\"same\"))+white_noise(2,\"same\");",
            2,
        ),
        ("I(p,n)<+slew(slew(3*white_noise(1,\"same\")));", 1),
        ("for(i=0;i<3;i=i+1) I(p,n)<+white_noise(1,\"same\");", 3),
        ("source=white_noise(1,\"unused\"); I(p,n)<+V(p,n);", 1),
        ("if(0) I(p,n)<+white_noise(1,\"disabled\");", 1),
    ] {
        let source = format!(
            "module noise_count(p,n,q); inout p,n,q; electrical p,n,q; integer i; real source; analog begin {body} end endmodule"
        );
        let qualifications = RuntimeQualificationOptions {
            generated_rust: true,
            native_x64_jit: cfg!(all(
                feature = "native",
                any(
                    target_arch = "x86_64",
                    all(
                        target_arch = "aarch64",
                        any(target_os = "macos", target_os = "linux", windows)
                    )
                )
            )),
            interpreter_fallback: rspice_veriloga::InterpreterFallbackPolicy::Reject,
            ..RuntimeQualificationOptions::NONE
        };
        let report = compiler()
            .compile_runtime_with_qualifications(&source, None, qualifications)
            .unwrap_or_else(|error| panic!("{body}: {error}"));
        assert_eq!(report.abi.noise_source_count, expected, "{body}");
        assert_eq!(report.model.noise_sources.len(), expected, "{body}");
        report.validate_integrity().unwrap();
        // Runtime Wasm availability additionally needs browser startup checks;
        // verify the model compiler product independently on this host.
        #[cfg(feature = "wasm-jit")]
        rspice_veriloga::wasm_jit::compile_model_value_module(&report.model, &report.canonical_ir)
            .unwrap_or_else(|error| panic!("{body}: {error}"));

        let mut missing_process = report.clone();
        missing_process.model.noise_sources.pop();
        assert!(matches!(
            missing_process.validate_integrity(),
            Err(RuntimeArtifactIntegrityError::AbiSurfaceMismatch)
        ));
        // Derive the expected count from canonical identities so mutating the
        // compiled vector and its reported count together cannot hide the loss.
        missing_process.abi.noise_source_count -= 1;
        assert!(matches!(
            missing_process.validate_integrity(),
            Err(RuntimeArtifactIntegrityError::AbiSurfaceMismatch)
        ));
    }
}

#[test]
fn implicit_integrator_state_classification_survives_hierarchy_and_serialization() {
    let source = r#"
module leaf(p,n); inout p,n; electrical p,n;
analog V(n)<+idt(V(p,n)); endmodule
module parent(p,n); inout p,n; electrical p,n,mid;
leaf first(p,mid); leaf second(mid,n); endmodule
"#;
    let report = compiler().compile_runtime(source, Some("parent")).unwrap();
    assert_eq!(report.model.internal_nodes, 3);
    assert_eq!(report.model.internal_state_nodes, [1, 2]);
    let encoded = serde_json::to_vec(&report.model).unwrap();
    let model: rspice_veriloga::CompiledModel = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(model.internal_state_nodes, [1, 2]);
    let mut device = rspice_veriloga::device::VerilogADevice::try_new_with_canonical_ir(
        "X1",
        model,
        &report.canonical_ir,
        &[1, 2],
    )
    .unwrap();
    device.try_set_internal_node_indices(&[3, 4, 5]).unwrap();
    assert_eq!(
        device.non_electrical_node_indices().collect::<Vec<_>>(),
        [4, 5]
    );
    device.try_set_branch_current_indices(&[6, 7]).unwrap();
    assert_eq!(
        device.non_electrical_node_indices().collect::<Vec<_>>(),
        [4, 5, 6, 7]
    );

    for indices in [vec![], vec![0, 2], vec![2, 1], vec![1, 1], vec![1, 3]] {
        let mut damaged = report.clone();
        damaged.model.internal_state_nodes = indices;
        assert!(matches!(
            damaged.validate_integrity(),
            Err(RuntimeArtifactIntegrityError::AbiSurfaceMismatch)
        ));
        assert!(
            rspice_veriloga::device::VerilogADevice::try_new_with_canonical_ir(
                "bad",
                damaged.model,
                &report.canonical_ir,
                &[1, 2],
            )
            .is_err()
        );
    }
    let mut damaged = report.canonical_ir.clone();
    damaged.mir.nodes[report.model.num_terminals + 1].is_state = false;
    assert!(damaged.validate().is_err());
}

#[test]
fn coupled_laplace_controls_survive_hierarchy_and_reject_mismatched_replay() {
    let source = r#"
module integrate(p,n); inout p,n; electrical p,n;
parameter real eps=1e-4;
analog V(n)<+laplace_nd(V(p,n),'{1},'{0,1},eps); endmodule
module parent(p,n); inout p,n; electrical p,n,mid;
integrate first(p,mid);
integrate #(.eps(2e-5)) second(mid,n);
endmodule
"#;
    let mut report = compiler().compile_runtime(source, Some("parent")).unwrap();
    let encoded = serde_json::to_vec(&report.model).unwrap();
    report.model = serde_json::from_slice(&encoded).unwrap();
    report.validate_integrity().unwrap();
    assert_eq!(
        report.model.coupled_laplace_tolerances,
        [(1, 1e-4), (2, 2e-5)]
    );
    report.model.coupled_laplace_tolerances[0].1 *= 10.0;
    assert!(matches!(
        report.validate_integrity(),
        Err(RuntimeArtifactIntegrityError::AbiSurfaceMismatch)
    ));
}

#[test]
fn runtime_integrity_rejects_modified_digital_control_flow() {
    let mut report = VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..CompilerOptions::default()
    })
    .compile_runtime(
        "module mixed(p,n,q); inout p,n; electrical p,n; output reg q; \
         initial #1 q=1'b1; analog I(p,n)<+V(p,n); endmodule",
        None,
    )
    .expect("mixed runtime report");
    report.validate_integrity().expect("pristine report");
    report.canonical_ir.digital.processes[0].function.blocks[0].terminator =
        rspice_veriloga::canonical_ir::CfgTerminator::Return;
    assert!(
        matches!(
            report.validate_integrity(),
            Err(RuntimeArtifactIntegrityError::InvalidCanonicalIr { .. })
        ),
        "changing digital behavior must invalidate the compiled artifact"
    );
}

#[test]
fn runtime_integrity_refuses_malformed_digital_tables_and_indices_without_panicking() {
    use rspice_veriloga::canonical_ir::digital::DigitalAnalogProbeTarget;
    use rspice_veriloga::canonical_ir::{
        CanonicalDigitalPlan, CfgTerminator, CfgValueKind, CfgValueType,
    };
    let report = VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..CompilerOptions::default()
    })
    .compile_runtime(
        "module mixed(p,n,q,w); inout p,n; electrical p,n; output reg q; output wire w; \
            real sampled; initial begin sampled=V(p,n); #1 q=1'b1; end \
            assign w=q; analog I(p,n)<+V(p,n); endmodule",
        None,
    )
    .unwrap();
    report.validate_integrity().unwrap();
    type Mutation = (&'static str, fn(&mut CanonicalDigitalPlan));
    let mutations: &[Mutation] = &[
        ("entry", |p| p.processes[0].function.entry = 999usize.into()),
        ("successor", |p| {
            p.processes[0].function.blocks[0].terminator = CfgTerminator::Jump {
                target: 999usize.into(),
                args: vec![],
            }
        }),
        ("instruction", |p| {
            p.processes[0].function.blocks[0].instructions[0].result = 999usize.into()
        }),
        ("parameter", |p| {
            p.processes[0].function.blocks[0]
                .params
                .push(999usize.into())
        }),
        ("operand", |p| {
            p.processes[0].function.values[0].kind = CfgValueKind::DigitalBitwiseNot {
                input: 999usize.into(),
            }
        }),
        ("shape", |p| {
            p.processes[0].function.values[0].value_type = CfgValueType::Lanes(999usize.into())
        }),
        ("block ID", |p| {
            p.processes[0].function.blocks[0].id = 999usize.into()
        }),
        ("value ID", |p| {
            p.processes[0].function.values[0].id = 999usize.into()
        }),
        ("process ID", |p| p.processes[0].id = 999usize.into()),
        ("signal ID", |p| p.signals[0].id = 999usize.into()),
        ("signal width", |p| p.signals[0].width = u32::MAX),
        ("signal bounds", |p| {
            p.signals[0].bounds = Some((i64::MIN, i64::MAX))
        }),
        ("signal semantics", |p| {
            p.signals[0].signed = !p.signals[0].signed
        }),
        ("probe ID", |p| p.analog_probes[0].id = 999usize.into()),
        ("probe endpoint", |p| {
            let DigitalAnalogProbeTarget::Nodes { positive, .. } = &mut p.analog_probes[0].target
            else {
                panic!("the integrity fixture must contain a node probe");
            };
            *positive = "different_net".into();
        }),
        ("driver index", |p| p.drivers[0].id.index = 999),
        ("driver target", |p| {
            p.drivers[0].target.signal = 999usize.into()
        }),
        ("driver process", |p| p.drivers[0].process = 999usize.into()),
        ("identity", |p| p.content_identity = [0; 32]),
        ("erased behavior", |p| {
            p.signals.clear();
            p.processes.clear();
            p.drivers.clear();
            p.analog_probes.clear();
        }),
    ];
    for (name, mutate) in mutations {
        let mut changed = report.clone();
        mutate(&mut changed.canonical_ir.digital);
        assert!(
            matches!(
                changed.validate_integrity(),
                Err(RuntimeArtifactIntegrityError::InvalidCanonicalIr { .. })
            ),
            "accepted {name}"
        );
    }
    let mut encoded = serde_json::to_value(&report).unwrap();
    encoded["canonical_ir"]
        .as_object_mut()
        .unwrap()
        .remove("digital");
    let missing: rspice_veriloga::RuntimeCompileReport = serde_json::from_value(encoded).unwrap();
    assert!(
        matches!(
            missing.validate_integrity(),
            Err(RuntimeArtifactIntegrityError::InvalidCanonicalIr { .. })
        ),
        "removing the entire digital payload must not erase its behavior"
    );
}

#[test]
fn exact_workbench_sample_compiles_to_coherent_runtime_artifacts() {
    let report = compiler()
        .compile_runtime(SENSOR_BRIDGE_SOURCE, Some("sensor_bridge"))
        .expect("the exact workbench source must compile");

    assert_eq!(report.model.name.as_str(), "sensor_bridge");
    assert_eq!(
        report.canonical_ir.hir.module_name.as_str(),
        "sensor_bridge"
    );
    assert_eq!(
        report.model.source_digest,
        report.canonical_ir.metadata.source_digest
    );
    report
        .validate_integrity()
        .expect("artifacts remain coherent");

    assert_eq!(report.abi.module_name.as_str(), "sensor_bridge");
    assert_eq!(report.abi.analog_port_count(), 3);
    assert_eq!(
        report
            .abi
            .analog_ports
            .iter()
            .map(|port| port.name.as_str())
            .collect::<Vec<_>>(),
        ["out", "inp", "inn"]
    );
    assert!(
        report
            .abi
            .analog_ports
            .iter()
            .all(|port| port.discipline.as_str() == "electrical")
    );
    assert_eq!(report.abi.parameters.len(), 1);
    assert_eq!(report.abi.parameters[0].name.as_str(), "gain");
    assert_eq!(
        report.abi.parameters[0].default,
        Some(RuntimeAbiParameterValue::Real(100.0))
    );
    assert_eq!(report.abi.noise_source_count, 0);
    assert_eq!(report.abi.state_variable_count, 0);
    assert_eq!(report.abi.internal_node_count, 0);
    assert_eq!(report.abi.equation_count, 1);
}

#[test]
fn target_matrix_is_exhaustive_and_truthful() {
    let report = compiler()
        .compile_runtime(SENSOR_BRIDGE_SOURCE, None)
        .expect("compile workbench model");
    let targets = report.targets.all();
    assert_eq!(targets.len(), 6);
    assert_eq!(
        targets
            .iter()
            .map(|entry| entry.target)
            .collect::<HashSet<_>>()
            .len(),
        6
    );

    for target in [
        RuntimeTarget::SemanticIr,
        RuntimeTarget::BytecodeVm,
        RuntimeTarget::WasmInterpreter,
    ] {
        let qualification = report.targets.get(target);
        assert_eq!(qualification.readiness, RuntimeTargetReadiness::Available);
        assert_eq!(qualification.maturity, RuntimeTargetMaturity::Production);
        assert!(!qualification.detail.is_empty());
    }

    let rust = report.targets.get(RuntimeTarget::GeneratedRust);
    assert_eq!(rust.maturity, RuntimeTargetMaturity::QualificationOnly);
    assert_eq!(rust.readiness, RuntimeTargetReadiness::Unavailable);
    assert!(rust.detail.contains("not requested"));
    assert!(report.generated_rust.is_none());

    let native = report.targets.get(RuntimeTarget::NativeJit);
    assert_eq!(native.maturity, RuntimeTargetMaturity::Preview);
    assert_eq!(native.readiness, RuntimeTargetReadiness::Unavailable);
    assert!(native.detail.contains("not requested"));

    let wasm_jit = report.targets.get(RuntimeTarget::WasmJit);
    assert_eq!(wasm_jit.maturity, RuntimeTargetMaturity::QualificationOnly);
    assert_eq!(wasm_jit.readiness, RuntimeTargetReadiness::Unavailable);
    assert!(wasm_jit.detail.contains("not requested"));
}

#[test]
fn optional_backend_qualification_is_explicit() {
    let report = compiler()
        .compile_runtime_with_qualifications(
            SENSOR_BRIDGE_SOURCE,
            None,
            RuntimeQualificationOptions::ALL,
        )
        .expect("compile and qualify workbench model");

    let rust = report.targets.get(RuntimeTarget::GeneratedRust);
    assert_eq!(rust.readiness, RuntimeTargetReadiness::Available);
    let generated = report
        .generated_rust
        .as_ref()
        .expect("requested generated Rust artifact");
    assert_eq!(
        generated.source_digest,
        report.canonical_ir.metadata.source_digest
    );
    assert!(!generated.files.is_empty());

    let native = report.targets.get(RuntimeTarget::NativeJit);
    #[cfg(not(feature = "native"))]
    assert_eq!(native.readiness, RuntimeTargetReadiness::Unavailable);
    #[cfg(all(feature = "native", target_arch = "x86_64"))]
    assert_eq!(native.readiness, RuntimeTargetReadiness::Available);
    #[cfg(all(
        feature = "native",
        target_arch = "aarch64",
        any(target_os = "macos", target_os = "linux", windows)
    ))]
    assert_eq!(native.readiness, RuntimeTargetReadiness::Available);
    #[cfg(all(
        feature = "native",
        not(any(
            target_arch = "x86_64",
            all(
                target_arch = "aarch64",
                any(target_os = "macos", target_os = "linux", windows)
            )
        ))
    ))]
    assert_eq!(native.readiness, RuntimeTargetReadiness::Unavailable);

    report
        .validate_integrity()
        .expect("explicit qualification remains coherent");
}

#[test]
fn required_generated_rust_never_silently_falls_back_to_the_interpreter() {
    let report = compiler()
        .compile_runtime_with_qualifications(SENSOR_BRIDGE_SOURCE, None, GENERATED_RUST_REQUIRED)
        .expect("the portable direct Rust backend must qualify this model");

    assert!(report.targets.is_available(RuntimeTarget::GeneratedRust));
    assert!(report.generated_rust.is_some());
}

#[test]
fn generated_rust_stateful_operator_qualification_is_explicit_and_fail_closed() {
    let cases = [
        (
            "Laplace",
            r#"
module generated_laplace(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ laplace_nd(V(p, n), '{1.0}, '{1.0, 1.0});
endmodule
"#,
            "laplace_nd",
        ),
        (
            "Zi",
            r#"
module generated_zi(p, n);
    inout p, n;
    electrical p, n;
    real sampled;
    analog begin
        sampled = zi_nd(V(p, n), '{1.0}, '{1.0}, 1.0e-6, 0.0);
        I(p, n) <+ sampled;
    end
endmodule
"#,
            "zi_nd",
        ),
        (
            "absdelay",
            r#"
module generated_absdelay(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ absdelay(V(p, n), 1.0e-6);
endmodule
"#,
            "absdelay",
        ),
        (
            "transition",
            r#"
module generated_transition(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ transition(V(p, n), 0.0, 1.0e-6, 1.0e-6);
endmodule
"#,
            "transition",
        ),
        (
            "rate-limited slew",
            r#"
module generated_slew_limited(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ slew(V(p, n), 1.0, -1.0);
endmodule
"#,
            "rate-limited slew",
        ),
        // Deferred event controls still require an accepted-event host.
        (
            "timer",
            "module guarded(p,n); inout p,n; electrical p,n; real w;
             analog begin @(timer(1e-6)) w=1; I(p,n)<+w; end endmodule",
            "timer",
        ),
    ];
    let qualification_only = RuntimeQualificationOptions {
        generated_rust: true,
        ..RuntimeQualificationOptions::NONE
    };

    for (operator, source, expected_detail) in cases {
        let report = compiler()
            .compile_runtime_with_qualifications(source, None, qualification_only)
            .unwrap_or_else(|error| panic!("{operator} runtime compilation failed: {error}"));
        let generated = report.targets.get(RuntimeTarget::GeneratedRust);
        if matches!(
            operator,
            "Laplace" | "Zi" | "absdelay" | "rate-limited slew" | "transition"
        ) {
            assert_eq!(
                generated.readiness,
                RuntimeTargetReadiness::Available,
                "{operator}: {generated:?}"
            );
            assert!(report.generated_rust.is_some());
            report.validate_integrity().unwrap();
            report
                .enforce_fallback_policy(GENERATED_RUST_REQUIRED)
                .unwrap();
            continue;
        }
        assert_eq!(
            generated.readiness,
            RuntimeTargetReadiness::Rejected,
            "{operator}: {generated:?}"
        );
        assert!(
            generated.detail.contains(expected_detail),
            "{operator}: {}",
            generated.detail
        );
        assert!(
            report.generated_rust.is_none(),
            "{operator} must not publish a partial generated artifact"
        );
        assert!(
            report.targets.is_available(RuntimeTarget::BytecodeVm),
            "{operator} remains executable by the production VM"
        );
        report
            .validate_integrity()
            .unwrap_or_else(|error| panic!("{operator} report integrity failed: {error}"));

        let required = report
            .enforce_fallback_policy(GENERATED_RUST_REQUIRED)
            .expect_err("requiring rejected generated Rust must fail closed");
        assert_eq!(required.target, RuntimeTarget::GeneratedRust, "{operator}");
        assert_eq!(
            required.readiness,
            RuntimeTargetReadiness::Rejected,
            "{operator}"
        );
        assert!(required.detail.contains(expected_detail), "{operator}");
    }

    let passthrough = r#"
module generated_slew_passthrough(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ slew(V(p, n));
endmodule
"#;
    let report = compiler()
        .compile_runtime_with_qualifications(passthrough, None, qualification_only)
        .expect("one-argument slew must qualify for generated Rust");
    assert!(report.targets.is_available(RuntimeTarget::GeneratedRust));
    assert!(report.generated_rust.is_some());
    report
        .enforce_fallback_policy(GENERATED_RUST_REQUIRED)
        .expect("required one-argument slew generated Rust remains available");
    report
        .validate_integrity()
        .expect("one-argument slew report remains coherent");
}

#[test]
fn required_native_backend_is_a_typed_fail_closed_contract() {
    let result =
        compiler().compile_runtime_with_qualifications(SENSOR_BRIDGE_SOURCE, None, NATIVE_REQUIRED);

    #[cfg(all(
        feature = "native",
        any(
            target_arch = "x86_64",
            all(
                target_arch = "aarch64",
                any(target_os = "macos", target_os = "linux", windows)
            )
        )
    ))]
    assert!(
        result
            .expect("supported native host must qualify the sample")
            .targets
            .is_available(RuntimeTarget::NativeJit)
    );

    #[cfg(not(all(
        feature = "native",
        any(
            target_arch = "x86_64",
            all(
                target_arch = "aarch64",
                any(target_os = "macos", target_os = "linux", windows)
            )
        )
    )))]
    {
        let error = result.expect_err("required native backend must fail closed");
        assert!(
            matches!(
                &error,
                CompileError::BackendQualification(qualification)
                    if qualification.target == RuntimeTarget::NativeJit
                        && qualification.readiness == RuntimeTargetReadiness::Unavailable
            ),
            "{error}"
        );
        assert!(
            error
                .to_string()
                .contains("interpreter fallback is disabled")
        );
        let diagnostics = compile_diagnostics(SENSOR_BRIDGE_SOURCE, &error);
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(
            diagnostics[0].phase,
            CompileDiagnosticPhase::BackendQualification
        );
    }
}

#[test]
fn older_qualification_options_default_to_allowing_portable_fallback() {
    let options: RuntimeQualificationOptions =
        serde_json::from_str(r#"{"generated_rust":true,"native_x64_jit":false}"#)
            .expect("deserialize the previous options shape");

    assert_eq!(
        options.interpreter_fallback,
        rspice_veriloga::InterpreterFallbackPolicy::Allow
    );
}

#[test]
fn runtime_compile_reports_ordered_frontend_phase_metrics() {
    let report = compiler()
        .compile_runtime(SENSOR_BRIDGE_SOURCE, Some("sensor_bridge"))
        .expect("compile measured workbench source");

    for phase in [
        PipelinePhase::Preprocess,
        PipelinePhase::Lex,
        PipelinePhase::Parse,
        PipelinePhase::Semantic,
        PipelinePhase::BytecodeGeneration,
        PipelinePhase::HirLowering,
        PipelinePhase::MirLowering,
        PipelinePhase::CanonicalNoisePlanning,
        PipelinePhase::StateRenumbering,
        PipelinePhase::ObservedCfgLowering,
        PipelinePhase::RowChargePlanning,
        PipelinePhase::RowChargeIntegration,
        PipelinePhase::RuntimeModelFinalization,
        PipelinePhase::RuntimeQualification,
        PipelinePhase::IntegrityValidation,
    ] {
        assert!(
            report.metrics.has_phase(phase),
            "missing structured metric for {phase}"
        );
    }
    assert!(report.metrics.preprocessed_bytes > 0);
    assert!(report.metrics.token_count > 0);
    assert_eq!(report.metrics.module_count, 1);
    assert_eq!(
        report.metrics.total_elapsed_nanos,
        report
            .metrics
            .phases
            .iter()
            .map(|timing| timing.elapsed_nanos)
            .sum::<u64>()
    );
}

struct CancelAfterPhase {
    phase: PipelinePhase,
    cancelled: AtomicBool,
}

impl PipelineControl for CancelAfterPhase {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    fn phase_completed(&self, timing: PhaseTiming, _metrics: &PipelineMetrics) {
        if timing.phase == self.phase {
            self.cancelled.store(true, Ordering::Relaxed);
        }
    }
}

#[test]
fn runtime_compile_honors_phase_observer_cancellation() {
    let control = CancelAfterPhase {
        phase: PipelinePhase::Semantic,
        cancelled: AtomicBool::new(false),
    };
    let error = compiler()
        .compile_runtime_with_qualifications_and_control(
            SENSOR_BRIDGE_SOURCE,
            Some("sensor_bridge"),
            RuntimeQualificationOptions::NONE,
            &control,
        )
        .expect_err("observer cancellation must stop before bytecode generation");

    assert!(matches!(
        error,
        CompileError::Cancelled(cancelled)
            if cancelled.phase == PipelinePhase::BytecodeGeneration
    ));
}

#[test]
fn runtime_planning_honors_cancellation_before_observed_lowering() {
    let control = CancelAfterPhase {
        phase: PipelinePhase::StateRenumbering,
        cancelled: AtomicBool::new(false),
    };
    let error = compiler()
        .compile_runtime_with_qualifications_and_control(
            SENSOR_BRIDGE_SOURCE,
            Some("sensor_bridge"),
            RuntimeQualificationOptions::NONE,
            &control,
        )
        .expect_err("stop before lowering the observed body");
    assert!(matches!(
        error,
        CompileError::Cancelled(cancelled) if cancelled.phase == PipelinePhase::ObservedCfgLowering
    ));
}

#[test]
fn canonical_artifacts_exclude_removed_scalar_graph() {
    let runtime = compiler()
        .compile_runtime(SENSOR_BRIDGE_SOURCE, None)
        .expect("compile production runtime artifact");
    let encoded = serde_json::to_value(&runtime.canonical_ir).expect("serialize runtime artifact");
    let fields = encoded.as_object().expect("runtime artifact object");
    assert!(!fields.contains_key("opt"));
    assert!(!fields.contains_key("opt_digest"));

    let canonical = compiler()
        .compile_canonical_ir(SENSOR_BRIDGE_SOURCE)
        .expect("compile canonical artifact");
    let encoded = serde_json::to_value(canonical).expect("serialize canonical artifact");
    let fields = encoded.as_object().expect("canonical artifact object");
    assert!(!fields.contains_key("opt"));
    assert!(!fields.contains_key("opt_digest"));
}

#[test]
fn canonical_artifacts_default_missing_dual_scope_metadata_to_false() {
    let canonical = compiler()
        .compile_canonical_ir(SENSOR_BRIDGE_SOURCE)
        .expect("compile canonical artifact");
    let mut encoded = serde_json::to_value(&canonical).expect("serialize canonical artifact");
    for section in ["hir", "mir"] {
        let parameters = encoded
            .get_mut(section)
            .and_then(|section| section.get_mut("parameters"))
            .and_then(serde_json::Value::as_array_mut)
            .expect("canonical parameter array");
        for parameter in parameters {
            parameter
                .as_object_mut()
                .expect("canonical parameter object")
                .remove("also_model");
        }
    }

    let decoded: rspice_veriloga::canonical_ir::CanonicalIrArtifact =
        serde_json::from_value(encoded).expect("deserialize pre-dual-scope canonical artifact");
    assert!(
        decoded
            .hir
            .parameters
            .iter()
            .all(|parameter| !parameter.also_model)
    );
    assert!(
        decoded
            .mir
            .parameters
            .iter()
            .all(|parameter| !parameter.also_model)
    );
}

#[test]
fn integrity_validation_rejects_cross_artifact_digest_drift() {
    let mut report = compiler()
        .compile_runtime(SENSOR_BRIDGE_SOURCE, None)
        .expect("compile workbench model");
    report.model.source_digest = "0000000000000000".into();

    let error = report
        .validate_integrity()
        .expect_err("mutated model digest must fail closed");
    assert!(matches!(
        error,
        RuntimeArtifactIntegrityError::SourceDigestMismatch {
            artifact: "compiled model",
            ..
        }
    ));
}

#[test]
fn runtime_report_deserialization_rejects_malformed_zi_history() {
    let report = compiler()
        .compile_runtime(ZI_STATE_SOURCE, Some("zi_state"))
        .expect("compile Zi runtime report");
    let mut encoded = serde_json::to_value(report).expect("serialize Zi runtime report");
    // The site declares two numerator coefficients, so its input history is
    // exactly one element. Two is the malformation.
    encoded["model"]["zi_filters"][0]["x_hist"] = serde_json::json!([0.0, 0.0]);

    let error = serde_json::from_value::<rspice_veriloga::RuntimeCompileReport>(encoded)
        .expect_err("malformed compiled-model Zi history must fail deserialization");
    assert!(
        error.to_string().contains("input history length"),
        "got: {error}"
    );
}

#[test]
fn integrity_validation_reports_the_compiled_zi_filter_index() {
    let mut report = compiler()
        .compile_runtime(ZI_STATE_SOURCE, Some("zi_state"))
        .expect("compile Zi runtime report");
    let filter = report
        .model
        .zi_filters
        .get_mut(0)
        .expect("Zi model owns one filter placeholder");
    filter.eval(1.0, 0.0, true).unwrap();
    filter.commit(0.0).unwrap();

    let error = report
        .validate_integrity()
        .expect_err("dirty state beneath an unfrozen definition must fail integrity");
    assert!(matches!(
        error,
        RuntimeArtifactIntegrityError::InvalidZiFilterState { index: 0, .. }
    ));
}

#[test]
fn integrity_validation_rejects_abi_and_qualification_drift() {
    let mut report = compiler()
        .compile_runtime(SENSOR_BRIDGE_SOURCE, None)
        .expect("compile workbench model");
    report.abi.equation_count += 1;
    assert_eq!(
        report.validate_integrity(),
        Err(RuntimeArtifactIntegrityError::AbiSurfaceMismatch)
    );

    let mut report = compiler()
        .compile_runtime_with_qualifications(
            SENSOR_BRIDGE_SOURCE,
            None,
            RuntimeQualificationOptions::ALL,
        )
        .expect("compile workbench model");
    assert!(report.generated_rust.take().is_some());
    assert!(matches!(
        report.validate_integrity(),
        Err(
            RuntimeArtifactIntegrityError::GeneratedRustQualificationMismatch {
                qualified: true,
                artifact_present: false,
            }
        )
    ));
}

#[test]
fn requested_module_is_used_for_both_runtime_artifacts() {
    let source = r#"
module first(p, n);
  analog I(p, n) <+ V(p, n);
endmodule
module second(p, n);
  analog I(p, n) <+ 2.0 * V(p, n);
endmodule
"#;
    let report = compiler()
        .compile_runtime(source, Some("second"))
        .expect("select the second module");

    assert_eq!(report.model.name.as_str(), "second");
    assert_eq!(report.canonical_ir.hir.module_name.as_str(), "second");
    assert_eq!(report.abi.module_name.as_str(), "second");
    report
        .validate_integrity()
        .expect("selected artifacts agree");
}

#[test]
fn utf8_diagnostic_preserves_bytes_and_reports_character_column() {
    let source = "module broken(p, n);\n  analog I(p, n) <+ α;\nendmodule\n";
    let error = compiler()
        .compile_runtime(source, None)
        .expect_err("non-ASCII identifier is outside the supported lexer grammar");
    let diagnostics = compile_diagnostics(source, &error);

    assert_eq!(diagnostics.len(), 1);
    let diagnostic = &diagnostics[0];
    assert_eq!(diagnostic.phase, CompileDiagnosticPhase::Lexer);
    let span = diagnostic.span.as_ref().expect("lexer errors carry a span");
    let byte_start = u32::try_from(source.find('α').unwrap()).unwrap();
    assert_eq!(span.byte_start, byte_start);
    assert_eq!(span.byte_end, byte_start + 2);
    assert_eq!(
        span.start,
        Some(CompileSourcePosition {
            line: 2,
            column: 21,
        })
    );
    assert_eq!(
        span.end,
        Some(CompileSourcePosition {
            line: 2,
            column: 22,
        })
    );
    assert!(diagnostic.message.contains("Unexpected character"));
}

#[test]
fn discarded_system_tasks_warn_on_a_compile_that_still_succeeds() {
    let source = "module chatty(p, n);\n  inout p, n; electrical p, n;\n  analog begin\n    $display(\"one\");\n    $strobe(\"two\");\n    I(p, n) <+ V(p, n);\n  end\nendmodule\n";
    // Output tasks print by default; a compile that discards them (the
    // built-in generator's option) warns once per dropped call.
    let report = VerilogACompiler::new(CompilerOptions {
        discard_output_tasks: true,
        ..CompilerOptions::default()
    })
    .compile_runtime(source, Some("chatty"))
    .expect("a discarded system task must not fail the compile");

    report
        .validate_integrity()
        .expect("a report carrying warnings is still a coherent artifact");
    assert_eq!(report.abi.equation_count, 1);

    assert_eq!(report.diagnostics.len(), 2);
    for diagnostic in &report.diagnostics {
        assert_eq!(diagnostic.severity, CompileDiagnosticSeverity::Warning);
        assert_eq!(diagnostic.phase, CompileDiagnosticPhase::Semantic);
        assert_eq!(diagnostic.code, "VA-SEM-NO-EFFECT-SYSTEM-TASK");
    }

    let display = &report.diagnostics[0];
    assert!(display.message.contains("$display"));
    assert!(display.message.contains("parsed and discarded"));
    let span = display
        .span
        .as_ref()
        .expect("a discarded task is pinned to its call");
    assert_eq!(
        span.byte_start,
        u32::try_from(source.find("$display").unwrap()).unwrap()
    );
    assert_eq!(
        span.start,
        Some(CompileSourcePosition { line: 4, column: 5 })
    );
    assert!(report.diagnostics[1].message.contains("$strobe"));
}

/// `$fatal` ends the run and runs wherever it is written, and `$stop` and
/// `$error` run in the analog body; what stays refused is `$stop` or `$error`
/// during pre-simulation initialization, where nothing has started to stop
/// or to fail past. A branch that folds away or a function that inlines must
/// not erase that refusal.
#[test]
fn unsupported_analog_control_tasks_cannot_be_erased_by_folding_or_inlining() {
    for task in ["$error(\"invalid model\")", "$stop(0)"] {
        for body in [
            format!("analog initial {task};"),
            format!("analog initial if (0) {task};"),
            format!("analog initial repeat(0) {task};"),
            format!(
                "analog function real f; input x; real x; begin if (0) {task}; f=x; end endfunction analog initial value=f(1);"
            ),
            format!(
                "analog function real f; input x; real x; begin {task}; f=x; end endfunction analog initial if (0) value=f(1);"
            ),
        ] {
            let source = format!(
                "module blocked(p,n); inout p,n; electrical p,n; real value;\n{body}\nanalog I(p,n)<+value; endmodule"
            );
            let error = compiler()
                .compile_runtime(&source, None)
                .expect_err(&source);
            let diagnostics = compile_diagnostics(&source, &error);
            let name = &task[..task.find('(').unwrap()];
            let diagnostic = diagnostics
                .iter()
                .find(|diagnostic| {
                    diagnostic.message.contains(name)
                        && diagnostic.message.contains("before simulation starts")
                })
                .unwrap_or_else(|| panic!("missing control-task refusal: {diagnostics:?}"));
            assert_eq!(diagnostic.severity, CompileDiagnosticSeverity::Error);
            assert_eq!(diagnostic.phase, CompileDiagnosticPhase::Semantic);
            assert_eq!(
                diagnostic.span.as_ref().unwrap().byte_start as usize,
                source.find(task).unwrap(),
                "the diagnostic must identify the authored call, including in a function"
            );
        }
    }
}

#[test]
fn initialization_errors_cannot_be_discarded_or_hidden_in_function_calls() {
    for task in ["$error(\"invalid model\")", "$stop(0)"] {
        for body in [
            format!("analog initial {task};"),
            format!("analog initial if(0) {task};"),
            format!(
                "analog function real f; input x; real x; begin {task}; f=x; end endfunction analog initial value=f(1);"
            ),
            format!(
                "analog function real f; input x; real x; begin if(0) {task}; f=x; end endfunction real seed=f(1);"
            ),
        ] {
            let source = format!(
                "module blocked(p,n); inout p,n; electrical p,n; real value;\n{body}\nanalog I(p,n)<+value; endmodule"
            );
            let error = compiler()
                .compile_runtime(&source, None)
                .expect_err(&source);
            let diagnostics = compile_diagnostics(&source, &error);
            let name = &task[..task.find('(').unwrap()];
            assert!(
                diagnostics.iter().any(|diagnostic| {
                    diagnostic.severity == CompileDiagnosticSeverity::Error
                        && diagnostic.message.contains(name)
                        && diagnostic.message.contains("before simulation starts")
                        && diagnostic.span.as_ref().is_some_and(|span| {
                            span.byte_start as usize == source.find(task).unwrap()
                        })
                }),
                "missing source-located initialization refusal: {diagnostics:?}"
            );
        }
    }
}

#[test]
fn a_source_without_discarded_constructs_carries_no_warnings() {
    // Its ports declared with a direction, which a port without one is
    // warned for.
    let source = SENSOR_BRIDGE_SOURCE.replace(
        "module sensor_bridge(out, inp, inn);\n",
        "module sensor_bridge(out, inp, inn);\n  output out;\n  input inp, inn;\n",
    );
    let report = compiler()
        .compile_runtime(&source, Some("sensor_bridge"))
        .expect("the exact workbench source must compile");

    assert!(report.diagnostics.is_empty());
}

/// A region opener now *parses* — see `generate_regions.rs` for what it
/// elaborates to. What remains a refusal is `endgenerate` with no region open,
/// which is the one spelling that cannot mean anything.
///
/// The span assertion is the load-bearing part and is why this test lives here
/// rather than with the rest of the generate coverage: the diagnostic has to
/// point at the keyword the author must remove, not at the module.
#[test]
fn a_region_terminator_with_no_region_open_is_refused_by_name() {
    const KEYWORD: &str = "endgenerate";
    let source = "module tapped(p, n);\n  inout p, n; electrical p, n;\n  endgenerate\n  analog I(p, n) <+ V(p, n);\nendmodule\n";

    let error = compiler()
        .compile_runtime(source, Some("tapped"))
        .expect_err("a region terminator with nothing to terminate");
    let diagnostics = compile_diagnostics(source, &error);

    assert_eq!(diagnostics.len(), 1);
    let diagnostic = &diagnostics[0];
    assert_eq!(diagnostic.severity, CompileDiagnosticSeverity::Error);
    assert_eq!(diagnostic.phase, CompileDiagnosticPhase::Parser);
    assert_eq!(diagnostic.code, "VA-PARSE-UNSUPPORTED-GENERATE");
    assert!(diagnostic.message.contains(KEYWORD));
    let span = diagnostic
        .span
        .as_ref()
        .expect("the refusal names the construct's own span");
    let byte_start = u32::try_from(source.find(KEYWORD).unwrap()).unwrap();
    assert_eq!(span.byte_start, byte_start);
    assert_eq!(
        span.byte_end,
        byte_start + u32::try_from(KEYWORD.len()).unwrap()
    );
    assert_eq!(
        span.start,
        Some(CompileSourcePosition { line: 3, column: 3 })
    );
}

#[test]
fn every_compile_failure_carries_a_compiler_owned_code() {
    for source in [
        "module broken(p, n);\n  analog I(p, n) <+ α;\nendmodule\n",
        "module first; endmodule\nmodule second; endmodule\n",
        "module missing(p, n);\n  inout p, n; electrical p, n;\n  analog I(p, n) <+ nowhere;\nendmodule\n",
    ] {
        let error = compiler()
            .compile_runtime(source, None)
            .expect_err("each source is rejected");
        let diagnostics = compile_diagnostics(source, &error);
        assert!(!diagnostics.is_empty());
        for diagnostic in diagnostics {
            assert!(
                diagnostic.code.starts_with("VA-"),
                "diagnostic code '{}' is not compiler-owned",
                diagnostic.code
            );
            assert_eq!(diagnostic.severity, CompileDiagnosticSeverity::Error);
        }
    }
}

#[test]
fn spanless_module_selection_errors_still_produce_typed_diagnostics() {
    let source = "module first; endmodule\nmodule second; endmodule\n";
    let error = compiler()
        .compile_runtime(source, None)
        .expect_err("multi-module source requires a selection");
    let diagnostics = compile_diagnostics(source, &error);

    assert_eq!(diagnostics.len(), 1);
    assert_eq!(
        diagnostics[0].phase,
        CompileDiagnosticPhase::ModuleSelection
    );
    assert!(diagnostics[0].span.is_none());
    assert!(diagnostics[0].message.contains("first, second"));
}

#[test]
fn in_memory_runtime_compile_never_reads_configured_include_paths() {
    let mut options = CompilerOptions::default();
    options
        .include_paths
        .push(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    let compiler = VerilogACompiler::new(options);
    let error = compiler
        .compile_runtime("`include \"Cargo.toml\"\nmodule x; endmodule\n", None)
        .expect_err("runtime source compilation must not read disk includes");

    // A preprocessing refusal, stated as the preprocessor states it.
    assert!(matches!(error, CompileError::Preprocess(_)), "{error:?}");
    assert!(
        error
            .to_string()
            .contains("Include file not found: Cargo.toml"),
        "{error}"
    );
}
