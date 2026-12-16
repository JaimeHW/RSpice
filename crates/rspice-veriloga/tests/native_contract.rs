//! Native JIT contract tests.
//!
//! Native mode is full JIT or error. These tests intentionally exercise the
//! foundation backend before broad canonical-IR codegen exists: construction
//! must return a native JIT error, not create a device that runs the VM.
//!
//! All but three of the tests here assert what the x64 machine backend
//! compiles, so they are gated to that architecture, and the model fixtures
//! they build are dead code everywhere else — 61 of them. The ARM job builds
//! this binary with `-D warnings`, where a dead fixture is not a finding but
//! the shape of the gating: the lint stays on for x86-64, which is the host
//! that can tell an unused fixture from an unrun test. `native::mod` states
//! the same blanket over `x64` for the same reason.
#![cfg(feature = "native")]
#![cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]

use rspice_veriloga::canonical_ir::CanonicalIrArtifact;
#[cfg(all(target_arch = "x86_64", feature = "native-bytecode-contract-tests"))]
use rspice_veriloga::canonical_ir::HirExprKind;
#[cfg(feature = "native-bytecode-contract-tests")]
use rspice_veriloga::codegen::Instruction;
use rspice_veriloga::device::VerilogADevice;
#[cfg(feature = "native-bytecode-contract-tests")]
use rspice_veriloga::native::compile_native;
// An unused import is not dead code, so the blanket above does not cover it:
// every caller of this one is an x86-64 test.
#[cfg(target_arch = "x86_64")]
use rspice_veriloga::native::compile_native_with_canonical_ir;
use rspice_veriloga::{CompilerOptions, VerilogACompiler};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

fn compile(source: &str) -> rspice_veriloga::CompiledModel {
    compile_with(source, CompilerOptions::default())
}

/// [`compile`] with `options`; the canonical IR a device pairs with the model
/// is compiled with the same.
fn compile_with(source: &str, options: CompilerOptions) -> rspice_veriloga::CompiledModel {
    let model = VerilogACompiler::new(options.clone())
        .compile(source)
        .expect("Verilog-A source must compile");
    register_compiled_source(&model, source, options);
    model
}

type RegisteredSources = HashMap<String, (String, CompilerOptions)>;

fn source_registry() -> &'static Mutex<RegisteredSources> {
    static SOURCES: OnceLock<Mutex<RegisteredSources>> = OnceLock::new();
    SOURCES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn source_key(model: &rspice_veriloga::CompiledModel) -> String {
    if model.source_digest.is_empty() {
        model.name.to_string()
    } else {
        model.source_digest.to_string()
    }
}

fn register_compiled_source(
    model: &rspice_veriloga::CompiledModel,
    source: &str,
    options: CompilerOptions,
) {
    source_registry()
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .insert(source_key(model), (source.to_string(), options));
}

fn canonical_artifact_for_model(model: &rspice_veriloga::CompiledModel) -> CanonicalIrArtifact {
    let (source, options) = source_registry()
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .get(&source_key(model))
        .cloned()
        .unwrap_or_else(|| panic!("no registered source for compiled model '{}'", model.name));
    VerilogACompiler::new(options)
        .compile_canonical_ir(&source)
        .expect("registered Verilog-A source must compile to canonical IR")
}

/// Publish the device's named variables so a test can read one back.
///
/// An evaluation computes what the equations read. Every assertion in this file
/// that names a procedural variable is asking for the observation pass, and
/// asks for it here.
fn observe(device: &mut VerilogADevice, artifact: &CanonicalIrArtifact) {
    device
        .observe_variables(artifact)
        .expect("observation pass publishes the named variables");
}

fn native_contract_try_new(
    name: &str,
    model: impl Into<std::sync::Arc<rspice_veriloga::CompiledModel>>,
    nodes: &[usize],
) -> Result<VerilogADevice, rspice_veriloga::vm::VmError> {
    let model = model.into();

    #[cfg(feature = "native-bytecode-contract-tests")]
    {
        VerilogADevice::try_new(name, model, nodes)
    }

    #[cfg(not(feature = "native-bytecode-contract-tests"))]
    {
        let artifact = canonical_artifact_for_model(model.as_ref());
        VerilogADevice::try_new_with_canonical_ir(name, model, &artifact, nodes)
    }
}

#[cfg(target_arch = "x86_64")]
fn canonical_device_from_source(instance: &str, source: &str) -> VerilogADevice {
    canonical_device_and_artifact_from_source(instance, source).0
}

/// [`canonical_device_from_source`], keeping the artifact a readback needs.
#[cfg(target_arch = "x86_64")]
fn canonical_device_and_artifact_from_source(
    instance: &str,
    source: &str,
) -> (VerilogADevice, CanonicalIrArtifact) {
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler
        .compile(source)
        .expect("Verilog-A source must compile for bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("canonical Verilog-A source must compile");
    let mut device = VerilogADevice::try_new_with_canonical_ir(instance, model, &artifact, &[1, 0])
        .expect("canonical native device must compile without fallback");
    assert!(device.is_using_native());
    device.update_voltages(&[0.0]);
    (device, artifact)
}

/// The name no lowering has a case for, substituted into a real call below.
#[cfg(all(target_arch = "x86_64", feature = "native-bytecode-contract-tests"))]
const UNLOWERABLE_INTRINSIC: &str = "rspice_unlowerable_intrinsic";

/// `source`'s canonical artifact with every call in it renamed to
/// [`UNLOWERABLE_INTRINSIC`], which neither canonical route has a case for.
///
/// Renaming rather than replacing a kind, because a kind cannot be replaced
/// from here. `HirModel` lowers one module into its arena twice — as the
/// guard-folded `contributions` the postfix plan reads, and again as the
/// structured `body` the CFG plan reads — and `HirModel::validate` checks every
/// expression ref's declared kind label against the arena entry it names. A
/// test can reach the contributions' refs but not the body's (`HirRegion` is
/// not exported), so a kind change refuses at `from_parts` before any backend
/// sees it, while changing only the contribution root leaves the body copy
/// lowerable and the CFG plan compiles the module this is asking it to refuse.
/// A call's name is not part of its label, so renaming moves both copies at
/// once and leaves the artifact valid.
#[cfg(all(target_arch = "x86_64", feature = "native-bytecode-contract-tests"))]
fn canonical_artifact_with_unlowerable_calls(
    compiler: &VerilogACompiler,
    source: &str,
) -> CanonicalIrArtifact {
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let metadata = artifact.metadata.clone();
    let mut hir = artifact.hir.clone();
    let mut mir = artifact.mir.clone();
    for expressions in [&mut hir.expressions, &mut mir.expressions] {
        for expression in expressions.iter_mut() {
            if let HirExprKind::Call { name, .. } = &mut expression.kind {
                *name = UNLOWERABLE_INTRINSIC.into();
            }
        }
    }
    CanonicalIrArtifact::from_parts(metadata, hir, mir)
        .expect("synthetic canonical artifact has refreshed digests")
}

fn dependent_default_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_dependent_default(p, n);
    inout p, n;
    electrical p, n;
    parameter real base = 2.0;
    parameter real derived = base * 3.0;
    analog I(p, n) <+ V(p, n) * derived;
endmodule
"#,
    )
}

fn dependent_default_chain_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_dependent_default_chain(p, n);
    inout p, n;
    electrical p, n;
    parameter real a = 2.0;
    parameter real b = a * 2.0;
    parameter real c = b + 1.0;
    analog I(p, n) <+ V(p, n) * c;
endmodule
"#,
    )
}

fn dependent_default_clamp_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_dependent_default_clamp(p, n);
    inout p, n;
    electrical p, n;
    parameter real base = 2.0;
    parameter real limited = base * 3.0 from [1.0:10.0];
    analog I(p, n) <+ V(p, n) * limited;
endmodule
"#,
    )
}

fn dependent_default_param_given_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_dependent_default_param_given(p, n);
    inout p, n;
    electrical p, n;
    parameter real base = 2.0;
    parameter real scale = $param_given(base) ? 5.0 : 3.0;
    parameter real derived = $param_given(scale) ? scale : scale + 2.0;
    analog I(p, n) <+ V(p, n) * derived;
endmodule
"#,
    )
}

fn dependent_default_binary_math_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_dependent_default_binary_math(p, n);
    inout p, n;
    electrical p, n;
    parameter real base = 3.0;
    parameter real squared = pow(base, 2.0);
    parameter real angle = atan2(squared, squared);
    parameter real gain = squared + angle;
    analog I(p, n) <+ V(p, n) * gain;
endmodule
"#,
    )
}

fn simple_resistor_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module rnative(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 2.0 from (0:inf);
    analog I(p, n) <+ V(p, n) / r;
endmodule
"#,
    )
}

fn multi_stamp_model() -> rspice_veriloga::CompiledModel {
    // Two statements on one branch, each its own equation and stamp program.
    compile_with(
        r#"
`include "disciplines.vams"
module native_multi_stamp(p, n);
    inout p, n;
    electrical p, n;
    parameter real g1 = 0.25;
    parameter real g2 = 0.75;
    analog begin
        I(p, n) <+ g1 * V(p, n);
        I(p, n) <+ g2 * V(p, n);
    end
endmodule
"#,
        CompilerOptions {
            equation_per_statement: true,
            ..CompilerOptions::default()
        },
    )
}

fn potential_branch_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_zres(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 2000.0 from (0:inf);
    analog V(p, n) <+ I(p, n) * r;
endmodule
"#,
    )
}

fn assignment_fed_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module assign_native(p, n);
    inout p, n;
    electrical p, n;
    real g;
    analog begin
        g = 0.25;
        I(p, n) <+ g * V(p, n);
    end
endmodule
"#,
    )
}

fn chained_assignment_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module assign_chain_native(p, n);
    inout p, n;
    electrical p, n;
    real a, b;
    analog begin
        a = 0.25;
        b = a * 2.0;
        I(p, n) <+ b * V(p, n);
    end
endmodule
"#,
    )
}

fn scalar_context_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_context_scalar(p, n);
    inout p, n;
    electrical p, n;
    real gain;
    analog begin
        gain = (($temperature - 300.0) * 1.0e-3) + (2.0 * $abstime) + (3.0 * $mfactor);
        I(p, n) <+ gain * V(p, n);
    end
endmodule
"#,
    )
}

fn analysis_guard_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_analysis_guard(p, n);
    inout p, n;
    electrical p, n;
    real gain;
    analog begin
        gain = analysis("dc") ? 1.0 : 10.0;
        gain = gain + (analysis("tran") ? 2.0 : 0.0);
        gain = gain + (analysis("static") ? 4.0 : 0.0);
        I(p, n) <+ gain * V(p, n);
    end
endmodule
"#,
    )
}

fn above_assignment_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_above_assignment(p, n);
    inout p, n;
    electrical p, n;
    real gate;
    analog begin
        @(above(V(p, n) - 1.5)) gate = gate + 1.0;
        I(p, n) <+ gate;
    end
endmodule
"#,
    )
}

fn timer_assignment_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_timer_assignment(p, n);
    inout p, n;
    electrical p, n;
    real tick;
    analog begin
        @(timer(1.0, 0.5)) tick = tick + 1.0;
        I(p, n) <+ tick;
    end
endmodule
"#,
    )
}

fn transition_assignment_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_transition_assignment(p, n);
    inout p, n;
    electrical p, n;
    real y;
    analog begin
        y = transition(V(p, n) > 0.5, 0.2, 0.4, 0.4);
        I(p, n) <+ y;
    end
endmodule
"#,
    )
}

fn slew_assignment_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_slew_assignment(p, n);
    inout p, n;
    electrical p, n;
    real y;
    analog begin
        y = slew(V(p, n), 2.0, -2.0);
        I(p, n) <+ y;
    end
endmodule
"#,
    )
}

fn absdelay_assignment_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_absdelay_assignment(p, n);
    inout p, n;
    electrical p, n;
    real y;
    analog begin
        y = absdelay(V(p, n), 0.5);
        I(p, n) <+ y;
    end
endmodule
"#,
    )
}

fn cross_assignment_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_cross_assignment(p, n);
    inout p, n;
    electrical p, n;
    real y;
    analog begin
        @(cross(V(p, n), 1)) y = y + 1.0;
        I(p, n) <+ y;
    end
endmodule
"#,
    )
}

fn thermal_voltage_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_thermal_voltage(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ $vt * V(p, n);
endmodule
"#,
    )
}

fn sqrt_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_sqrt(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ sqrt(V(p, n) * V(p, n) + 9.0);
endmodule
"#,
    )
}

fn abs_assignment_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_abs_assignment(p, n);
    inout p, n;
    electrical p, n;
    real gain;
    analog begin
        gain = abs($temperature - 320.0);
        I(p, n) <+ gain * V(p, n);
    end
endmodule
"#,
    )
}

fn comparison_assignment_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_comparison_assignment(p, n);
    inout p, n;
    electrical p, n;
    real gain;
    analog begin
        gain = (($temperature > 310.0) * 1.0)
             + (($temperature < 310.0) * 2.0)
             + (($temperature >= 315.0) * 4.0)
             + (($temperature <= 315.0) * 8.0);
        I(p, n) <+ gain * V(p, n);
    end
endmodule
"#,
    )
}

fn equality_assignment_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_equality_assignment(p, n);
    inout p, n;
    electrical p, n;
    real gain;
    analog begin
        gain = (($temperature == 315.0) * 1.0)
             + (($temperature != 315.0) * 2.0)
             + (($temperature == 314.0) * 4.0)
             + (($temperature != 314.0) * 8.0);
        I(p, n) <+ gain * V(p, n);
    end
endmodule
"#,
    )
}

fn logical_assignment_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_logical_assignment(p, n);
    inout p, n;
    electrical p, n;
    real gain;
    analog begin
        gain = ((($temperature > 300.0) && ($temperature < 320.0)) * 1.0)
             + ((($temperature < 300.0) || ($temperature > 314.0)) * 2.0)
             + ((!($temperature < 300.0)) * 4.0);
        I(p, n) <+ gain * V(p, n);
    end
endmodule
"#,
    )
}

fn logical_truthiness_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_logical_truthiness(p, n);
    inout p, n;
    electrical p, n;
    real gain;
    analog begin
        gain = (($abstime && 1.0) * 1.0)
             + (($abstime || 0.0) * 2.0)
             + ((!$abstime) * 4.0);
        I(p, n) <+ gain * V(p, n);
    end
endmodule
"#,
    )
}

fn ifelse_assignment_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_ifelse_assignment(p, n);
    inout p, n;
    electrical p, n;
    real gain;
    analog begin
        gain = $abstime ? 2.0 : 3.0;
        I(p, n) <+ gain * V(p, n);
    end
endmodule
"#,
    )
}

fn minmax_assignment_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_minmax_assignment(p, n);
    inout p, n;
    electrical p, n;
    real gain;
    analog begin
        gain = min($temperature, 320.0) + max($temperature - 300.0, 0.0);
        I(p, n) <+ gain * V(p, n);
    end
endmodule
"#,
    )
}

fn exp_limexp_assignment_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_exp_limexp_assignment(p, n);
    inout p, n;
    electrical p, n;
    real gain;
    analog begin
        gain = exp($abstime) + limexp(($temperature - 300.0) * 0.1);
        I(p, n) <+ gain * V(p, n);
    end
endmodule
"#,
    )
}

fn limited_exp_current_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_limited_exp_current(p, n);
    inout p, n;
    electrical p, n;
    analog function real lexp;
        input x;
        begin
            if (x > 80.0) begin
                lexp = 5.540622384e34 * (1.0 + x - 80.0);
            end else if (x < -80.0) begin
                lexp = 1.804851387e-35;
            end else begin
                lexp = exp(x);
            end
        end
    endfunction
    analog begin
        I(p, n) <+ lexp(V(p, n));
    end
endmodule
"#,
    )
}

fn transcendental_assignment_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_transcendental_assignment(p, n);
    inout p, n;
    electrical p, n;
    real x;
    real gain;
    analog begin
        x = $abstime + 0.25;
        gain = log(x + 2.0)
             + log10(x + 10.0)
             + sin(x)
             + cos(x)
             + tan(x * 0.1)
             + sinh(x * 0.1)
             + cosh(x * 0.1)
             + tanh(x)
             + asin(x * 0.1)
             + acos(x * 0.1)
             + atan(x)
             + asinh(x * 0.1)
             + acosh(x + 2.0)
             + atanh(x * 0.1);
        I(p, n) <+ gain * V(p, n);
    end
endmodule
"#,
    )
}

fn binary_math_assignment_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_binary_math_assignment(p, n);
    inout p, n;
    electrical p, n;
    real x;
    real gain;
    analog begin
        x = $abstime + 0.25;
        gain = pow(x + 2.0, 2.0)
             + ((x + 1.0) ** 3.0)
             + atan2(x, x + 0.5);
        I(p, n) <+ gain * V(p, n);
    end
endmodule
"#,
    )
}

fn rounding_mod_assignment_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_rounding_mod_assignment(p, n);
    inout p, n;
    electrical p, n;
    real x;
    real gain;
    analog begin
        x = V(p, n) + 0.25;
        gain = floor(x)
             + ceil(x / 2.0)
             + (x % 2.0);
        I(p, n) <+ gain;
    end
endmodule
"#,
    )
}

fn integer_bit_assignment_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_integer_bit_assignment(p, n);
    inout p, n;
    electrical p, n;
    integer x;
    integer gain;
    analog begin
        x = V(p, n) + 9;
        gain = ((-x) >> 1)
             - (x << 1)
             - (x & 6)
             - (x | 3)
             - (x ^ 5);
        I(p, n) <+ gain;
    end
endmodule
"#,
    )
}

fn table_model_assignment_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_table_assignment(p, n);
    inout p, n;
    electrical p, n;
    real x;
    real gain;
    analog begin
        x = V(p, n);
        gain = $table_model(x, 0.0, 0.0, 1.0, 2.0, 2.0, 8.0);
        I(p, n) <+ gain;
    end
endmodule
"#,
    )
}

fn limit_assignment_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_limit_assignment(p, n);
    inout p, n;
    electrical p, n;
    real x;
    real explicit_limit;
    real default_limit;
    analog begin
        x = V(p, n);
        explicit_limit = $limit(x, 0.5);
        default_limit = $limit(x);
        I(p, n) <+ explicit_limit + default_limit;
    end
endmodule
"#,
    )
}

fn flag_context_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_context_flags(p, n, opt);
    inout p, n, opt;
    electrical p, n, opt;
    parameter real rknob = 2.0 from (0:inf);
    real gain;
    analog begin
        gain = (2.0 * $param_given(rknob)) + (3.0 * $port_connected(opt));
        I(p, n) <+ gain * V(p, n);
    end
endmodule
"#,
    )
}

fn runtime_loop_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module loop_native(p, n);
    inout p, n;
    electrical p, n;
    parameter integer nseg = 2 from [1:4];
    integer i;
    real total;
    analog begin
        total = 0.0;
        for (i = 0; i < nseg; i = i + 1)
            total = total + V(p, n);
        I(p, n) <+ total;
    end
endmodule
"#,
    )
}

fn runtime_loop_limit_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module loop_limit_native(p, n);
    inout p, n;
    electrical p, n;
    parameter integer keep_running = 1;
    integer i;
    analog begin
        i = 0;
        while (keep_running)
            i = i + 1;
        I(p, n) <+ i * V(p, n);
    end
endmodule
"#,
    )
}

fn runtime_loop_truthiness_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module loop_truth_native(p, n);
    inout p, n;
    electrical p, n;
    parameter real gate = -0.0;
    integer i;
    analog begin
        i = 0;
        while (gate)
            i = i + 1;
        I(p, n) <+ i * V(p, n);
    end
endmodule
"#,
    )
}

fn indexed_assignment_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module indexed_native(p, n);
    inout p, n;
    electrical p, n;
    parameter integer idx = 1;
    real w[1:2];
    analog begin
        w[1] = 1.0;
        w[2] = 3.0;
        w[idx] = 5.0;
        I(p, n) <+ (w[1] + 10.0 * w[2]) * V(p, n);
    end
endmodule
"#,
    )
}

fn dynamic_array_read_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_dyn_array_read(p, n);
    inout p, n;
    electrical p, n;
    parameter integer sel = 2;
    real w[1:3];
    analog begin
        w[1] = 2.0;
        w[2] = 4.0;
        w[3] = 8.0;
        I(p, n) <+ w[sel] * V(p, n);
    end
endmodule
"#,
    )
}

fn static_condition_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_static_condition(p, n);
    inout p, n;
    electrical p, n;
    parameter real enabled = 1.0;
    real guard;
    analog begin
        guard = enabled;
        if (guard)
            I(p, n) <+ V(p, n) * 2.0;
    end
endmodule
"#,
    )
}

fn static_condition_branch_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_static_branch(p, n);
    inout p, n;
    electrical p, n;
    parameter integer shorted = 0;
    analog begin
        if (shorted > 0)
            V(p, n) <+ 0.0;
    end
endmodule
"#,
    )
}

fn static_condition_mfactor_branch_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_static_mfactor_branch(p, n);
    inout p, n;
    electrical p, n;
    analog begin
        if ($mfactor > 1.5)
            V(p, n) <+ 0.0;
    end
endmodule
"#,
    )
}

fn internal_node_divider_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_divider(p, n);
    inout p, n;
    electrical p, n;
    electrical mid;
    parameter real r = 1.0 from (0:inf);
    analog begin
        I(p, mid) <+ (V(p) - V(mid)) / r;
        I(mid, n) <+ V(mid, n) / r;
    end
endmodule
"#,
    )
}

fn assert_native_hard_fail_message(msg: &str) {
    assert!(
        msg.contains("native JIT"),
        "error must identify native JIT failure, got: {msg}"
    );
    assert!(
        msg.contains("no interpreter fallback"),
        "error must state the hard-fail contract, got: {msg}"
    );
}

fn stamp_device(
    device: &mut VerilogADevice,
    voltages: &[f64],
) -> (HashMap<(usize, usize), f64>, HashMap<usize, f64>) {
    let mut matrix = HashMap::new();
    let mut rhs = HashMap::new();

    device.stamp(
        voltages,
        |row, col, value| {
            *matrix.entry((row, col)).or_insert(0.0) += value;
        },
        |row, value| {
            *rhs.entry(row).or_insert(0.0) += value;
        },
    );

    (matrix, rhs)
}

fn stamp_reactive_device(
    device: &mut VerilogADevice,
    voltages: &[f64],
) -> HashMap<(usize, usize), f64> {
    let mut matrix = HashMap::new();

    device.stamp_reactive(voltages, |row, col, value| {
        *matrix.entry((row, col)).or_insert(0.0) += value;
    });

    matrix
}

fn noise_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module noisy(p, n);
    inout p, n;
    electrical p, n;
    analog begin
        I(p, n) <+ V(p, n) * 1.0e-3
                 + white_noise(1.0e-18, "thermal")
                 + flicker_noise(2.0e-18, 1.0, "flicker");
    end
endmodule
"#,
    )
}

fn reactive_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module capjit(p, n);
    inout p, n;
    electrical p, n;
    parameter real c = 1.0e-12;
    analog begin
        I(p, n) <+ ddt(c * V(p, n));
    end
endmodule
"#,
    )
}

fn idt_current_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_idt_current(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ idt(V(p, n), 0.5);
endmodule
"#,
    )
}

fn idtmod_current_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_idtmod_current(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ idtmod(1.0, 0.0, 1.0);
endmodule
"#,
    )
}

fn laplace_current_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_laplace_current(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ laplace_nd(V(p, n), '{1.0}, '{1.0, 1.0});
endmodule
"#,
    )
}

fn zi_current_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_zi_current(p, n);
    inout p, n;
    electrical p, n;
    real y;
    analog begin
        y = zi_nd(V(p, n), '{0.25}, '{1.0, -0.75}, 1.0e-6, 0.0);
        I(p, n) <+ y;
    end
endmodule
"#,
    )
}

fn current_probe_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_current_probe(p, n);
    inout p, n;
    electrical p, n;
    analog begin
        I(p, n) <+ V(p, n);
        I(p, n) <+ I(p, n) * 0.1;
    end
endmodule
"#,
    )
}

fn single_ended_current_probe_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_single_current_probe(p);
    inout p;
    electrical p;
    analog begin
        I(p) <+ V(p);
        I(p) <+ I(p) * 0.1;
    end
endmodule
"#,
    )
}

/// A model the native route cannot compile, for the two contracts that say
/// what happens when it cannot.
///
/// Until `bea8ba089` this was `I(p, n) <+ I(p, n)`, whose current probe had no
/// solver current to read; flow probes now carry a branch equation of their own
/// and that module compiles natively like any other. What lowering still has no
/// answer for is a dynamic operand inside a static condition — a program the
/// compiler never emits, which is why it is doctored in here exactly as
/// `native_static_condition_rejects_dynamic_guard_bytecode_without_fallback`
/// doctors it.
///
/// Without `native-bytecode-contract-tests` the constructors below refuse for
/// the absent canonical artifact before they read the model at all, so the
/// undoctored model is the right one there: the doctoring needs `Instruction`,
/// which only that feature imports.
fn native_uncompilable_model() -> rspice_veriloga::CompiledModel {
    #[allow(unused_mut)]
    let mut model = static_condition_model();
    #[cfg(feature = "native-bytecode-contract-tests")]
    for program in &mut model.stamp_programs {
        if let Some(static_condition) = program.static_condition.as_mut() {
            static_condition.instructions = vec![Instruction::PushVoltage(0, 1)];
        }
    }
    model
}

fn nonfinite_prior_current_probe_model() -> rspice_veriloga::CompiledModel {
    compile(
        r#"
`include "disciplines.vams"
module native_nonfinite_current_probe(p, n);
    inout p, n;
    electrical p, n;
    analog begin
        I(p, n) <+ V(p, n) / 0.0;
        I(p, n) <+ I(p, n);
    end
endmodule
"#,
    )
}

#[cfg(all(target_arch = "x86_64", feature = "native-bytecode-contract-tests"))]
#[test]
fn native_compile_accepts_simple_resistor_subset() {
    let model = simple_resistor_model();

    let native = compile_native(&model).expect("x64 native JIT must compile simple resistor");

    assert_eq!(native.native_stamp_count(), model.stamp_programs.len());
    assert_eq!(
        native.plan_stats().jacobian_entry_points,
        model
            .stamp_programs
            .iter()
            .map(|stamp| stamp.jacobian_programs.len())
            .sum::<usize>()
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_compile_with_canonical_ir_accepts_simple_resistor_stamp_path() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_contract_res(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 2.0 from (0:inf);
    analog I(p, n) <+ V(p, n) / r;
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");

    let native = compile_native_with_canonical_ir(&model, &artifact)
        .expect("x64 native JIT must compile canonical stamp value path");

    assert_eq!(native.native_stamp_count(), model.stamp_programs.len());
    assert_eq!(native.plan_stats().stamp_value_entry_points, 1);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_dependent_parameter_defaults_without_fallback() {
    let model = dependent_default_model();
    assert!(
        model
            .parameters
            .iter()
            .any(|parameter| parameter.default_program.is_some()),
        "fixture must contain a dependent parameter default program"
    );

    let mut default_base = native_contract_try_new("DEPDEFAULT1", model.clone(), &[1, 0])
        .expect("dependent default model uses native JIT");
    assert!(default_base.is_using_native());
    default_base.update_voltages(&[2.0]);
    let currents = default_base
        .try_evaluate()
        .expect("native dependent default evaluates from constant base");
    assert!(
        (currents[0] - 12.0).abs() < 1.0e-12,
        "currents: {currents:?}"
    );

    let mut overridden_base = native_contract_try_new("DEPDEFAULT2", model.clone(), &[1, 0])
        .expect("dependent default model uses native JIT");
    assert!(overridden_base.set_parameter("base", 4.0));
    overridden_base
        .try_resolve_parameter_defaults()
        .expect("native dependent default refresh succeeds");
    overridden_base.update_voltages(&[2.0]);
    let currents = overridden_base
        .try_evaluate()
        .expect("native dependent default re-evaluates after base override");
    assert!(
        (currents[0] - 24.0).abs() < 1.0e-12,
        "currents: {currents:?}"
    );

    let mut overridden_derived = native_contract_try_new("DEPDEFAULT3", model, &[1, 0])
        .expect("dependent default model uses native JIT");
    assert!(overridden_derived.set_parameter("base", 4.0));
    assert!(overridden_derived.set_parameter("derived", 9.0));
    overridden_derived
        .try_resolve_parameter_defaults()
        .expect("native dependent default refresh skips explicit derived parameter");
    overridden_derived.update_voltages(&[2.0]);
    let currents = overridden_derived
        .try_evaluate()
        .expect("native dependent default skips param-given target");
    assert!(
        (currents[0] - 18.0).abs() < 1.0e-12,
        "currents: {currents:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_dependent_parameter_defaults_resolve_in_declaration_order() {
    let model = dependent_default_chain_model();
    assert_eq!(
        model
            .parameters
            .iter()
            .filter(|parameter| parameter.default_program.is_some())
            .count(),
        2,
        "fixture must contain a dependent default chain"
    );

    let mut device = native_contract_try_new("DEPCHAIN1", model, &[1, 0])
        .expect("dependent default chain model uses native JIT");
    assert!(device.is_using_native());
    device.update_voltages(&[2.0]);
    let currents = device
        .try_evaluate()
        .expect("native dependent default chain evaluates");

    assert!(
        (currents[0] - 10.0).abs() < 1.0e-12,
        "currents: {currents:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_dependent_parameter_defaults_reject_declared_bound_violations() {
    let model = dependent_default_clamp_model();
    assert!(
        model
            .parameters
            .iter()
            .any(|parameter| parameter.default_program.is_some() && parameter.max == Some(10.0)),
        "fixture must contain a bounded dependent default"
    );

    let mut device = native_contract_try_new("DEPCLAMP1", model, &[1, 0])
        .expect("the in-range default must construct a native device");
    assert!(device.set_parameter("base", 4.0));
    let error = device
        .try_resolve_parameter_defaults()
        .expect_err("an override that drives a dependent default out of range must be rejected");
    assert!(
        matches!(error, rspice_veriloga::vm::VmError::ParameterValue(_)),
        "expected a parameter-value error, got {error:?}"
    );
    let message = error.to_string();
    assert!(
        message.contains("limited"),
        "error must name the parameter: {message}"
    );
    assert!(
        message.contains("[1:10]"),
        "error must name the range: {message}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_dependent_parameter_defaults_preserve_param_given_semantics() {
    let model = dependent_default_param_given_model();
    assert!(
        model
            .parameters
            .iter()
            .filter(|parameter| parameter.default_program.is_some())
            .count()
            >= 2,
        "fixture must contain param-given dependent defaults"
    );

    let mut defaults = native_contract_try_new("DEPGIVEN1", model.clone(), &[1, 0])
        .expect("param-given dependent default model uses native JIT");
    defaults.update_voltages(&[2.0]);
    let currents = defaults
        .try_evaluate()
        .expect("native default defaults preserve param_given false");
    assert!(
        (currents[0] - 10.0).abs() < 1.0e-12,
        "currents: {currents:?}"
    );

    let mut base_given = native_contract_try_new("DEPGIVEN2", model.clone(), &[1, 0])
        .expect("param-given dependent default model uses native JIT");
    assert!(base_given.set_parameter("base", 4.0));
    base_given
        .try_resolve_parameter_defaults()
        .expect("native param-given default refresh succeeds");
    base_given.update_voltages(&[2.0]);
    let currents = base_given
        .try_evaluate()
        .expect("native default observes explicit base");
    assert!(
        (currents[0] - 14.0).abs() < 1.0e-12,
        "currents: {currents:?}"
    );

    let mut scale_given = native_contract_try_new("DEPGIVEN3", model, &[1, 0])
        .expect("param-given dependent default model uses native JIT");
    assert!(scale_given.set_parameter("scale", 11.0));
    scale_given
        .try_resolve_parameter_defaults()
        .expect("native param-given default refresh skips explicit scale");
    scale_given.update_voltages(&[2.0]);
    let currents = scale_given
        .try_evaluate()
        .expect("native default observes explicit scale without marking computed defaults given");
    assert!(
        (currents[0] - 22.0).abs() < 1.0e-12,
        "currents: {currents:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_dependent_parameter_defaults_support_binary_math_functions() {
    let model = dependent_default_binary_math_model();
    assert!(
        model
            .parameters
            .iter()
            .filter(|parameter| parameter.default_program.is_some())
            .count()
            >= 3,
        "fixture must contain binary-math dependent defaults"
    );

    let mut device = native_contract_try_new("DEPBINMATH1", model, &[1, 0])
        .expect("binary-math dependent default model uses native JIT");
    assert!(device.is_using_native());
    device.update_voltages(&[2.0]);
    let currents = device
        .try_evaluate()
        .expect("native binary-math dependent defaults evaluate");

    assert!(
        (currents[0] - (18.0 + std::f64::consts::FRAC_PI_2)).abs() < 1.0e-12,
        "currents: {currents:?}"
    );
}

#[cfg(all(target_arch = "x86_64", feature = "native-bytecode-contract-tests"))]
#[test]
fn native_model_image_publishes_multiple_stamp_and_jacobian_entries() {
    let model = multi_stamp_model();
    assert_eq!(model.stamp_programs.len(), 2);

    let native = compile_native(&model).expect("multi-stamp model compiles native");

    assert_eq!(native.native_stamp_count(), 2);
    assert_eq!(native.plan_stats().stamp_value_entry_points, 2);
    assert_eq!(
        native.plan_stats().jacobian_entry_points,
        model
            .stamp_programs
            .iter()
            .map(|stamp| stamp.jacobian_programs.len())
            .sum::<usize>()
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_stamps_multiple_flow_contributions_from_one_image() {
    let model = multi_stamp_model();
    let mut device =
        native_contract_try_new("MS1", model, &[1, 0]).expect("multi-stamp model uses native JIT");

    let currents = {
        device.update_voltages(&[4.0]);
        device.try_evaluate().expect("native multi-stamp evaluate")
    };
    assert_eq!(currents.len(), 2);
    assert!((currents[0] - 1.0).abs() < 1e-12, "currents: {currents:?}");
    assert!((currents[1] - 3.0).abs() < 1e-12, "currents: {currents:?}");

    let jacobians = device
        .try_compute_jacobian()
        .expect("native multi-stamp jacobian evaluate");
    let jacobian_order = jacobians
        .iter()
        .map(|entry| (entry.program_idx, entry.jacobian_idx, entry.value))
        .collect::<Vec<_>>();
    let expected = [
        (0, 0, 0.25),
        (0, 1, -0.25),
        (0, 2, -0.25),
        (0, 3, 0.25),
        (1, 0, 0.75),
        (1, 1, -0.75),
        (1, 2, -0.75),
        (1, 3, 0.75),
    ];
    assert_eq!(
        jacobian_order.len(),
        expected.len(),
        "jacobians: {jacobians:?}"
    );
    for (actual, expected) in jacobian_order.iter().zip(expected) {
        assert_eq!(actual.0, expected.0, "jacobians: {jacobians:?}");
        assert_eq!(actual.1, expected.1, "jacobians: {jacobians:?}");
        assert!(
            (actual.2 - expected.2).abs() < 1e-12,
            "jacobians: {jacobians:?}"
        );
    }

    let (matrix, rhs) = stamp_device(&mut device, &[4.0]);
    assert!((matrix.get(&(0, 0)).copied().unwrap_or_default() - 1.0).abs() < 1e-12);
    assert!(
        rhs.values().map(|value| value.abs()).sum::<f64>() < 1e-12,
        "rhs: {rhs:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_stamps_potential_branch_unknowns() {
    let model = potential_branch_model();
    assert_eq!(model.branch_sources.len(), 1);

    let mut device =
        native_contract_try_new("Z1", model, &[1, 2]).expect("potential branch uses native JIT");
    device.set_branch_current_indices(&[3]);

    let (matrix, rhs) = stamp_device(&mut device, &[1.0, 0.5, 1.0e-3]);

    assert!((matrix.get(&(0, 2)).copied().unwrap_or_default() - 1.0).abs() < 1e-12);
    assert!((matrix.get(&(1, 2)).copied().unwrap_or_default() + 1.0).abs() < 1e-12);
    assert!((matrix.get(&(2, 0)).copied().unwrap_or_default() - 1.0).abs() < 1e-12);
    assert!((matrix.get(&(2, 1)).copied().unwrap_or_default() + 1.0).abs() < 1e-12);
    assert!((matrix.get(&(2, 2)).copied().unwrap_or_default() + 2000.0).abs() < 1e-9);
    assert!(
        rhs.get(&2).copied().unwrap_or_default().abs() < 1e-12,
        "rhs: {rhs:?}"
    );
    assert!(
        rhs.values().map(|value| value.abs()).sum::<f64>() < 1e-12,
        "rhs: {rhs:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_stamps_potential_branch_unknowns_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_zres(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 2000.0 from (0:inf);
    analog V(p, n) <+ I(p, n) * r;
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    assert_eq!(model.branch_sources.len(), 1);
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("ZCANON1", model, &artifact, &[1, 2])
            .expect("potential branch uses canonical native JIT path");
    assert!(device.is_using_native());
    device.set_branch_current_indices(&[3]);

    let (matrix, rhs) = stamp_device(&mut device, &[1.0, 0.5, 1.0e-3]);

    assert!((matrix.get(&(0, 2)).copied().unwrap_or_default() - 1.0).abs() < 1e-12);
    assert!((matrix.get(&(1, 2)).copied().unwrap_or_default() + 1.0).abs() < 1e-12);
    assert!((matrix.get(&(2, 0)).copied().unwrap_or_default() - 1.0).abs() < 1e-12);
    assert!((matrix.get(&(2, 1)).copied().unwrap_or_default() + 1.0).abs() < 1e-12);
    assert!((matrix.get(&(2, 2)).copied().unwrap_or_default() + 2000.0).abs() < 1e-9);
    assert!(
        rhs.values().map(|value| value.abs()).sum::<f64>() < 1e-12,
        "rhs: {rhs:?}"
    );
}

/// A reactive switch branch is the smallest module whose *derivative* reaches
/// `CheckedValue`.
///
/// Semantic analysis rewrites the retained contribution of a switch branch as
/// `CheckedValue(value, same_kind ? value : 0)` (`semantic/switch_branches.rs`),
/// and a charge contributed through one arm makes that retained value carry the
/// device's capacitance: the native route builds its derivative shadow by
/// differentiating the assignment itself (`jit/plan_builder.rs`,
/// `lower_canonical_shadow_program`), which is the only site that asks for the
/// operator's derivative. Until the lowering carried a rule for it, the model
/// was refused outright — DIODE_CMC's
/// `if (corecovery > 0 && depnqs > 0.0) I(depl_a) <+ ...ddt(W_nqs_A); else V(depl_a) <+ 0;`
/// is the same shape, and it is why the native CI job was red.
///
/// The condition must be parameter-only: `ddt` under runtime control flow is
/// refused by semantic analysis before any of this (VAMS-2023 4.5.15).
#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_differentiates_a_switch_branch_retained_value_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_switch_branch(p, n);
    inout p, n;
    electrical p, n;
    parameter real c = 0.5;
    parameter real nqs = 1.0;
    real qn;
    analog begin
        qn = c * V(p, n) * V(p, n);
        if (nqs > 0.0)
            I(p, n) <+ ddt(qn);
        else
            V(p, n) <+ 0.0;
    end
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("SWITCH1", model, &artifact, &[1, 0])
            .expect("a reactive switch branch compiles to native code without fallback");
    assert!(device.is_using_native());
    device.set_internal_node_indices(&[2]);

    // c = 0.5, so the retained charge is v*v/2 and dQ/dV is v: a derivative
    // that varies with the bias. Three transient points either side of zero
    // must each stamp finitely, and the stamps must differ from one another —
    // a lowering that dropped the retained value's slope would produce the same
    // matrix at every bias. `route_parity.rs` pins the values themselves
    // against the bytecode lowering, entry for entry.
    let mut stamps = Vec::new();
    for (step, bias) in [-0.75_f64, 0.5, 1.5].into_iter().enumerate() {
        let time = 1.0e-9 * (step as f64 + 1.0);
        let matrix = transient_stamp(&mut device, time, 1.0e-9, &[bias, 0.0]);
        assert!(
            matrix.values().all(|value| value.is_finite()),
            "reactive switch-branch stamp at {bias} must be finite: {matrix:?}"
        );
        assert!(
            matrix.values().any(|value| *value != 0.0),
            "reactive switch-branch stamp at {bias} must not be empty: {matrix:?}"
        );
        stamps.push((bias, matrix));
    }
    for window in stamps.windows(2) {
        let [(left_bias, left), (right_bias, right)] = window else {
            unreachable!("windows(2) yields pairs");
        };
        assert!(
            left != right,
            "the switch-branch stamp must follow the retained charge's slope, \
             but {left_bias} and {right_bias} stamp the same matrix: {left:?}"
        );
    }
}

/// One accepted transient step, returning the conductance stamp it produced.
#[cfg(target_arch = "x86_64")]
fn transient_stamp(
    device: &mut VerilogADevice,
    time: f64,
    timestep: f64,
    voltages: &[f64],
) -> HashMap<(usize, usize), f64> {
    device
        .try_set_analysis_type(2)
        .expect("transient analysis type");
    device.try_set_time(time).expect("transient time");
    device.try_set_timestep(timestep).expect("transient step");
    device.try_update_voltages(voltages).expect("bias update");
    device.try_evaluate().expect("transient evaluation");
    let (matrix, _rhs) = stamp_device(device, voltages);
    device.try_advance_state().expect("accept the step");
    matrix
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_stamps_named_branch_voltage_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_named_vres(p, n);
    inout p, n;
    electrical p, n;
    branch (p, n) probe;
    parameter real r = 2.0 from (0:inf);
    analog I(p, n) <+ V(probe) / r;
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("NVCANON1", model, &artifact, &[1, 0])
            .expect("named branch voltage uses canonical native JIT path");
    assert!(device.is_using_native());

    let (matrix, rhs) = stamp_device(&mut device, &[4.0]);

    assert!(
        (matrix.get(&(0, 0)).copied().unwrap_or_default() - 0.5).abs() < 1e-12,
        "matrix: {matrix:?}"
    );
    assert!(
        rhs.values().map(|value| value.abs()).sum::<f64>() < 1e-12,
        "rhs: {rhs:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_evaluates_custom_potential_node_access_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_thermal_node(p, n);
    inout p, n;
    electrical p, n;
    thermal t;
    analog I(p, n) <+ Temp(t);
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    assert_eq!(model.internal_nodes, 1);
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("NTNODE1", model, &artifact, &[1, 0])
            .expect("custom potential node access uses canonical native JIT path");
    assert!(device.is_using_native());
    device.set_internal_node_indices(&[2]);
    device.update_all_voltages(&[0.25, 3.5]);

    let currents = device
        .try_evaluate()
        .expect("native custom potential node access evaluates");

    assert!((currents[0] - 3.5).abs() < 1e-12, "currents: {currents:?}");
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_evaluates_custom_potential_named_branch_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_thermal_named(p, n);
    inout p, n;
    electrical p, n;
    thermal t;
    branch (t) th;
    analog I(p, n) <+ Temp(th);
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    assert_eq!(model.internal_nodes, 1);
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("NTBRANCH1", model, &artifact, &[1, 0])
            .expect("custom potential named branch access uses canonical native JIT path");
    assert!(device.is_using_native());
    device.set_internal_node_indices(&[2]);
    device.update_all_voltages(&[0.25, 4.25]);

    let currents = device
        .try_evaluate()
        .expect("native custom potential named branch access evaluates");

    assert!((currents[0] - 4.25).abs() < 1e-12, "currents: {currents:?}");
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_evaluates_solved_named_branch_current_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_named_current_probe(p, n);
    inout p, n;
    electrical p, n, sense_node;
    branch (sense_node) sense;
    analog begin
        I(sense) <+ V(p, n);
        I(p, n) <+ 2.0 * I(sense);
    end
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    assert_eq!(model.internal_nodes, 2);
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("NCURPROBE1", model, &artifact, &[1, 0])
            .expect("named branch current probe uses canonical native JIT path");
    assert!(device.is_using_native());
    device.set_internal_node_indices(&[2, 3]);
    device.update_all_voltages(&[2.0, 0.0, 2.0]);

    let currents = device
        .try_evaluate()
        .expect("native named branch current probe evaluates");

    assert_eq!(currents, [-2.0, 4.0, 2.0, 2.0]);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_stamps_named_branch_current_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_named_zres(p, n);
    inout p, n;
    electrical p, n;
    branch (p, n) probe;
    parameter real r = 2000.0 from (0:inf);
    analog V(probe) <+ I(probe) * r;
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    assert_eq!(model.branch_sources.len(), 1);
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("NZCANON1", model, &artifact, &[1, 2])
            .expect("named branch current uses canonical native JIT path");
    assert!(device.is_using_native());
    device.set_branch_current_indices(&[3]);

    let (matrix, rhs) = stamp_device(&mut device, &[1.0, 0.5, 1.0e-3]);

    assert!((matrix.get(&(0, 2)).copied().unwrap_or_default() - 1.0).abs() < 1e-12);
    assert!((matrix.get(&(1, 2)).copied().unwrap_or_default() + 1.0).abs() < 1e-12);
    assert!((matrix.get(&(2, 0)).copied().unwrap_or_default() - 1.0).abs() < 1e-12);
    assert!((matrix.get(&(2, 1)).copied().unwrap_or_default() + 1.0).abs() < 1e-12);
    assert!((matrix.get(&(2, 2)).copied().unwrap_or_default() + 2000.0).abs() < 1e-9);
    assert!(
        rhs.values().map(|value| value.abs()).sum::<f64>() < 1e-12,
        "rhs: {rhs:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_stamps_simple_resistor_without_interpreter_fallback() {
    let model = simple_resistor_model();
    let mut device =
        native_contract_try_new("RN1", model, &[1, 0]).expect("simple resistor uses native JIT");
    assert!(device.is_using_native());

    let (matrix, rhs) = stamp_device(&mut device, &[4.0]);

    assert!(
        (matrix.get(&(0, 0)).copied().unwrap_or_default() - 0.5).abs() < 1e-12,
        "matrix: {matrix:?}"
    );
    assert!(
        rhs.values().map(|value| value.abs()).sum::<f64>() < 1e-12,
        "rhs: {rhs:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_evaluates_builtin_constants_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_builtin_constants(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ M_PI + M_E;
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("CBUILTIN1", model, &artifact, &[1, 0])
            .expect("builtin constants use canonical native JIT path");
    assert!(device.is_using_native());

    let currents = device
        .try_evaluate()
        .expect("native builtin constant expression evaluates");
    let expected = std::f64::consts::PI + std::f64::consts::E;
    assert!(
        (currents[0] - expected).abs() < 1e-12,
        "currents: {currents:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_stamps_simple_resistor_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_device_res(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 2.0 from (0:inf);
    analog I(p, n) <+ V(p, n) / r;
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("RCANON1", model, &artifact, &[1, 0])
            .expect("simple resistor uses canonical native JIT path");
    assert!(device.is_using_native());

    let (matrix, rhs) = stamp_device(&mut device, &[4.0]);

    assert!(
        (matrix.get(&(0, 0)).copied().unwrap_or_default() - 0.5).abs() < 1e-12,
        "matrix: {matrix:?}"
    );
    assert!(
        rhs.values().map(|value| value.abs()).sum::<f64>() < 1e-12,
        "rhs: {rhs:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_ddt_current_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_ddt_current(p, n);
    inout p, n;
    electrical p, n;
    parameter real c = 1.0e-12;
    analog I(p, n) <+ ddt(c * V(p, n));
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("CDTCANON1", model, &artifact, &[1, 0])
            .expect("canonical ddt current uses native JIT path");
    assert!(device.is_using_native());

    device.update_voltages(&[2.0]);
    assert_eq!(
        device
            .try_evaluate()
            .expect("canonical ddt DC evaluation succeeds")[0]
            .to_bits(),
        0.0_f64.to_bits()
    );
    device.advance_state();

    device.set_analysis_type(2);
    device.set_timestep(0.25);
    device.update_voltages(&[3.0]);
    let transient = device
        .try_evaluate()
        .expect("canonical ddt transient evaluation succeeds")[0];
    assert!(
        (transient - 4.0e-12).abs() < 1.0e-24,
        "transient ddt current: {transient}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_stamps_reactive_ddt_capacitance_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_reactive_cap(p, n);
    inout p, n;
    electrical p, n;
    parameter real c = 1.0e-12;
    analog I(p, n) <+ ddt(c * V(p, n));
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("CREACTCANON1", model, &artifact, &[1, 0])
            .expect("canonical reactive capacitance uses native JIT path");
    assert!(device.is_using_native());

    let matrix = stamp_reactive_device(&mut device, &[2.0]);

    assert!(
        (matrix.get(&(0, 0)).copied().unwrap_or_default() - 1.0e-12).abs() < 1e-24,
        "matrix: {matrix:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_idt_current_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_idt_current(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ idt(V(p, n), 0.5);
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("CIDTCANON1", model, &artifact, &[1, 0])
            .expect("canonical idt current uses native JIT path");
    assert!(device.is_using_native());

    device.update_voltages(&[2.0]);
    assert_eq!(
        device
            .try_evaluate()
            .expect("canonical idt DC evaluation succeeds")[0]
            .to_bits(),
        0.5_f64.to_bits()
    );
    device.advance_state();

    device.set_analysis_type(2);
    device.set_timestep(0.25);
    device.update_voltages(&[2.0]);
    assert_eq!(
        device
            .try_evaluate()
            .expect("canonical idt transient evaluation succeeds")[0]
            .to_bits(),
        1.0_f64.to_bits()
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_idtmod_without_modulus_as_idt_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_idtmod_nomod(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ idtmod(1.0, 0.5);
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("CIMODNOMOD1", model, &artifact, &[1, 0])
            .expect("canonical idtmod without modulus uses native JIT path");
    assert!(device.is_using_native());

    device.update_voltages(&[0.0]);
    assert_eq!(
        device
            .try_evaluate()
            .expect("canonical idtmod-without-modulus DC evaluation succeeds")[0]
            .to_bits(),
        0.5_f64.to_bits()
    );
    device.advance_state();

    device.set_analysis_type(2);
    device.set_timestep(0.25);
    device.update_voltages(&[0.0]);
    assert_eq!(
        device
            .try_evaluate()
            .expect("canonical idtmod-without-modulus transient evaluation succeeds")[0]
            .to_bits(),
        0.75_f64.to_bits()
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_idtmod_current_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_idtmod_current(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ idtmod(1.0, 0.0, 1.0);
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("CIMODCANON1", model, &artifact, &[1, 0])
            .expect("canonical idtmod current uses native JIT path");
    assert!(device.is_using_native());

    device.update_voltages(&[0.0]);
    assert_eq!(
        device
            .try_evaluate()
            .expect("canonical idtmod DC evaluation succeeds")[0]
            .to_bits(),
        0.0_f64.to_bits()
    );
    device.advance_state();

    device.set_analysis_type(2);
    device.set_timestep(0.25);
    let mut phases = Vec::new();
    for _ in 0..6 {
        device.update_voltages(&[0.0]);
        phases.push(
            device
                .try_evaluate()
                .expect("canonical idtmod transient evaluation succeeds")[0],
        );
        device.advance_state();
    }

    let expected = [0.25, 0.5, 0.75, 0.0, 0.25, 0.5];
    assert_eq!(phases.len(), expected.len());
    for (index, (got, want)) in phases.iter().zip(expected).enumerate() {
        assert!(
            (got - want).abs() < 1.0e-12,
            "phase {index}: got {got}, want {want}, all {phases:?}"
        );
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_stamps_assignment_fed_variable_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_assignment_fed(p, n);
    inout p, n;
    electrical p, n;
    real g;
    analog begin
        g = 0.25;
        I(p, n) <+ g * V(p, n);
    end
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("ACANON1", model, &artifact, &[1, 0])
            .expect("assignment-fed stamp uses canonical native JIT path");
    assert!(device.is_using_native());

    let (matrix, rhs) = stamp_device(&mut device, &[8.0]);

    assert!(
        (matrix.get(&(0, 0)).copied().unwrap_or_default() - 0.25).abs() < 1e-12,
        "matrix: {matrix:?}"
    );
    assert!(
        rhs.values().map(|value| value.abs()).sum::<f64>() < 1e-12,
        "rhs: {rhs:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_stamps_dynamic_array_variable_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_array_fed(p, n);
    inout p, n;
    electrical p, n;
    real x[0:1];
    integer i;
    analog begin
        i = 0;
        x[i] = 0.5;
        I(p, n) <+ x[i] * V(p, n);
    end
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("ARRCANON1", model, &artifact, &[1, 0])
            .expect("dynamic array stamp uses canonical native JIT path");
    assert!(device.is_using_native());

    let (matrix, rhs) = stamp_device(&mut device, &[8.0]);

    assert!(
        (matrix.get(&(0, 0)).copied().unwrap_or_default() - 0.5).abs() < 1e-12,
        "matrix: {matrix:?}"
    );
    assert!(
        rhs.values().map(|value| value.abs()).sum::<f64>() < 1e-12,
        "rhs: {rhs:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_stamps_simulator_context_reads_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_context_stamp(p, n, opt);
    inout p, n, opt;
    electrical p, n, opt;
    parameter real rknob = 2.0 from (0:inf);
    analog I(p, n) <+ (
          (($temperature - 300.0) * 1.0e-3)
        + (100.0 * $vt)
        + (2.0 * $abstime)
        + (3.0 * $mfactor)
        + (analysis("tran") ? 5.0 : 7.0)
        + (10.0 * $param_given(rknob))
        + (11.0 * $port_connected(opt))
    ) * V(p, n);
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("CTXCANON1", model, &artifact, &[1, 0, 0])
            .expect("context reads use canonical native JIT path");
    assert!(device.is_using_native());
    assert!(device.set_parameter("rknob", 2.0));
    device.set_analysis_type(2);
    device.set_temperature(310.0);
    device.set_time(2.0);
    device.set_multiplicity(3.0);

    let (matrix, rhs) = stamp_device(&mut device, &[4.0]);
    let local_conductance = 0.01 + (100.0 * thermal_voltage(310.0)) + 4.0 + 9.0 + 5.0 + 10.0 + 11.0;
    let expected = local_conductance * 3.0;

    assert!(
        (matrix.get(&(0, 0)).copied().unwrap_or_default() - expected).abs() < 1e-12,
        "matrix: {matrix:?}, expected: {expected}"
    );
    assert!(
        rhs.values().map(|value| value.abs()).sum::<f64>() < 1e-12,
        "rhs: {rhs:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_transition_current_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_transition_current(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ transition(V(p, n) > 0.5, 0.2, 0.4, 0.4);
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("CTRNACANON1", model, &artifact, &[1, 0])
            .expect("canonical transition current uses native JIT path");
    assert!(device.is_using_native());
    device.set_analysis_type(2);

    device.set_time(0.0);
    device.update_voltages(&[0.0]);
    assert_eq!(
        device
            .try_evaluate()
            .expect("canonical transition startup evaluation succeeds")[0]
            .to_bits(),
        0.0_f64.to_bits()
    );
    device.advance_state();

    for (time, expected) in [(1.0, 0.0), (1.4, 0.5), (1.6, 1.0)] {
        device.set_time(time);
        device.update_voltages(&[1.0]);
        let currents = device
            .try_evaluate()
            .expect("canonical transition evaluation succeeds");
        assert!(
            (currents[0] - expected).abs() < 1e-12,
            "time: {time}, currents: {currents:?}"
        );
        device.advance_state();
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_transition_refines_a_discrete_edge_to_its_delayed_corner() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_transition_tol(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ transition(V(p, n) > 0.5, 0.2, 0.4, 0.4, 1.0e-6);
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let report = compiler.compile_runtime(source, None).unwrap();
    let mut device = VerilogADevice::try_new_with_canonical_ir(
        "XTOL",
        report.model,
        &report.canonical_ir,
        &[1, 0],
    )
    .unwrap();
    assert!(device.is_using_native());
    device.set_analysis_type(2);
    device.set_time(0.0);
    device.update_voltages(&[0.0]);
    device.try_evaluate().unwrap();
    device.advance_state();
    device.set_transition_input_step_origin(Some(0.0));
    device.set_time(0.4);
    device.update_voltages(&[1.0]);
    assert!((device.try_evaluate().unwrap()[0] - 0.5).abs() < 1e-12);
    assert_eq!(device.transition_corner_refinement_time(), Some(0.2));
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_slew_current_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_slew_current(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ slew(V(p, n), 2.0, -2.0);
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("CSLEWCANON1", model, &artifact, &[1, 0])
            .expect("canonical slew current uses native JIT path");
    assert!(device.is_using_native());
    device.set_analysis_type(2);

    for (time, voltage, expected) in [(0.0, 0.0, 0.0), (0.5, 10.0, 1.0), (1.0, 10.0, 2.0)] {
        device.set_time(time);
        device.update_voltages(&[voltage]);
        let currents = device
            .try_evaluate()
            .expect("canonical slew evaluation succeeds");
        assert!(
            (currents[0] - expected).abs() < 1e-12,
            "time: {time}, currents: {currents:?}"
        );
        device.advance_state();
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_canonical_slew_seeds_both_op_and_direct_transient_startup() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_slew_startup(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ slew(V(p, n), 1.0, -1.0);
endmodule
"#;

    let mut from_op = canonical_device_from_source("CSLEWOP1", source);
    from_op.set_time(0.0);
    from_op.update_voltages(&[5.0]);
    assert_eq!(
        from_op
            .try_evaluate()
            .expect("native slew operating point succeeds")[0]
            .to_bits(),
        5.0_f64.to_bits()
    );
    let op_jacobians = from_op
        .try_compute_jacobian()
        .expect("native slew operating-point Jacobian succeeds");
    assert_eq!(op_jacobians.len(), 4, "jacobians={op_jacobians:?}");
    assert!(
        op_jacobians
            .iter()
            .all(|entry| entry.value.abs().to_bits() == 1.0_f64.to_bits()),
        "jacobians={op_jacobians:?}"
    );
    from_op.set_analysis_type(2);
    from_op.set_timestep(1.0);
    from_op.set_time(1.0);
    from_op.update_voltages(&[10.0]);
    assert_eq!(
        from_op
            .try_evaluate()
            .expect("native first transient candidate uses accepted OP")[0]
            .to_bits(),
        6.0_f64.to_bits()
    );

    let mut direct = canonical_device_from_source("CSLEWUIC1", source);
    direct.set_analysis_type(2);
    direct.set_timestep(1.0);
    direct.set_time(0.0);
    direct.update_voltages(&[5.0]);
    assert_eq!(
        direct
            .try_evaluate()
            .expect("native direct transient startup seeds from input")[0]
            .to_bits(),
        5.0_f64.to_bits()
    );
    direct.advance_state();
    direct.set_time(1.0);
    direct.update_voltages(&[10.0]);
    assert_eq!(
        direct
            .try_evaluate()
            .expect("native post-UIC slew candidate succeeds")[0]
            .to_bits(),
        6.0_f64.to_bits()
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_canonical_slew_seeds_op_and_uses_dynamic_rate_jacobian() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_slew_dynamic(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ slew(
        $abstime > 0.0 ? 10.0 : 0.0,
        1.0 + 0.25 * V(p, n),
        -(1.0 + 0.25 * V(p, n))
    );
endmodule
"#;
    let mut device = canonical_device_from_source("CSLEWDYN1", source);
    assert!(device.is_using_native());

    // Seed a nonzero operating point, promote it when transient integration
    // starts, and verify the first candidate slews from that OP rather than
    // from a default zero state.
    device.set_time(0.0);
    device.update_voltages(&[4.0]);
    let dc = device
        .try_evaluate()
        .expect("canonical slew operating-point evaluation succeeds");
    assert_eq!(dc[0].to_bits(), 0.0_f64.to_bits());
    device.set_analysis_type(2);
    device.set_timestep(1.0);
    device.set_time(1.0);
    device.update_voltages(&[4.0]);
    let transient = device
        .try_evaluate()
        .expect("canonical dynamic-rate slew evaluation succeeds");
    assert_eq!(transient[0].to_bits(), 2.0_f64.to_bits());

    let jacobians = device
        .try_compute_jacobian()
        .expect("canonical dynamic-rate slew Jacobian succeeds");
    assert_eq!(jacobians.len(), 4, "jacobians={jacobians:?}");
    assert!(
        jacobians
            .iter()
            .all(|entry| (entry.value.abs() - 0.25).abs() < 1.0e-12),
        "input derivative is zero, but saturated rate derivative must remain: {jacobians:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_canonical_slew_rejects_invalid_dynamic_rate() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_slew_invalid(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ slew(V(p, n), V(p, n), -1.0);
endmodule
"#;
    let mut device = canonical_device_from_source("CSLEWBAD1", source);
    device.set_analysis_type(2);
    device.update_voltages(&[-1.0]);

    let error = device
        .try_evaluate()
        .expect_err("native slew must reject a nonpositive positive rate");
    assert!(error.to_string().contains("slew"), "error={error}");
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_canonical_slew_ac_and_noise_are_read_only_and_checkpoint_ready() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_slew_small_signal(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ slew(V(p, n), 1.0, -1.0);
endmodule
"#;

    for analysis in [1, 3] {
        let mut device = canonical_device_from_source("CSLEWSS1", source);
        device.set_analysis_type(analysis);
        device.update_voltages(&[5.0]);
        assert_eq!(
            device
                .try_evaluate()
                .unwrap_or_else(|error| panic!("analysis {analysis} failed: {error}"))[0]
                .to_bits(),
            5.0_f64.to_bits()
        );
        let checkpoint = device
            .checkpoint_state()
            .unwrap_or_else(|error| panic!("analysis {analysis} checkpoint failed: {error}"));
        assert_eq!(checkpoint.accepted.slew_filters.len(), 1);
        assert!(!checkpoint.accepted.slew_filters[0].initialized);
        assert_eq!(
            checkpoint.accepted.slew_filters[0].output.to_bits(),
            0.0_f64.to_bits()
        );
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_absdelay_current_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_absdelay_current(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ absdelay(V(p, n), 0.5);
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("CDELAYCANON1", model, &artifact, &[1, 0])
            .expect("canonical absdelay current uses native JIT path");
    assert!(device.is_using_native());

    device.set_analysis_type(0);
    device.update_voltages(&[7.0]);
    assert_eq!(
        device
            .try_evaluate()
            .expect("canonical absdelay DC evaluation succeeds")[0]
            .to_bits(),
        7.0_f64.to_bits()
    );

    device.set_analysis_type(2);
    for (time, voltage, expected) in [(0.0, 0.0, 0.0), (0.5, 1.0, 0.0), (1.0, 3.0, 1.0)] {
        device.set_time(time);
        device.update_voltages(&[voltage]);
        let currents = device
            .try_evaluate()
            .expect("canonical absdelay transient evaluation succeeds");
        assert!(
            (currents[0] - expected).abs() < 1e-12,
            "time: {time}, currents: {currents:?}"
        );
        device.advance_state();
    }

    device.set_time(1.25);
    device.update_voltages(&[5.0]);
    let currents = device
        .try_evaluate()
        .expect("canonical absdelay interpolation succeeds");
    assert!((currents[0] - 2.0).abs() < 1e-12, "currents: {currents:?}");
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_accepts_absdelay_max_delay_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_absdelay_max(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ absdelay(V(p, n), 0.5, 2.0);
endmodule
"#;
    let mut device = canonical_device_from_source("CDELAYMAX1", source);

    device.set_analysis_type(0);
    device.update_voltages(&[7.0]);
    assert_eq!(
        device
            .try_evaluate()
            .expect("canonical absdelay max-delay DC evaluation succeeds")[0]
            .to_bits(),
        7.0_f64.to_bits()
    );

    device.set_analysis_type(2);
    for (time, voltage, expected) in [(0.0, 0.0, 0.0), (0.5, 1.0, 0.0), (1.0, 3.0, 1.0)] {
        device.set_time(time);
        device.update_voltages(&[voltage]);
        let currents = device
            .try_evaluate()
            .expect("canonical absdelay max-delay transient evaluation succeeds");
        assert!(
            (currents[0] - expected).abs() < 1e-12,
            "time: {time}, currents: {currents:?}"
        );
        device.advance_state();
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_laplace_current_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_laplace_current(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ laplace_nd(V(p, n), '{1.0}, '{1.0, 1.0});
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    assert_eq!(
        model.laplace_filters.len(),
        1,
        "fixture must contain one compiled Laplace filter"
    );
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("CLAPCANON1", model, &artifact, &[1, 0])
            .expect("canonical Laplace current uses native JIT path");
    assert!(device.is_using_native());

    device.update_voltages(&[4.0]);
    assert_eq!(
        device
            .try_evaluate()
            .expect("canonical Laplace DC evaluation succeeds")[0]
            .to_bits(),
        4.0_f64.to_bits()
    );

    device.advance_state();
    device.set_analysis_type(2);
    device.set_timestep(0.5);
    device.update_voltages(&[4.0]);
    let currents = device
        .try_evaluate()
        .expect("canonical Laplace transient evaluation succeeds");
    assert!(
        (currents[0] - (4.0 / 3.0)).abs() < 1.0e-12,
        "currents: {currents:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn laplace_zp_dc_jacobian_matches_lrm_gain_across_lowering() {
    // LRM 4.5.11.1 uses 1-s/root: nonzero root factors are unity at DC.
    for (case, zeros, poles, expected) in [
        ("real", "-2.0, 0.0", "-4.0, 0.0", 1.0),
        (
            "complex",
            "-1.0, 2.0, -1.0, -2.0",
            "-3.0, 4.0, -3.0, -4.0",
            1.0,
        ),
    ] {
        let source = format!(
            r#"
`include "disciplines.vams"
module laplace_zp_dc_parity(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ laplace_zp(V(p, n), '{{{zeros}}}, '{{{poles}}});
endmodule
"#
        );
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let model = std::sync::Arc::new(
            compiler
                .compile(&source)
                .expect("compile legacy pole-zero bytecode model"),
        );
        let artifact = compiler
            .compile_canonical_ir(&source)
            .expect("compile canonical pole-zero IR");

        #[cfg(feature = "native-bytecode-contract-tests")]
        let mut legacy = VerilogADevice::try_new(
            format!("LZP_LEGACY_{case}"),
            std::sync::Arc::clone(&model),
            &[1, 0],
        )
        .expect("legacy pole-zero current uses native bytecode JIT");
        let mut canonical = VerilogADevice::try_new_with_canonical_ir(
            format!("LZP_CANONICAL_{case}"),
            model,
            &artifact,
            &[1, 0],
        )
        .expect("canonical pole-zero current uses native JIT");

        let (canonical_matrix, _) = stamp_device(&mut canonical, &[3.0]);
        let canonical_gain = canonical_matrix.get(&(0, 0)).copied().unwrap_or_default();
        assert!(
            (canonical_gain - expected).abs() <= 1.0e-12,
            "{case} canonical gain: {canonical_gain}"
        );

        #[cfg(feature = "native-bytecode-contract-tests")]
        {
            let (legacy_matrix, _) = stamp_device(&mut legacy, &[3.0]);
            let legacy_gain = legacy_matrix.get(&(0, 0)).copied().unwrap_or_default();
            assert!(
                (legacy_gain - expected).abs() <= 1.0e-12,
                "{case} legacy gain: {legacy_gain}"
            );
            assert_eq!(legacy_gain.to_bits(), canonical_gain.to_bits());
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_zi_current_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_zi_current(p, n);
    inout p, n;
    electrical p, n;
    real y;
    analog begin
        y = zi_nd(V(p, n), '{0.25}, '{1.0, -0.75}, 1.0e-6, 0.0);
        I(p, n) <+ y;
    end
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    assert_eq!(
        model.zi_filters.len(),
        1,
        "fixture must contain one compiled zi filter"
    );
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("CZICANON1", model, &artifact, &[1, 0])
            .expect("canonical zi current uses native JIT path");
    assert!(device.is_using_native());

    device.set_analysis_type(0);
    device.update_voltages(&[2.0]);
    let currents = device
        .try_evaluate()
        .expect("canonical zi DC evaluation succeeds");
    assert!(
        (currents[0] - 2.0).abs() < 1.0e-12,
        "DC currents: {currents:?}"
    );

    device.try_begin_analysis(2).unwrap();
    device.set_timestep(0.5e-6);

    device.set_time(0.0);
    device.update_voltages(&[1.0]);
    let first = device
        .try_evaluate()
        .expect("canonical zi first sample succeeds")[0];
    let repeated = device
        .try_evaluate()
        .expect("canonical zi repeated sample succeeds")[0];
    assert_eq!(first.to_bits(), repeated.to_bits());
    assert!((first - 0.25).abs() < 1.0e-12, "first sample: {first}");
    device.try_advance_state().unwrap();

    device.set_time(0.5e-6);
    device.update_voltages(&[1.0]);
    let held = device
        .try_evaluate()
        .expect("canonical zi hold evaluation succeeds")[0];
    assert!((held - 0.25).abs() < 1.0e-12, "held output: {held}");
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_cross_current_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_cross_current(p, n);
    inout p, n;
    electrical p, n;
    real k;
    analog begin
        @(cross(V(p, n), 1)) k = k + 1.0;
        I(p, n) <+ k;
    end
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("CROSSCANON1", model, &artifact, &[1, 0])
            .expect("canonical cross current uses native JIT path");
    assert!(device.is_using_native());

    device.set_analysis_type(0);
    device.update_voltages(&[7.0]);
    let dc_currents = device
        .try_evaluate()
        .expect("canonical cross DC evaluation succeeds");
    assert_eq!(dc_currents[0], 0.0);

    device.try_begin_analysis(2).unwrap();
    // The point at the crossing, a step past the last one, solves its left
    // limit; the count acts from the next point on.
    for (time, step, voltage, expected) in [
        (0.0, 0.0, -1.0, 0.0),
        (0.5, 0.5, 1.0, 0.0),
        (1.0, 0.5, 2.0, 1.0),
    ] {
        device.set_time(time);
        device.set_timestep(step);
        device.update_voltages(&[voltage]);
        let currents = device
            .try_evaluate()
            .expect("canonical cross transient evaluation succeeds");
        assert!(
            (currents[0] - expected).abs() < 1e-12,
            "time: {time}, currents: {currents:?}"
        );
        device.advance_state();
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_above_current_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_above_current(p, n);
    inout p, n;
    electrical p, n;
    real k;
    analog begin
        @(above(V(p, n) - 1.5)) k = k + 1.0;
        I(p, n) <+ k;
    end
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("ABOVECANON1", model, &artifact, &[1, 0])
            .expect("canonical above current uses native JIT path");
    assert!(device.is_using_native());

    device.update_voltages(&[1.0]);
    let currents = device
        .try_evaluate()
        .expect("canonical below-threshold above evaluation succeeds");
    assert_eq!(currents[0].to_bits(), 0.0_f64.to_bits());
    device.try_advance_state().unwrap();

    device.set_time(1.0);
    device.update_voltages(&[2.0]);
    let currents = device
        .try_evaluate()
        .expect("canonical above-threshold above evaluation succeeds");
    assert_eq!(currents[0].to_bits(), 1.0_f64.to_bits());
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_timer_current_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_timer_current(p, n);
    inout p, n;
    electrical p, n;
    real k;
    analog begin
        @(timer(1.0, 0.5)) k = k + 1.0;
        I(p, n) <+ k;
    end
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("TMRCANON1", model, &artifact, &[1, 0])
            .expect("canonical timer current uses native JIT path");
    assert!(device.is_using_native());
    device.set_analysis_type(2);
    device.set_timestep(0.01);

    // The point at each tick solves its left limit; the count acts from the
    // next point on.
    for (time, expected) in [
        (0.75, 0.0_f64),
        (1.0, 0.0_f64),
        (1.25, 1.0_f64),
        (1.5, 1.0_f64),
        (1.75, 2.0_f64),
    ] {
        device.set_time(time);
        let currents = device
            .try_evaluate()
            .expect("canonical timer current evaluation succeeds");
        assert_eq!(currents[0].to_bits(), expected.to_bits(), "time: {time}");
        device.try_advance_state().unwrap();
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_ddx_current_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_ddx_current(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ ddx(V(p, n) * V(p, n), V(p, n));
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("DDXCANON1", model, &artifact, &[1, 0])
            .expect("canonical ddx current uses native JIT path");
    assert!(device.is_using_native());

    device.update_voltages(&[3.0]);
    let currents = device
        .try_evaluate()
        .expect("canonical ddx current evaluation succeeds");
    assert_eq!(currents[0].to_bits(), 6.0_f64.to_bits());

    let (matrix, rhs) = stamp_device(&mut device, &[3.0]);
    let jacobian = matrix.get(&(0, 0)).copied().unwrap_or_default();
    assert_eq!(
        jacobian.to_bits(),
        2.0_f64.to_bits(),
        "native ddx stamp must carry the second derivative: {matrix:?}"
    );
    assert!(
        rhs.values().map(|value| value.abs()).sum::<f64>() <= 1.0e-12,
        "linearized ddx residual should have zero affine remainder: {rhs:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_solver_branch_flow_ddx_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_flow_ddx(p, n, ctrl, out, reverse, monitor);
    inout p, n, ctrl, out, reverse, monitor;
    electrical p, n, ctrl, out, reverse, monitor;
    analog begin
        V(p,n) <+ 0.25;
        I(out, n) <+ ddx(I(p,n) * I(p,n) + V(ctrl, n) * I(p,n), I(p,n));
        I(reverse, n) <+ ddx(I(p,n) * I(p,n) + V(ctrl, n) * I(p,n), I(n, p));
        I(monitor, n) <+ I(p,n) * I(p,n) + V(ctrl, n) * I(p,n);
    end
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler
        .compile(source)
        .expect("portable model accepts a solver-owned flow ddx axis");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("canonical model accepts a solver-owned flow ddx axis");
    let mut device = VerilogADevice::try_new_with_canonical_ir(
        "FLOWDDX1",
        model,
        &artifact,
        &[1, 0, 2, 3, 4, 5],
    )
    .expect("flow ddx compiles to native code without fallback");
    assert!(device.is_using_native());
    device.set_branch_current_indices(&[6]);

    let branch_flow = 0.37;
    let ctrl_voltage = 0.9;
    device.update_all_voltages(&[0.2, ctrl_voltage, 0.0, 0.0, 0.0, branch_flow]);
    let values = device
        .try_evaluate()
        .expect("native flow ddx evaluation succeeds");
    let expected = 2.0 * branch_flow + ctrl_voltage;
    assert!(
        (values[1] - expected).abs() <= 1.0e-12 * expected.abs().max(1.0),
        "native flow ddx={} expected={expected}; all contributions={values:?}",
        values[1]
    );
    assert!(
        (values[2] + expected).abs() <= 1.0e-12 * expected.abs().max(1.0),
        "reversed native flow ddx={} expected={}; all contributions={values:?}",
        values[2],
        -expected
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_classifies_magnetic_phi_as_flow_and_mmf_as_potential() {
    let source = r#"
`include "disciplines.vams"
module native_magnetic_ddx(p, n, out, monitor);
    inout p, n, out, monitor;
    magnetic p, n;
    electrical out, monitor;
    branch (p, n) sense;
    analog begin
        MMF(sense) <+ 0.25;
        I(out) <+ ddx(Phi(sense) * Phi(sense) + MMF(sense) * Phi(sense), Phi(sense));
        I(monitor) <+ Phi(sense) * Phi(sense) + MMF(sense) * Phi(sense);
    end
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler
        .compile(source)
        .expect("portable compiler classifies Phi as magnetic flow");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("canonical compiler classifies Phi as magnetic flow");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("MAGNETICDDX1", model, &artifact, &[1, 0, 2, 3])
            .expect("magnetic ddx compiles to native code without fallback");
    assert!(device.is_using_native());
    device.set_branch_current_indices(&[4]);

    let mmf = 0.8;
    let phi = 0.37;
    device.update_all_voltages(&[mmf, 0.0, 0.0, phi]);
    let values = device
        .try_evaluate()
        .expect("native magnetic ddx evaluates");
    let expected = 2.0 * phi + mmf;
    assert!(
        (values[1] - expected).abs() <= 1.0e-12 * expected.abs().max(1.0),
        "native magnetic ddx={} expected={expected}; contributions={values:?}",
        values[1]
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_differentiates_runtime_parameter_power_exponent() {
    let source = r#"
`include "disciplines.vams"
module native_runtime_power_exponent(p, n);
    inout p, n;
    electrical p, n;
    parameter real exponent = 2.5;
    analog I(p, n) <+ pow(V(p, n), exponent);
endmodule
"#;
    let mut device = canonical_device_from_source("POWEXP1", source);
    let x = 2.0_f64;
    let (matrix, _) = stamp_device(&mut device, &[x]);
    let expected = 2.5 * x.powf(1.5);
    let actual = matrix.get(&(0, 0)).copied().unwrap_or_default();
    assert!(
        (actual - expected).abs() <= 1.0e-12 * expected.abs(),
        "runtime-exponent Jacobian mismatch: native={actual} expected={expected}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_differentiates_runtime_parameter_power_exponent_twice() {
    let source = r#"
`include "disciplines.vams"
module native_runtime_power_exponent_ddx(p, n);
    inout p, n;
    electrical p, n;
    parameter real exponent = 2.5;
    analog I(p, n) <+ ddx(pow(V(p, n), exponent), V(p, n));
endmodule
"#;
    let mut device = canonical_device_from_source("POWEXPDDX1", source);
    let x = 2.0_f64;
    let currents = {
        device.update_voltages(&[x]);
        device
            .try_evaluate()
            .expect("runtime-exponent ddx evaluates natively")
    };
    let expected_current = 2.5 * x.powf(1.5);
    assert!((currents[0] - expected_current).abs() <= 1.0e-12 * expected_current.abs());

    let (matrix, _) = stamp_device(&mut device, &[x]);
    let expected_jacobian = 2.5 * 1.5 * x.powf(0.5);
    let actual = matrix.get(&(0, 0)).copied().unwrap_or_default();
    assert!(
        (actual - expected_jacobian).abs() <= 1.0e-12 * expected_jacobian.abs(),
        "runtime-exponent second derivative mismatch: native={actual} expected={expected_jacobian}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_differentiates_solution_dependent_power_exponent_twice() {
    let source = r#"
`include "disciplines.vams"
module native_solution_power_exponent_ddx(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ ddx(
        pow(V(p, n) + 3.0, 0.5 + 0.1 * V(p, n)),
        V(p, n));
endmodule
"#;
    let mut device = canonical_device_from_source("POWSOLDDX1", source);
    let x = 0.75_f64;
    device.update_voltages(&[x]);
    let currents = device
        .try_evaluate()
        .expect("solution-dependent exponent ddx evaluates natively");

    let base = x + 3.0;
    let exponent = 0.5 + 0.1 * x;
    let power = base.powf(exponent);
    let logarithmic_derivative = 0.1 * base.ln() + exponent / base;
    let expected_current = power * logarithmic_derivative;
    assert!(
        (currents[0] - expected_current).abs() <= 1.0e-11 * expected_current.abs().max(1.0),
        "solution-dependent exponent derivative mismatch: native={} expected={expected_current}",
        currents[0]
    );

    let (matrix, _) = stamp_device(&mut device, &[x]);
    let logarithmic_second_derivative = 0.2 / base - exponent / base.powi(2);
    let expected_jacobian =
        power * (logarithmic_derivative.powi(2) + logarithmic_second_derivative);
    let actual = matrix.get(&(0, 0)).copied().unwrap_or_default();
    assert!(
        (actual - expected_jacobian).abs() <= 1.0e-11 * expected_jacobian.abs().max(1.0),
        "solution-dependent exponent second derivative mismatch: native={actual} expected={expected_jacobian}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_assignment_fed_ddx_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_ddx_assignment_fed(p, n);
    inout p, n;
    electrical p, n;
    real x;
    analog begin
        x = V(p, n) * V(p, n);
        I(p, n) <+ ddx(x, V(p, n));
    end
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("DDXVARCANON1", model, &artifact, &[1, 0])
            .expect("assignment-fed ddx uses native derivative shadows");
    assert!(device.is_using_native());

    device.update_voltages(&[3.0]);
    let currents = device
        .try_evaluate()
        .expect("assignment-fed canonical ddx evaluates");
    assert_eq!(currents[0].to_bits(), 6.0_f64.to_bits());
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_array_fed_ddx_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_ddx_array_fed(p, n);
    inout p, n;
    electrical p, n;
    real q[0:1];
    integer idx;
    analog begin
        idx = 1;
        q[idx] = V(p, n) * V(p, n);
        I(p, n) <+ ddx(q[idx], V(p, n));
    end
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("DDXARRCANON1", model, &artifact, &[1, 0])
            .expect("array-fed ddx uses native derivative shadow array");
    assert!(device.is_using_native());

    device.update_voltages(&[3.0]);
    let currents = device
        .try_evaluate()
        .expect("array-fed canonical ddx current evaluation succeeds");
    assert_eq!(currents[0].to_bits(), 6.0_f64.to_bits());
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_math_intrinsic_ddx_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_ddx_math(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ ddx(
          log10(V(p, n) + 3.0)
        + tan(V(p, n) * 0.1)
        + sinh(V(p, n) * 0.2)
        + cosh(V(p, n) * 0.15)
        + tanh(V(p, n) * 0.3)
        + asinh(V(p, n) * 0.4)
        + acosh(V(p, n) + 2.0)
        + atanh(V(p, n) * 0.1)
        + asin(V(p, n) * 0.07)
        + acos(V(p, n) * 0.05)
        + atan(V(p, n) * 0.2)
        + atan2(V(p, n), V(p, n) + 1.0),
        V(p, n));
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("DDXMATHCANON1", model, &artifact, &[1, 0])
            .expect("math-intrinsic ddx uses native analytic derivatives");
    assert!(device.is_using_native());

    let x = 0.4_f64;
    device.update_voltages(&[x]);
    let currents = device
        .try_evaluate()
        .expect("math-intrinsic canonical ddx current evaluation succeeds");
    let expected = 1.0 / ((x + 3.0) * std::f64::consts::LN_10)
        + 0.1 / (x * 0.1).cos().powi(2)
        + 0.2 * (x * 0.2).cosh()
        + 0.15 * (x * 0.15).sinh()
        + 0.3 * (1.0 - (x * 0.3).tanh().powi(2))
        + 0.4 / ((x * 0.4).powi(2) + 1.0).sqrt()
        + 1.0 / ((x + 1.0).sqrt() * (x + 3.0).sqrt())
        + 0.1 / (1.0 - (x * 0.1).powi(2))
        + 0.07 / (1.0 - (x * 0.07).powi(2)).sqrt()
        - 0.05 / (1.0 - (x * 0.05).powi(2)).sqrt()
        + 0.2 / (1.0 + (x * 0.2).powi(2))
        + 1.0 / ((x + 1.0).powi(2) + x.powi(2));
    let delta = (currents[0] - expected).abs();
    assert!(
        delta <= 1.0e-10 * expected.abs().max(1.0),
        "math ddx current mismatch: native={} expected={} delta={}",
        currents[0],
        expected,
        delta
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_limit_current_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_limit_current(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ $limit(V(p, n), 0.5);
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("LIMITCANON1", model, &artifact, &[1, 0])
            .expect("canonical limit current uses native JIT path");
    assert!(device.is_using_native());

    device.update_voltages(&[0.0]);
    let currents = device
        .try_evaluate()
        .expect("canonical first limit evaluation succeeds");
    assert_eq!(currents[0].to_bits(), 0.0_f64.to_bits());

    device.update_voltages(&[10.0]);
    let currents = device
        .try_evaluate()
        .expect("canonical upward limit evaluation succeeds");
    assert_eq!(currents[0].to_bits(), 0.5_f64.to_bits());

    let currents = device
        .try_evaluate()
        .expect("canonical repeated limit evaluation succeeds");
    assert_eq!(currents[0].to_bits(), 1.0_f64.to_bits());
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_table_model_current_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_table_current(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ $table_model(V(p, n), 0.0, 0.0, 1.0, 2.0, 2.0, 8.0);
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("TABLECANON1", model, &artifact, &[1, 0])
            .expect("canonical table model current uses native JIT path");
    assert!(device.is_using_native());

    device.update_voltages(&[1.5]);
    let currents = device
        .try_evaluate()
        .expect("canonical table model current evaluation succeeds");
    assert_eq!(currents.len(), 1);
    assert!((currents[0] - 5.0).abs() < 1e-12, "currents: {currents:?}");
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_inverse_hyperbolic_current_without_fallback() {
    let input = 0.25_f64;
    let cases = [
        (
            "ASINHCANON1",
            r#"
`include "disciplines.vams"
module native_canonical_asinh_current(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ asinh(V(p, n));
endmodule
"#,
            input.asinh(),
        ),
        (
            "ACOSHCANON1",
            r#"
`include "disciplines.vams"
module native_canonical_acosh_current(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ acosh(V(p, n) + 2.0);
endmodule
"#,
            (input + 2.0).acosh(),
        ),
        (
            "ATANHCANON1",
            r#"
`include "disciplines.vams"
module native_canonical_atanh_current(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ atanh(V(p, n) / 2.0);
endmodule
"#,
            (input / 2.0).atanh(),
        ),
    ];

    for (instance_name, source, expected) in cases {
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let model = compiler.compile(source).expect("compile bytecode model");
        let artifact = compiler
            .compile_canonical_ir(source)
            .expect("compile canonical IR");
        let mut device =
            VerilogADevice::try_new_with_canonical_ir(instance_name, model, &artifact, &[1, 0])
                .expect("canonical inverse hyperbolic current uses native JIT path");
        assert!(device.is_using_native());

        device.update_voltages(&[input]);
        let currents = device
            .try_evaluate()
            .expect("canonical inverse hyperbolic current evaluation succeeds");
        assert!(
            (currents[0] - expected).abs() < 1e-12,
            "instance: {instance_name}, currents: {currents:?}, expected: {expected}"
        );
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_bitnot_current_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_bitnot_current(p, n);
    inout p, n;
    electrical p, n;
    integer x;
    analog begin
        x = V(p, n);
        I(p, n) <+ ~x;
    end
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("BITNOTCANON1", model, &artifact, &[1, 0])
            .expect("canonical bit-not current uses native JIT path");
    assert!(device.is_using_native());

    device.update_voltages(&[12.0]);
    let currents = device
        .try_evaluate()
        .expect("canonical bit-not current evaluation succeeds");
    assert_eq!(currents[0].to_bits(), (-13.0_f64).to_bits());
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_simparam_current_without_fallback() {
    let input = 4.0;
    let cases = [
        (
            "SIMPARAMGMIN1",
            "native_canonical_simparam_gmin",
            r#"$simparam("gmin")"#,
            1.0e-12_f64,
        ),
        (
            "SIMPARAMTNOM1",
            "native_canonical_simparam_tnom",
            r#"$simparam("tnom")"#,
            27.0,
        ),
        (
            "SIMPARAMVERSION1",
            "native_canonical_simparam_version",
            r#"$simparam("simulatorVersion")"#,
            1.0,
        ),
        (
            "SIMPARAMUNKNOWN1",
            "native_canonical_simparam_unknown",
            r#"$simparam("unknown", 0.0)"#,
            0.0,
        ),
        (
            "SIMPARAMFALLBACK1",
            "native_canonical_simparam_fallback",
            r#"$simparam("gmin", (V(p, n) * 0.25) + 7.0)"#,
            1.0e-12,
        ),
    ];

    for (instance_name, module_name, expression, expected) in cases {
        let source = format!(
            r#"
`include "disciplines.vams"
module {module_name}(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ {expression};
endmodule
"#
        );
        let compiler = VerilogACompiler::new(CompilerOptions::default());
        let model = compiler.compile(&source).expect("compile bytecode model");
        let artifact = compiler
            .compile_canonical_ir(&source)
            .expect("compile canonical IR");
        let mut device =
            VerilogADevice::try_new_with_canonical_ir(instance_name, model, &artifact, &[1, 0])
                .expect("canonical simparam current uses native JIT path");
        assert!(device.is_using_native());

        device.update_voltages(&[input]);
        let currents = device
            .try_evaluate()
            .expect("canonical simparam current evaluation succeeds");
        assert_eq!(currents.len(), 1);
        let tolerance = if expected.abs() < 1.0e-9 {
            1.0e-18
        } else {
            1.0e-12
        };
        assert!(
            (currents[0] - expected).abs() < tolerance,
            "instance: {instance_name}, currents: {currents:?}, expected: {expected}"
        );
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_hypot_current_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_hypot_current(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ hypot(V(p, n), 2.0);
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("HYPOTCANON1", model, &artifact, &[1, 0])
            .expect("canonical hypot current uses native JIT path");
    assert!(device.is_using_native());

    let input = 3.0;
    device.update_voltages(&[input]);
    let currents = device
        .try_evaluate()
        .expect("canonical hypot current evaluation succeeds");
    assert_eq!(currents.len(), 1);
    assert!(
        (currents[0] - input.hypot(2.0)).abs() < 1.0e-12,
        "currents: {currents:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_hypot_ddx_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_hypot_ddx(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ ddx(hypot(2.0 * V(p, n), V(p, n) + 3.0), V(p, n));
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("HYPOTDDXCANON1", model, &artifact, &[1, 0])
            .expect("canonical hypot ddx uses native analytic derivative");
    assert!(device.is_using_native());

    let x = 0.4_f64;
    device.update_voltages(&[x]);
    let currents = device
        .try_evaluate()
        .expect("canonical hypot ddx evaluation succeeds");
    let left = 2.0 * x;
    let right = x + 3.0;
    let expected = (left * 2.0 + right) / left.hypot(right);
    assert!(
        (currents[0] - expected).abs() <= 1.0e-12,
        "currents: {currents:?}, expected: {expected}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_analysis_aliases_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_analysis_aliases(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ analysis("op")
        + 2.0 * analysis("smallsig")
        + 4.0 * analysis("smallsignal")
        + 8.0 * analysis("small_signal");
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device =
        VerilogADevice::try_new_with_canonical_ir("ANALIAS1", model, &artifact, &[1, 0])
            .expect("canonical analysis aliases use native JIT path");
    assert!(device.is_using_native());

    for (analysis_type, expected) in [(0, 1.0), (1, 14.0), (2, 0.0), (3, 14.0), (4, 0.0)] {
        device.set_analysis_type(analysis_type);
        device.update_voltages(&[0.0]);
        let currents = device
            .try_evaluate()
            .expect("canonical analysis alias evaluation succeeds");
        assert_eq!(
            currents[0].to_bits(),
            f64::to_bits(expected),
            "analysis_type: {analysis_type}, currents: {currents:?}"
        );
    }
}

#[cfg(all(target_arch = "x86_64", feature = "native-bytecode-contract-tests"))]
#[test]
fn native_device_canonical_ir_cache_key_does_not_reuse_bytecode_native_image() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_cache_guard(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ sqrt(V(p, n));
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = std::sync::Arc::new(compiler.compile(source).expect("compile bytecode model"));
    let artifact = canonical_artifact_with_unlowerable_calls(&compiler, source);

    let bytecode_device =
        VerilogADevice::try_new("BYTECACHE1", std::sync::Arc::clone(&model), &[1, 0])
            .expect("bytecode-native path compiles and populates cache");
    assert!(bytecode_device.is_using_native());

    let error = VerilogADevice::try_new_with_canonical_ir(
        "CANONCACHE1",
        std::sync::Arc::clone(&model),
        &artifact,
        &[1, 0],
    )
    .expect_err("canonical-native path must not reuse cached bytecode-native image");

    // Whichever canonical route reports it — the CFG lowering refuses the call
    // by name and the postfix plan behind it refuses the same intrinsic — the
    // name is in the message, and a reused bytecode-native image would have
    // been a success instead.
    assert!(error.to_string().contains(UNLOWERABLE_INTRINSIC), "{error}");
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_scalar_assignment_pass() {
    let model = assignment_fed_model();
    let mut device = native_contract_try_new("AN1", model, &[1, 0])
        .expect("assignment-fed model uses native JIT");
    assert!(device.is_using_native());

    let (matrix, rhs) = stamp_device(&mut device, &[8.0]);

    assert!(
        (matrix.get(&(0, 0)).copied().unwrap_or_default() - 0.25).abs() < 1e-12,
        "matrix: {matrix:?}"
    );
    assert!(
        rhs.values().map(|value| value.abs()).sum::<f64>() < 1e-12,
        "rhs: {rhs:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_scalar_assignments_in_source_order() {
    let model = chained_assignment_model();
    assert!(
        model.assignment_steps.len() >= 2,
        "fixture must contain multiple scalar assignment steps"
    );
    let mut device = native_contract_try_new("ACHAIN1", model, &[1, 0])
        .expect("assignment-chain model uses native JIT");
    assert!(device.is_using_native());
    // No entry of a CFG plan reads either link of the chain, so the pass that
    // used to carry it is not emitted at all and the order under test is the
    // prelude's. The stamp below is what pins that order: a chain evaluated
    // out of order gives a different conductance.
    // The explicit bytecode-contract feature selects the postfix planner,
    // where the chain is carried by one assignment pass instead.
    assert_eq!(
        device.native_plan_stats().assignment_entry_points,
        usize::from(cfg!(feature = "native-bytecode-contract-tests"))
    );

    let (matrix, rhs) = stamp_device(&mut device, &[8.0]);

    assert!(
        (matrix.get(&(0, 0)).copied().unwrap_or_default() - 0.5).abs() < 1e-12,
        "matrix: {matrix:?}"
    );
    assert!(
        rhs.values().map(|value| value.abs()).sum::<f64>() < 1e-12,
        "rhs: {rhs:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_scalar_simulator_context_reads() {
    let model = scalar_context_model();
    let artifact = canonical_artifact_for_model(&model);
    let mut device = native_contract_try_new("CTX1", model, &[1, 0])
        .expect("context scalar model uses native JIT");
    device.set_temperature(310.0);
    device.set_time(2.0);
    device.set_multiplicity(3.0);
    device.update_voltages(&[4.0]);

    let currents = device
        .try_evaluate()
        .expect("native context scalar evaluation succeeds");

    assert!(
        (currents[0] - 52.04).abs() < 1e-12,
        "currents: {currents:?}"
    );
    observe(&mut device, &artifact);
    assert!((device.variable("gain").unwrap() - 13.01).abs() < 1e-12);
}

/// The observation pass publishes every named variable, including the ones no
/// equation reads, and publishes exactly what the evaluation's own inputs give.
///
/// This is what makes [`VerilogADevice::variable`] mean "as the last
/// observation left it". `unread` and `chained` are declared variables that no
/// contribution, condition or Jacobian loads, so once the evaluation kernel is
/// rooted on what it reads, nothing but the observation pass has any reason to
/// compute them — and their values here are exact, not tolerances, because the
/// pass is the same machine code the evaluation used to run.
#[cfg(target_arch = "x86_64")]
#[test]
fn native_observation_publishes_every_named_variable_including_unread_ones() {
    let source = r#"
`include "disciplines.vams"
module observation_pin(p, n);
    inout p, n;
    electrical p, n;
    parameter real scale = 3.0;
    real driven, unread, chained;
    analog begin
        driven = V(p, n) * scale;
        unread = driven * driven + 1.0;
        chained = unread * 2.0;
        I(p, n) <+ driven * 1.0e-3;
    end
endmodule
"#;
    let model = compile(source);
    let artifact = canonical_artifact_for_model(&model);
    let mut device = native_contract_try_new("OBS1", model, &[1, 0])
        .expect("observation pin model uses native JIT");
    device.update_voltages(&[2.0]);
    let currents = device.try_evaluate().expect("native evaluation succeeds");
    assert!(
        (currents[0] - 6.0e-3).abs() < 1e-18,
        "currents: {currents:?}"
    );

    observe(&mut device, &artifact);
    assert_eq!(device.variable("driven"), Some(6.0));
    assert_eq!(device.variable("unread"), Some(37.0));
    assert_eq!(device.variable("chained"), Some(74.0));
    let observed = named_variable_bits(&device);

    // A second observation at the same operating point publishes the same
    // values: it reads the context the evaluation left and advances nothing.
    observe(&mut device, &artifact);
    assert_eq!(
        observed,
        named_variable_bits(&device),
        "an observation must not move the array it publishes"
    );

    // And it disturbed nothing the evaluation owns: the same bias still
    // produces the same current.
    let currents = device
        .try_evaluate()
        .expect("native re-evaluation succeeds");
    assert!(
        (currents[0] - 6.0e-3).abs() < 1e-18,
        "currents: {currents:?}"
    );
}

/// A module whose assignment pass has no steps emits no pass, and the kernels
/// that used to call it call nothing.
///
/// The fixture is the smallest module that reaches the backend: nothing
/// procedural to assign, so no static condition, no event state and no
/// simulator-control task variable to publish either. What the image used to
/// hold for it was a function whose whole body was a return, called from both
/// kernels and both drivers on every Newton iteration. The control below has
/// one assignment and gets its pass back, so this is a statement about the pass
/// and not about the compiler declining to emit one.
#[cfg(target_arch = "x86_64")]
#[test]
fn a_module_with_no_assignments_emits_no_assignment_pass() {
    let model = compile(
        r#"
`include "disciplines.vams"
module native_no_assignments(p, n);
    inout p, n;
    electrical p, n;
    parameter real resistance = 500.0;
    analog I(p, n) <+ V(p, n) / resistance;
endmodule
"#,
    );
    assert!(
        model.assignment_steps.is_empty(),
        "the fixture must have nothing to assign"
    );
    let mut device = native_contract_try_new("NOASSIGN1", model, &[1, 0])
        .expect("assignment-free model uses native JIT");
    assert_eq!(
        device.native_plan_stats().assignment_entry_points,
        0,
        "an assignment pass with no steps must not be emitted"
    );

    // And the image is still whole: the kernel that no longer calls a pass
    // still evaluates the module.
    device.update_voltages(&[10.0]);
    let currents = device
        .try_evaluate()
        .expect("assignment-free native evaluation succeeds");
    assert!((currents[0] - 0.02).abs() < 1e-18, "currents: {currents:?}");
    assert!(device.fused_stamp_driver_is_active());

    // The control. `$bound_step` is one of the two names a CFG plan roots its
    // pass on — the stepper reads it back between evaluations and no entry ever
    // reads it — so this module's pass has exactly one thing in it and is
    // emitted. A procedural variable would not do: an entry that read one would
    // read a prelude slot instead, and the pass would be empty here too, which
    // would make the pin above a statement about nothing.
    let model = compile(
        r#"
`include "disciplines.vams"
module native_one_assignment(p, n);
    inout p, n;
    electrical p, n;
    parameter real resistance = 500.0;
    analog begin
        $bound_step(1.0e-6);
        I(p, n) <+ V(p, n) / resistance;
    end
endmodule
"#,
    );
    let device = native_contract_try_new("ONEASSIGN1", model, &[1, 0])
        .expect("single-assignment model uses native JIT");
    assert_eq!(
        device.native_plan_stats().assignment_entry_points,
        1,
        "a pass with steps is emitted exactly as it was"
    );
}

/// Every named variable by IEEE bits, so a comparison is exact and a NaN
/// compares equal to itself.
#[cfg(target_arch = "x86_64")]
fn named_variable_bits(device: &VerilogADevice) -> Vec<(String, u64)> {
    device
        .variables()
        .map(|(name, value)| (name.to_string(), value.to_bits()))
        .collect()
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_analysis_guards_without_fallback() {
    let model = analysis_guard_model();
    let mut device =
        native_contract_try_new("ANG1", model, &[1, 0]).expect("analysis model uses native JIT");
    assert!(device.is_using_native());

    device.update_voltages(&[2.0]);
    assert_eq!(
        device
            .try_evaluate()
            .expect("native dc analysis guard succeeds")[0]
            .to_bits(),
        10.0_f64.to_bits()
    );

    device.set_analysis_type(2);
    device.update_voltages(&[2.0]);
    assert_eq!(
        device
            .try_evaluate()
            .expect("native transient analysis guard succeeds")[0]
            .to_bits(),
        24.0_f64.to_bits()
    );

    device.set_analysis_type(4);
    device.update_voltages(&[2.0]);
    assert_eq!(
        device
            .try_evaluate()
            .expect("native static analysis guard succeeds")[0]
            .to_bits(),
        28.0_f64.to_bits()
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_above_assignments_without_fallback() {
    let model = above_assignment_model();
    let artifact = canonical_artifact_for_model(&model);
    let mut device =
        native_contract_try_new("ABV1", model, &[1, 0]).expect("above model uses native JIT");
    assert!(device.is_using_native());

    device.update_voltages(&[1.0]);
    let currents = device
        .try_evaluate()
        .expect("native below-threshold above evaluation succeeds");
    observe(&mut device, &artifact);
    assert_eq!(device.variable("gate"), Some(0.0));
    assert_eq!(currents[0].to_bits(), 0.0_f64.to_bits());
    device.try_advance_state().unwrap();

    device.set_time(1.0);
    device.update_voltages(&[2.0]);
    let currents = device
        .try_evaluate()
        .expect("native above-threshold above evaluation succeeds");
    observe(&mut device, &artifact);
    assert_eq!(device.variable("gate"), Some(1.0));
    assert_eq!(currents[0].to_bits(), 1.0_f64.to_bits());
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_timer_assignments_without_fallback() {
    let model = timer_assignment_model();
    let artifact = canonical_artifact_for_model(&model);
    let mut device =
        native_contract_try_new("TMR1", model, &[1, 0]).expect("timer model uses native JIT");
    assert!(device.is_using_native());
    device.set_analysis_type(2);
    device.set_timestep(0.01);

    // The point at each tick solves its left limit; the count acts from the
    // next point on.
    for (time, expected) in [
        (0.75, 0.0),
        (1.0, 0.0),
        (1.25, 1.0),
        (1.5, 1.0),
        (1.75, 2.0),
    ] {
        device.set_time(time);
        let currents = device
            .try_evaluate()
            .expect("native timer evaluation succeeds");
        observe(&mut device, &artifact);
        assert_eq!(device.variable("tick"), Some(expected), "time: {time}");
        assert_eq!(currents[0].to_bits(), expected.to_bits(), "time: {time}");
        device.try_advance_state().unwrap();
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_transition_assignments_without_fallback() {
    let model = transition_assignment_model();
    let artifact = canonical_artifact_for_model(&model);
    let mut device =
        native_contract_try_new("TRN1", model, &[1, 0]).expect("transition model uses native JIT");
    assert!(device.is_using_native());
    device.set_analysis_type(2);

    device.set_time(0.0);
    device.update_voltages(&[0.0]);
    assert_eq!(
        device
            .try_evaluate()
            .expect("native transition startup evaluation succeeds")[0]
            .to_bits(),
        0.0_f64.to_bits()
    );
    device.advance_state();

    for (time, expected) in [(1.0, 0.0), (1.4, 0.5), (1.6, 1.0)] {
        device.set_time(time);
        device.update_voltages(&[1.0]);
        let currents = device
            .try_evaluate()
            .expect("native transition evaluation succeeds");
        observe(&mut device, &artifact);
        assert!(
            (device.variable("y").unwrap() - expected).abs() < 1e-12,
            "time: {time}"
        );
        assert!(
            (currents[0] - expected).abs() < 1e-12,
            "time: {time}, currents: {currents:?}"
        );
        device.advance_state();
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_slew_assignments_without_fallback() {
    let model = slew_assignment_model();
    let artifact = canonical_artifact_for_model(&model);
    let mut device =
        native_contract_try_new("SLW1", model, &[1, 0]).expect("slew model uses native JIT");
    assert!(device.is_using_native());
    device.set_analysis_type(2);

    for (time, voltage, expected) in [(0.0, 0.0, 0.0), (0.5, 10.0, 1.0), (1.0, 10.0, 2.0)] {
        device.set_time(time);
        device.update_voltages(&[voltage]);
        let currents = device
            .try_evaluate()
            .expect("native slew evaluation succeeds");
        observe(&mut device, &artifact);
        assert!(
            (device.variable("y").unwrap() - expected).abs() < 1e-12,
            "time: {time}"
        );
        assert!(
            (currents[0] - expected).abs() < 1e-12,
            "time: {time}, currents: {currents:?}"
        );
        device.advance_state();
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_absdelay_assignments_without_fallback() {
    let model = absdelay_assignment_model();
    let artifact = canonical_artifact_for_model(&model);
    let mut device =
        native_contract_try_new("DLY1", model, &[1, 0]).expect("absdelay model uses native JIT");
    assert!(device.is_using_native());

    device.set_analysis_type(0);
    device.update_voltages(&[7.0]);
    let dc_currents = device
        .try_evaluate()
        .expect("native absdelay DC evaluation succeeds");
    observe(&mut device, &artifact);
    assert_eq!(device.variable("y"), Some(7.0));
    assert_eq!(dc_currents[0], 7.0);

    device.set_analysis_type(2);
    for (time, voltage, expected) in [(0.0, 0.0, 0.0), (0.5, 1.0, 0.0), (1.0, 3.0, 1.0)] {
        device.set_time(time);
        device.update_voltages(&[voltage]);
        let currents = device
            .try_evaluate()
            .expect("native absdelay transient evaluation succeeds");
        observe(&mut device, &artifact);
        assert!(
            (device.variable("y").unwrap() - expected).abs() < 1e-12,
            "time: {time}"
        );
        assert!(
            (currents[0] - expected).abs() < 1e-12,
            "time: {time}, currents: {currents:?}"
        );
        device.advance_state();
    }

    device.set_time(1.25);
    device.update_voltages(&[5.0]);
    let currents = device
        .try_evaluate()
        .expect("native absdelay interpolation succeeds");
    observe(&mut device, &artifact);
    assert!((device.variable("y").unwrap() - 2.0).abs() < 1e-12);
    assert!((currents[0] - 2.0).abs() < 1e-12);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_absdelay_rejects_nonpositive_delay() {
    let source = r#"
`include "disciplines.vams"
module native_dynamic_delay_history(p, n);
    inout p, n;
    electrical p, n;
    parameter real td = 0.0;
    analog I(p, n) <+ absdelay(V(p, n), td);
endmodule
"#;
    let model = compile(source);
    let mut device = native_contract_try_new("DLYDYN1", model, &[1, 0])
        .expect("dynamic absdelay model uses native JIT");
    assert!(device.is_using_native());
    device.set_analysis_type(2);

    device.set_time(0.0);
    device.update_voltages(&[1.0]);
    let zero = device
        .try_evaluate()
        .expect_err("zero absdelay td must fail closed");
    assert!(zero.to_string().contains("strictly positive"));

    assert!(device.set_parameter("td", -1.0));
    let negative = device
        .try_evaluate()
        .expect_err("negative absdelay td must fail closed");
    assert!(negative.to_string().contains("strictly positive"));
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_cross_assignments_without_fallback() {
    let model = cross_assignment_model();
    let artifact = canonical_artifact_for_model(&model);
    let mut device =
        native_contract_try_new("XNG1", model, &[1, 0]).expect("cross model uses native JIT");
    assert!(device.is_using_native());

    device.set_analysis_type(0);
    device.update_voltages(&[7.0]);
    let dc_currents = device
        .try_evaluate()
        .expect("native cross DC evaluation succeeds");
    observe(&mut device, &artifact);
    assert_eq!(device.variable("y"), Some(0.0));
    assert_eq!(dc_currents[0], 0.0);

    // The point at the crossing, a step past the last one, solves its left
    // limit; the count acts from the next point on.
    device.set_analysis_type(2);
    for (time, step, voltage, expected) in [
        (0.0, 0.0, -1.0, 0.0),
        (0.5, 0.5, 1.0, 0.0),
        (1.0, 0.5, 2.0, 1.0),
    ] {
        device.set_time(time);
        device.set_timestep(step);
        device.update_voltages(&[voltage]);
        let currents = device
            .try_evaluate()
            .expect("native cross transient evaluation succeeds");
        observe(&mut device, &artifact);
        assert!(
            (device.variable("y").unwrap() - expected).abs() < 1e-12,
            "time: {time}"
        );
        assert!(
            (currents[0] - expected).abs() < 1e-12,
            "time: {time}, currents: {currents:?}"
        );
        device.advance_state();
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_thermal_voltage_context_read() {
    let model = thermal_voltage_model();
    let mut device = native_contract_try_new("VT1", model, &[1, 0])
        .expect("thermal voltage model uses native JIT");
    assert!(device.is_using_native());
    device.set_temperature(315.0);
    device.update_voltages(&[4.0]);

    let currents = device
        .try_evaluate()
        .expect("native thermal-voltage evaluation succeeds");

    assert!(
        (currents[0] - (thermal_voltage(315.0) * 4.0)).abs() < 1e-15,
        "currents: {currents:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_sqrt_expression() {
    let model = sqrt_model();
    let mut device =
        native_contract_try_new("SQ1", model, &[1, 0]).expect("sqrt model uses native JIT");
    assert!(device.is_using_native());
    device.update_voltages(&[4.0]);

    let currents = device
        .try_evaluate()
        .expect("native sqrt expression evaluation succeeds");

    assert!((currents[0] - 5.0).abs() < 1e-12, "currents: {currents:?}");
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_abs_assignment() {
    let model = abs_assignment_model();
    let artifact = canonical_artifact_for_model(&model);
    let mut device = native_contract_try_new("ABS1", model, &[1, 0])
        .expect("abs assignment model uses native JIT");
    assert!(device.is_using_native());
    device.set_temperature(315.0);
    device.update_voltages(&[4.0]);

    let currents = device
        .try_evaluate()
        .expect("native abs assignment evaluation succeeds");

    assert!((currents[0] - 20.0).abs() < 1e-12, "currents: {currents:?}");
    observe(&mut device, &artifact);
    assert_eq!(device.variable("gain"), Some(5.0));
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_ordered_comparison_assignments() {
    let model = comparison_assignment_model();
    let artifact = canonical_artifact_for_model(&model);
    let mut device = native_contract_try_new("CMP1", model, &[1, 0])
        .expect("comparison assignment model uses native JIT");
    assert!(device.is_using_native());
    device.set_temperature(315.0);
    device.update_voltages(&[4.0]);

    let currents = device
        .try_evaluate()
        .expect("native comparison assignment evaluation succeeds");

    assert!((currents[0] - 52.0).abs() < 1e-12, "currents: {currents:?}");
    observe(&mut device, &artifact);
    assert_eq!(device.variable("gain"), Some(13.0));
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_equality_assignments() {
    let model = equality_assignment_model();
    let artifact = canonical_artifact_for_model(&model);
    let mut device = native_contract_try_new("EQ1", model, &[1, 0])
        .expect("equality assignment model uses native JIT");
    assert!(device.is_using_native());
    device.set_temperature(315.0);
    device.update_voltages(&[4.0]);

    let currents = device
        .try_evaluate()
        .expect("native equality assignment evaluation succeeds");

    assert!((currents[0] - 36.0).abs() < 1e-12, "currents: {currents:?}");
    observe(&mut device, &artifact);
    assert_eq!(device.variable("gain"), Some(9.0));
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_logical_assignments() {
    let model = logical_assignment_model();
    let artifact = canonical_artifact_for_model(&model);
    let mut device = native_contract_try_new("LOG1", model, &[1, 0])
        .expect("logical assignment model uses native JIT");
    assert!(device.is_using_native());
    device.set_temperature(315.0);
    device.update_voltages(&[4.0]);

    let currents = device
        .try_evaluate()
        .expect("native logical assignment evaluation succeeds");

    assert!((currents[0] - 28.0).abs() < 1e-12, "currents: {currents:?}");
    observe(&mut device, &artifact);
    assert_eq!(device.variable("gain"), Some(7.0));
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_preserves_logical_truthiness_boundaries() {
    let model = logical_truthiness_model();
    let artifact = canonical_artifact_for_model(&model);
    let cases = [
        ("zero", 0.0, 4.0),
        ("tiny-nonzero", 0.5e-15, 3.0),
        ("former-epsilon-boundary", 1.0e-15, 3.0),
        ("positive-nonzero", 2.0e-15, 3.0),
    ];

    for (name, time, expected_gain) in cases {
        let mut device = native_contract_try_new("LOGT1", model.clone(), &[1, 0])
            .expect("logical truthiness model uses native JIT");
        assert!(device.is_using_native());
        device.set_time(time);
        device.update_voltages(&[2.0]);

        let currents = device
            .try_evaluate()
            .expect("native logical truthiness evaluation succeeds");

        observe(&mut device, &artifact);
        assert_eq!(device.variable("gain"), Some(expected_gain), "{name}");
        assert!(
            (currents[0] - (expected_gain * 2.0)).abs() < 1e-12,
            "{name}: currents: {currents:?}"
        );
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_ifelse_assignments() {
    let model = ifelse_assignment_model();
    let artifact = canonical_artifact_for_model(&model);
    let cases = [
        ("zero", 0.0, 3.0),
        ("tiny-nonzero", 0.5e-15, 2.0),
        ("former-epsilon-boundary", 1.0e-15, 2.0),
        ("positive-nonzero", 2.0e-15, 2.0),
    ];

    for (name, time, expected_gain) in cases {
        let mut device = native_contract_try_new("IFELSE1", model.clone(), &[1, 0])
            .expect("ifelse assignment model uses native JIT");
        assert!(device.is_using_native());
        device.set_time(time);
        device.update_voltages(&[4.0]);

        let currents = device
            .try_evaluate()
            .expect("native ifelse assignment evaluation succeeds");

        observe(&mut device, &artifact);
        assert_eq!(device.variable("gain"), Some(expected_gain), "{name}");
        assert!(
            (currents[0] - (expected_gain * 4.0)).abs() < 1e-12,
            "{name}: currents: {currents:?}"
        );
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_minmax_assignments() {
    let model = minmax_assignment_model();
    let artifact = canonical_artifact_for_model(&model);
    let cases = [
        ("low-temperature", 295.0, 295.0),
        ("nominal-temperature", 315.0, 330.0),
        ("high-temperature", 335.0, 355.0),
    ];

    for (name, temperature, expected_gain) in cases {
        let mut device = native_contract_try_new("MINMAX1", model.clone(), &[1, 0])
            .expect("min/max assignment model uses native JIT");
        assert!(device.is_using_native());
        device.set_temperature(temperature);
        device.update_voltages(&[2.0]);

        let currents = device
            .try_evaluate()
            .expect("native min/max assignment evaluation succeeds");

        observe(&mut device, &artifact);
        assert_eq!(device.variable("gain"), Some(expected_gain), "{name}");
        assert!(
            (currents[0] - (expected_gain * 2.0)).abs() < 1e-12,
            "{name}: currents: {currents:?}"
        );
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_exp_limexp_assignments() {
    let model = exp_limexp_assignment_model();
    let artifact = canonical_artifact_for_model(&model);
    // The model evaluates `limexp(($temperature - 300.0) * 0.1)`, so each
    // temperature below is chosen for the limexp argument it produces. The
    // threshold is 80, which puts every boundary at a temperature no device
    // sees — that is fine and is the point: this is a contract test for the
    // operator, not a bias point.
    // exp(time) rounded from a 256-bit MPFR reference. Keep the shared
    // limiter definition so both branches use the configured threshold.
    let cases = [
        // 1.0 — the ordinary exponential branch.
        ("nominal", 0.5, 310.0, 0x3ffa_6129_8e1e_069c),
        // Exactly 80.0. Both branches agree here and must produce the same
        // bits, which is what makes the threshold continuous rather than a
        // step the JIT could round either side of.
        ("at-threshold", 0.5, 1100.0, 0x3ffa_6129_8e1e_069c),
        // 85.0 — the linear arm. This case used to pass 750.0, for an
        // argument of 45.0 that was linear only under the old threshold of
        // 40; against the ruling it was an ordinary exponential and the test
        // stopped covering the arm it is named for.
        ("linear-limited", 0.25, 1150.0, 0x3ff4_8b5e_3c3e_8186),
        // -25.0. Unchanged by the ruling — it was inside the old clamp too —
        // and kept as the ordinary negative argument.
        //
        // It is also as negative as this model goes. The ruling's one
        // behavioural change is that limexp no longer floors below -40 at
        // `exp(-40) = 4.2e-18`, and reaching that region here would need an
        // argument under -40, so a temperature under -100 K, which
        // `set_temperature` rejects: temperature must be finite and above
        // zero kelvin, which caps the argument at just over -30. The
        // no-floor behaviour is covered where it is reachable instead, by
        // `generated_value_leaf_inlines_limexp_clamped_regions` in the x64
        // backend, whose `underflowed` case passes -800 straight to the
        // compiled leaf.
        ("negative-argument", 0.125, 50.0, 0x3ff2_2160_45b6_f5cd),
    ];

    for (name, time, temperature, exp_bits) in cases {
        let mut device = native_contract_try_new("EXPLIM1", model.clone(), &[1, 0])
            .expect("exp/limexp assignment model uses native JIT");
        assert!(device.is_using_native());
        device.set_time(time);
        device.set_temperature(temperature);
        device.update_voltages(&[2.0]);

        let expected_gain = f64::from_bits(exp_bits) + limexp((temperature - 300.0) * 0.1);
        let currents = device
            .try_evaluate()
            .expect("native exp/limexp assignment evaluation succeeds");

        observe(&mut device, &artifact);
        assert_eq!(device.variable("gain"), Some(expected_gain), "{name}");
        assert!(
            (currents[0] - (expected_gain * 2.0)).abs() < 1e-12,
            "{name}: currents: {currents:?}"
        );
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_authored_limited_exp_current_and_jacobian() {
    let model = limited_exp_current_model();
    let cases = [
        ("middle", 0.5),
        ("high-linear", 85.0),
        ("low-clamped", -85.0),
    ];

    for (name, voltage) in cases {
        let mut device = native_contract_try_new("LIMEXP1", model.clone(), &[1, 0])
            .expect("recognized limited-exp model uses native JIT");
        assert!(device.is_using_native());
        device.update_voltages(&[voltage]);

        let (expected_current, expected_scale) = if voltage > 80.0 {
            (5.540622384e34 * (1.0 + voltage - 80.0), 5.540622384e34)
        } else if voltage < -80.0 {
            (1.804851387e-35, 0.0)
        } else {
            (voltage.exp(), voltage.exp())
        };
        let currents = device
            .try_evaluate()
            .expect("native limited-exp current evaluation succeeds");
        assert_relative_close(currents[0], expected_current, name, "current");

        let jacobians = device
            .try_compute_jacobian()
            .expect("native limited-exp jacobian evaluation succeeds");
        let expected = [
            (0, 0, expected_scale),
            (0, 1, -expected_scale),
            (0, 2, -expected_scale),
            (0, 3, expected_scale),
        ];
        assert_eq!(
            jacobians.len(),
            expected.len(),
            "{name}: jacobians: {jacobians:?}"
        );
        for (actual, expected) in jacobians.iter().zip(expected) {
            assert_eq!(actual.program_idx, expected.0, "{name}: {jacobians:?}");
            assert_eq!(actual.jacobian_idx, expected.1, "{name}: {jacobians:?}");
            assert_relative_close(actual.value, expected.2, name, "jacobian");
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_transcendental_assignments() {
    let model = transcendental_assignment_model();
    let artifact = canonical_artifact_for_model(&model);
    // Each transcendental uses its exact binary64 argument and a 256-bit
    // MPFR reference rounded to binary64. Add in assignment order with
    // binary64 rounding after each addition, including the first two logs.
    let cases = [
        ("dc-ish", 0.0, 0x401c_c364_b5e4_5d7e),
        ("mid", 0.5, 0x4021_69be_55bb_50c9),
        ("large", 1.0, 0x4022_ff6a_d21f_03aa),
    ];

    for (name, time, gain_bits) in cases {
        let mut device = native_contract_try_new("TRIG1", model.clone(), &[1, 0])
            .expect("transcendental assignment model uses native JIT");
        assert!(device.is_using_native());
        device.set_time(time);
        device.update_voltages(&[1.5]);

        let x = time + 0.25;
        let expected_gain = f64::from_bits(gain_bits);
        let currents = device
            .try_evaluate()
            .expect("native transcendental assignment evaluation succeeds");

        observe(&mut device, &artifact);
        assert_eq!(device.variable("x"), Some(x), "{name}");
        assert_eq!(device.variable("gain"), Some(expected_gain), "{name}");
        assert!(
            (currents[0] - (expected_gain * 1.5)).abs() < 1e-12,
            "{name}: currents: {currents:?}"
        );
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_binary_math_assignments() {
    let model = binary_math_assignment_model();
    let artifact = canonical_artifact_for_model(&model);
    let cases = [("dc-ish", 0.0), ("mid", 0.5), ("large", 1.0)];

    for (name, time) in cases {
        let mut device = native_contract_try_new("BINMATH1", model.clone(), &[1, 0])
            .expect("binary math assignment model uses native JIT");
        assert!(device.is_using_native());
        device.set_time(time);
        device.update_voltages(&[1.5]);

        let x = time + 0.25;
        let expected_gain = (x + 2.0).powf(2.0) + (x + 1.0).powf(3.0) + x.atan2(x + 0.5);
        let currents = device
            .try_evaluate()
            .expect("native binary math assignment evaluation succeeds");

        observe(&mut device, &artifact);
        assert_eq!(device.variable("x"), Some(x), "{name}");
        assert!(
            (device.variable("gain").unwrap() - expected_gain).abs() < 1e-12,
            "{name}: gain={:?}, expected={expected_gain}",
            device.variable("gain")
        );
        assert!(
            (currents[0] - (expected_gain * 1.5)).abs() < 1e-12,
            "{name}: currents: {currents:?}"
        );
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_rounding_and_mod_assignments_without_fallback() {
    let model = rounding_mod_assignment_model();
    let artifact = canonical_artifact_for_model(&model);
    let mut device = native_contract_try_new("RNDMOD1", model, &[1, 0])
        .expect("rounding/mod assignment model uses native JIT");
    assert!(device.is_using_native());
    device.update_voltages(&[5.0]);

    let x: f64 = 5.25;
    let expected_gain = x.floor() + (x / 2.0).ceil() + (x % 2.0);
    let currents = device
        .try_evaluate()
        .expect("native rounding/mod assignment evaluation succeeds");

    observe(&mut device, &artifact);
    assert_eq!(device.variable("x"), Some(x));
    assert_eq!(device.variable("gain"), Some(expected_gain));
    assert!((currents[0] - expected_gain).abs() < 1e-12);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_integer_bit_assignments_without_fallback() {
    let model = integer_bit_assignment_model();
    let artifact = canonical_artifact_for_model(&model);
    let mut device = native_contract_try_new("BITOPS1", model, &[1, 0])
        .expect("integer bit assignment model uses native JIT");
    assert!(device.is_using_native());
    device.update_voltages(&[4.0]);

    let x = 13_i32;
    let logical_right = ((-x) as u32 >> 1) as i32;
    let expected_gain = f64::from(logical_right - (x << 1) - (x & 6) - (x | 3) - (x ^ 5));
    let currents = device
        .try_evaluate()
        .expect("native integer bit assignment evaluation succeeds");

    observe(&mut device, &artifact);
    assert_eq!(device.variable("x"), Some(f64::from(x)));
    assert_eq!(device.variable("gain"), Some(expected_gain));
    assert!((currents[0] - expected_gain).abs() < 1e-12);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_table_model_lookup_and_derivative_without_fallback() {
    let model = table_model_assignment_model();
    let artifact = canonical_artifact_for_model(&model);
    let mut device = native_contract_try_new("TABLE1", model, &[1, 0])
        .expect("table model assignment uses native JIT");
    assert!(device.is_using_native());
    device.update_voltages(&[1.5]);

    let currents = device
        .try_evaluate()
        .expect("native table model evaluation succeeds");

    observe(&mut device, &artifact);
    assert_eq!(device.variable("x"), Some(1.5));
    assert_eq!(device.variable("gain"), Some(5.0));
    assert_eq!(currents.len(), 1);
    assert!((currents[0] - 5.0).abs() < 1e-12, "currents: {currents:?}");

    let jacobians = device
        .try_compute_jacobian()
        .expect("native table model jacobian succeeds");
    let jacobian_order = jacobians
        .iter()
        .map(|entry| (entry.program_idx, entry.jacobian_idx, entry.value))
        .collect::<Vec<_>>();
    let expected = [(0, 0, 6.0), (0, 1, -6.0), (0, 2, -6.0), (0, 3, 6.0)];
    assert_eq!(
        jacobian_order.len(),
        expected.len(),
        "jacobians: {jacobians:?}"
    );
    for (actual, expected) in jacobian_order.iter().zip(expected) {
        assert_eq!(actual.0, expected.0, "jacobians: {jacobians:?}");
        assert_eq!(actual.1, expected.1, "jacobians: {jacobians:?}");
        assert!(
            (actual.2 - expected.2).abs() < 1e-12,
            "jacobians: {jacobians:?}"
        );
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_limit_assignments_without_fallback() {
    let model = limit_assignment_model();
    let artifact = canonical_artifact_for_model(&model);
    let mut device = native_contract_try_new("LIM1", model, &[1, 0])
        .expect("limit assignment model uses native JIT");
    assert!(device.is_using_native());

    device.update_voltages(&[0.0]);
    let currents = device
        .try_evaluate()
        .expect("native first limit evaluation succeeds");
    observe(&mut device, &artifact);
    assert_eq!(device.variable("x"), Some(0.0));
    assert_eq!(device.variable("explicit_limit"), Some(0.0));
    assert_eq!(device.variable("default_limit"), Some(0.0));
    assert_eq!(currents[0].to_bits(), 0.0_f64.to_bits());

    device.update_voltages(&[10.0]);
    let currents = device
        .try_evaluate()
        .expect("native initialized upward limit evaluation succeeds");
    observe(&mut device, &artifact);
    assert_eq!(device.variable("x"), Some(10.0));
    assert_eq!(device.variable("explicit_limit"), Some(0.5));
    assert_eq!(device.variable("default_limit"), Some(0.7));
    assert!((currents[0] - 1.2).abs() < 1e-12, "currents: {currents:?}");

    let currents = device
        .try_evaluate()
        .expect("native repeated limit evaluation succeeds");
    observe(&mut device, &artifact);
    assert_eq!(device.variable("explicit_limit"), Some(1.0));
    assert_eq!(device.variable("default_limit"), Some(1.4));
    assert!((currents[0] - 2.4).abs() < 1e-12, "currents: {currents:?}");

    device.update_voltages(&[-10.0]);
    let currents = device
        .try_evaluate()
        .expect("native downward limit evaluation succeeds");
    observe(&mut device, &artifact);
    assert_eq!(device.variable("explicit_limit"), Some(0.5));
    assert!(
        (device.variable("default_limit").unwrap() - 0.7).abs() < 1e-12,
        "default_limit={:?}",
        device.variable("default_limit")
    );
    assert!((currents[0] - 1.2).abs() < 1e-12, "currents: {currents:?}");
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_param_given_and_port_connected_reads() {
    let model = flag_context_model();
    let artifact = canonical_artifact_for_model(&model);

    let mut omitted = native_contract_try_new("FLG1", model.clone(), &[1, 0])
        .expect("flag model uses native JIT");
    omitted.update_voltages(&[2.0]);
    assert_eq!(omitted.try_evaluate().unwrap()[0], 0.0);
    observe(&mut omitted, &artifact);
    assert_eq!(omitted.variable("gain"), Some(0.0));

    let mut param_only = native_contract_try_new("FLG2", model.clone(), &[1, 0])
        .expect("flag model uses native JIT");
    assert!(param_only.set_parameter("rknob", 2.0));
    param_only.update_voltages(&[2.0]);
    let currents = param_only.try_evaluate().unwrap();
    assert!((currents[0] - 4.0).abs() < 1e-12, "currents: {currents:?}");
    observe(&mut param_only, &artifact);
    assert_eq!(param_only.variable("gain"), Some(2.0));

    let mut port_only = native_contract_try_new("FLG3", model.clone(), &[1, 0, 0])
        .expect("flag model uses native JIT");
    port_only.update_voltages(&[2.0]);
    let currents = port_only.try_evaluate().unwrap();
    assert!((currents[0] - 6.0).abs() < 1e-12, "currents: {currents:?}");
    observe(&mut port_only, &artifact);
    assert_eq!(port_only.variable("gain"), Some(3.0));

    let mut connected =
        native_contract_try_new("FLG4", model, &[1, 0, 0]).expect("flag model uses native JIT");
    assert!(connected.set_parameter("rknob", 2.0));
    connected.update_voltages(&[2.0]);

    let currents = connected.try_evaluate().unwrap();
    assert!((currents[0] - 10.0).abs() < 1e-12, "currents: {currents:?}");
    observe(&mut connected, &artifact);
    assert_eq!(connected.variable("gain"), Some(5.0));
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_evaluates_internal_node_voltage_contributions() {
    let model = internal_node_divider_model();
    assert_eq!(model.internal_nodes, 1);
    assert_eq!(model.stamp_programs.len(), 2);

    let mut device =
        native_contract_try_new("DIV1", model, &[1, 0]).expect("divider uses native JIT");
    assert!(device.is_using_native());
    device.set_internal_node_indices(&[2]);
    device.update_all_voltages(&[2.0, 0.5]);

    let currents = device
        .try_evaluate()
        .expect("native internal-node evaluation succeeds");

    assert!((currents[0] - 1.5).abs() < 1e-12, "currents: {currents:?}");
    assert!((currents[1] - 0.5).abs() < 1e-12, "currents: {currents:?}");
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_internal_node_current_probe_alias_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_internal_current_probe_alias(p, n);
    inout p, n;
    electrical p, n;
    electrical mid;
    analog begin
        I(p, mid) <+ V(p, mid);
        I(n) <+ I(p, mid) * 0.25;
    end
endmodule
"#;
    let model = compile(source);
    assert_eq!(model.internal_nodes, 2);
    assert_eq!(model.stamp_programs.len(), 4);

    let mut device =
        native_contract_try_new("ICPA1", model, &[1, 0]).expect("current probe alias uses native");
    assert!(device.is_using_native());
    device.set_internal_node_indices(&[2, 3]);
    device.update_all_voltages(&[2.0, 0.5, -1.5]);

    let currents = device
        .try_evaluate()
        .expect("native internal-node current probe alias evaluates");

    assert_eq!(currents, [1.5, 0.375, -1.5, -1.5]);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_stamps_internal_node_current_probe_alias_jacobian_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_internal_current_probe_alias_jacobian(p, n);
    inout p, n;
    electrical p, n;
    electrical mid;
    analog begin
        I(p, mid) <+ V(p, mid);
        I(p) <+ I(p, mid) * V(p);
    end
endmodule
"#;
    let model = compile(source);
    assert_eq!(model.internal_nodes, 2);
    assert_eq!(model.stamp_programs.len(), 4);

    let mut device =
        native_contract_try_new("ICPJ1", model, &[1, 0]).expect("jacobian alias uses native");
    assert!(device.is_using_native());
    device.set_internal_node_indices(&[2, 3]);

    let (matrix, rhs) = stamp_device(&mut device, &[2.0, 0.5, -1.5]);
    let entry = |row, col| matrix.get(&(row, col)).copied().unwrap_or_default();
    // Eliminate the private current unknown to recover the physical Jacobian.
    // d[(Vp - Vm) * (1 + Vp)]/dVp = 4.5 at Vp=2, Vm=0.5.
    for (row, col, expected) in [(0, 0, 4.5), (0, 1, -3.0), (1, 0, -1.0), (1, 1, 1.0)] {
        let reduced = entry(row, col) - entry(row, 2) * entry(2, col) / entry(2, 2);
        assert!((reduced - expected).abs() < 1e-12, "matrix: {matrix:?}");
    }
    assert_eq!(entry(0, 2), -3.0);
    assert_eq!(entry(1, 2), 1.0);
    assert_eq!(entry(2, 2), 1.0);
    assert!(
        (rhs.get(&0).copied().unwrap_or_default() - 3.0).abs() < 1e-12,
        "rhs: {rhs:?}"
    );
    assert!(
        rhs.iter()
            .filter(|(row, _)| **row != 0)
            .all(|(_, value)| value.abs() < 1e-12)
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_stamps_internal_node_jacobians() {
    let model = internal_node_divider_model();
    let mut device =
        native_contract_try_new("DIV2", model, &[1, 0]).expect("divider uses native JIT");
    device.set_internal_node_indices(&[2]);

    let (matrix, rhs) = stamp_device(&mut device, &[2.0, 0.5]);

    assert!((matrix.get(&(0, 0)).copied().unwrap_or_default() - 1.0).abs() < 1e-12);
    assert!((matrix.get(&(0, 1)).copied().unwrap_or_default() + 1.0).abs() < 1e-12);
    assert!((matrix.get(&(1, 0)).copied().unwrap_or_default() + 1.0).abs() < 1e-12);
    assert!((matrix.get(&(1, 1)).copied().unwrap_or_default() - 2.0).abs() < 1e-12);
    assert!(
        rhs.values().map(|value| value.abs()).sum::<f64>() < 1e-12,
        "rhs: {rhs:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_runtime_loop_assignments_without_fallback() {
    let model = runtime_loop_model();
    assert!(
        model
            .assignment_steps
            .iter()
            .any(|step| matches!(step, rspice_veriloga::codegen::AssignmentStep::Loop { .. })),
        "fixture must contain a runtime assignment loop"
    );

    let mut default_segments = native_contract_try_new("LOOP1", model.clone(), &[1, 0])
        .expect("runtime loop model uses native JIT");
    assert!(default_segments.is_using_native());
    default_segments.update_voltages(&[3.0]);
    let currents = default_segments
        .try_evaluate()
        .expect("native runtime loop evaluates default segment count");
    assert!(
        (currents[0] - 6.0).abs() < 1.0e-12,
        "currents: {currents:?}"
    );

    let mut four_segments = native_contract_try_new("LOOP2", model, &[1, 0])
        .expect("runtime loop model uses native JIT");
    assert!(four_segments.set_parameter("nseg", 4.0));
    four_segments
        .try_resolve_parameter_defaults()
        .expect("runtime loop parameter refresh succeeds");
    four_segments.update_voltages(&[3.0]);
    let currents = four_segments
        .try_evaluate()
        .expect("native runtime loop evaluates updated segment count");
    assert!(
        (currents[0] - 12.0).abs() < 1.0e-12,
        "currents: {currents:?}"
    );
}

/// The device-level pin of the block program's back-edge abort poll.
///
/// `i` is read by no entry of a CFG plan — the residual reads a prelude slot —
/// so the assignment pass does not compute it, and the only loop in this
/// module's image is the block program's. The poll under test is therefore the
/// one `emit_terminator` puts on a back edge, and this is the only place it is
/// exercised through a device rather than through a hand-built program.
/// With `native-bytecode-contract-tests`, the helper deliberately constructs the
/// postfix planner instead; that configuration pins its assignment-loop poll.
#[cfg(target_arch = "x86_64")]
#[test]
fn native_runtime_endless_loop_stops_on_the_run_abort() {
    let model = runtime_loop_limit_model();
    assert!(
        model
            .assignment_steps
            .iter()
            .any(|step| matches!(step, rspice_veriloga::codegen::AssignmentStep::Loop { .. })),
        "fixture must contain a runtime assignment loop"
    );

    let mut device =
        native_contract_try_new("LOOPLIMIT1", model, &[1, 0]).expect("loop model uses native JIT");
    assert_eq!(
        device.native_plan_stats().assignment_entry_points,
        usize::from(cfg!(feature = "native-bytecode-contract-tests")),
        "the CFG route must exercise its block-program guard; the explicit bytecode-contract \
         route must exercise its single assignment-step loop"
    );
    device.update_voltages(&[1.0]);
    let err = rspice_veriloga_runtime::loop_abort::with_hook(&|| true, || device.try_evaluate())
        .expect_err("an endless native loop must stop on the abort hook");

    assert!(
        matches!(err, rspice_veriloga::vm::VmError::Aborted),
        "the stop must arrive as its own error, got: {err}"
    );
}

/// The other half of that pin: the polled loop must still *exit* on its own.
///
/// A poll that stopped a loop it should have let finish would pass the abort
/// test above and break every module that iterates. These conditions are the
/// exact-zero cases — `-0.0`, `+0.0` and `NaN` — and like the abort test they
/// now run in the block program the CFG prelude lowers rather than in an
/// assignment-step loop, because nothing an entry reads keeps the assignment
/// pass's copy alive.
/// The bytecode-contract configuration separately pins its assignment-loop
/// condition using the same voltage and diagnostic assertions.
#[cfg(target_arch = "x86_64")]
#[test]
fn native_runtime_loop_condition_uses_exact_zero_truthiness() {
    let model = runtime_loop_truthiness_model();
    assert!(
        model
            .assignment_steps
            .iter()
            .any(|step| matches!(step, rspice_veriloga::codegen::AssignmentStep::Loop { .. })),
        "fixture must contain a runtime assignment loop"
    );

    let mut negative_zero = native_contract_try_new("LOOPTRUTH1", model.clone(), &[1, 0])
        .expect("loop truthiness model uses native JIT");
    assert!(negative_zero.is_using_native());
    assert_eq!(
        negative_zero.native_plan_stats().assignment_entry_points,
        usize::from(cfg!(feature = "native-bytecode-contract-tests")),
        "the loop condition must run in the block program on the CFG route, and in the \
         assignment pass only on the explicit bytecode-contract route"
    );
    negative_zero.update_voltages(&[1.0]);
    let currents = negative_zero
        .try_evaluate()
        .expect("native loop exits on -0.0 condition");
    assert_eq!(currents[0].to_bits(), 0.0_f64.to_bits());

    let mut positive_zero = native_contract_try_new("LOOPTRUTH2", model.clone(), &[1, 0])
        .expect("loop truthiness model uses native JIT");
    assert!(positive_zero.set_parameter("gate", 0.0));
    positive_zero
        .try_resolve_parameter_defaults()
        .expect("loop truthiness parameter refresh succeeds");
    positive_zero.update_voltages(&[1.0]);
    let currents = positive_zero
        .try_evaluate()
        .expect("native loop exits on +0.0 condition");
    assert_eq!(currents[0].to_bits(), 0.0_f64.to_bits());

    let nan_model = compile(
        r#"
`include "disciplines.vams"
module loop_nan_truth_native(p, n);
    inout p, n;
    electrical p, n;
    integer i;
    analog begin
        i = 0;
        while (sqrt(V(p, n) - 2.0))
            i = i + 1;
        I(p, n) <+ i * V(p, n);
    end
endmodule
"#,
    );
    let mut nan = native_contract_try_new("LOOPTRUTH3", nan_model, &[1, 0])
        .expect("loop truthiness model uses native JIT");
    nan.update_voltages(&[1.0]);
    let err = rspice_veriloga_runtime::loop_abort::with_hook(&|| true, || nan.try_evaluate())
        .expect_err("a NaN loop condition must stay active until the abort hook stops it");

    assert!(
        matches!(err, rspice_veriloga::vm::VmError::Aborted),
        "the stop must arrive as its own error, got: {err}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_indexed_assignments_without_fallback() {
    let model = indexed_assignment_model();
    assert!(
        model.assignment_steps.iter().any(|step| matches!(
            step,
            rspice_veriloga::codegen::AssignmentStep::AssignIndexed { .. }
        )),
        "fixture must contain an indexed assignment"
    );

    let mut first = native_contract_try_new("IDXASSIGN1", model.clone(), &[1, 0])
        .expect("indexed assignment model uses native JIT");
    assert!(first.is_using_native());
    first.update_voltages(&[1.0]);
    let currents = first
        .try_evaluate()
        .expect("native indexed assignment to first element succeeds");
    assert!(
        (currents[0] - 35.0).abs() < 1.0e-12,
        "currents: {currents:?}"
    );

    let mut second = native_contract_try_new("IDXASSIGN2", model.clone(), &[1, 0])
        .expect("indexed assignment model uses native JIT");
    assert!(second.set_parameter("idx", 2.0));
    second.update_voltages(&[1.0]);
    let currents = second
        .try_evaluate()
        .expect("native indexed assignment to second element succeeds");
    assert!(
        (currents[0] - 51.0).abs() < 1.0e-12,
        "currents: {currents:?}"
    );

    let mut out_of_range = native_contract_try_new("IDXASSIGN3", model, &[1, 0])
        .expect("indexed assignment model uses native JIT");
    assert!(out_of_range.set_parameter("idx", 3.0));
    out_of_range.update_voltages(&[1.0]);
    let err = out_of_range
        .try_evaluate()
        .expect_err("indexed assignment outside bounds must hard-fail");
    let msg = err.to_string();
    assert_native_hard_fail_message(&msg);
    assert!(
        msg.contains("array index 3 outside declared bounds [1:2]"),
        "error must preserve indexed assignment bounds diagnostic, got: {msg}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_static_conditions_without_fallback() {
    let model = static_condition_model();
    assert!(
        model
            .stamp_programs
            .iter()
            .any(|program| program.static_condition.is_some()),
        "fixture must contain a static condition program"
    );
    assert!(
        !model.assignment_steps.is_empty(),
        "fixture must route the condition through native assignment state"
    );

    let mut enabled = native_contract_try_new("STATIC1", model.clone(), &[1, 0])
        .expect("static-condition model uses native JIT");
    assert!(enabled.is_using_native());
    enabled.update_voltages(&[2.0]);
    let currents = enabled
        .try_evaluate()
        .expect("native static condition evaluates enabled stamp");
    assert!(
        (currents[0] - 4.0).abs() < 1.0e-12,
        "currents: {currents:?}"
    );
    let (matrix, rhs) = stamp_device(&mut enabled, &[2.0]);
    assert!(
        (matrix.get(&(0, 0)).copied().unwrap_or_default() - 2.0).abs() < 1.0e-12,
        "matrix: {matrix:?}"
    );
    assert!(
        rhs.values().map(|value| value.abs()).sum::<f64>() < 1.0e-12,
        "rhs: {rhs:?}"
    );

    let mut disabled = native_contract_try_new("STATIC2", model, &[1, 0])
        .expect("static-condition model uses native JIT");
    assert!(disabled.set_parameter("enabled", 0.0));
    disabled
        .try_resolve_parameter_defaults()
        .expect("native static condition refreshes after parameter update");
    disabled.update_voltages(&[2.0]);
    let currents = disabled
        .try_evaluate()
        .expect("native static condition skips disabled stamp");
    assert!(
        currents[0].abs() < 1.0e-12,
        "disabled currents: {currents:?}"
    );
    let (matrix, rhs) = stamp_device(&mut disabled, &[2.0]);
    assert!(matrix.is_empty(), "disabled matrix: {matrix:?}");
    assert!(rhs.is_empty(), "disabled rhs: {rhs:?}");
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_try_set_temperature_reports_static_refresh_errors_without_panic() {
    let model = compile(
        r#"
`include "disciplines.vams"
module native_temperature_static_refresh_error(p, n);
    inout p, n;
    electrical p, n;
    real w[1:2];
    integer idx;
    real guard;
    analog begin
        idx = ($temperature > 305.0) ? 3 : 1;
        w[1] = 1.0;
        w[2] = 2.0;
        guard = w[idx];
        if (guard > 0.5)
            I(p, n) <+ V(p, n) * 1.0e-3;
    end
endmodule
"#,
    );
    assert!(
        model
            .stamp_programs
            .iter()
            .any(|program| program.static_condition.is_some()),
        "fixture must contain a static condition program"
    );

    let mut device =
        native_contract_try_new("TEMPSTATIC1", model, &[1, 0]).expect("model uses native JIT");
    assert!(device.is_using_native());
    device
        .try_set_temperature(300.0)
        .expect("in-range temperature refresh succeeds");

    let err = device
        .try_set_temperature(310.0)
        .expect_err("checked temperature setter must report native refresh errors");
    let msg = err.to_string();
    assert_native_hard_fail_message(&msg);
    assert!(
        msg.contains("array index 3 outside declared bounds [1:2]"),
        "error must preserve native array bounds diagnostic, got: {msg}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_static_conditions_control_potential_branch_activation() {
    let model = static_condition_branch_model();
    assert!(
        model
            .stamp_programs
            .iter()
            .any(|program| program.static_condition.is_some()),
        "fixture must contain a static condition program"
    );
    assert_eq!(
        model.branch_sources.len(),
        1,
        "fixture must allocate one branch-current unknown"
    );

    let mut disabled = native_contract_try_new("STATICBR1", model.clone(), &[1, 2])
        .expect("static branch model uses native JIT");
    disabled.set_branch_current_indices(&[3]);
    let (matrix, rhs) = stamp_device(&mut disabled, &[1.0, 0.0, 0.0]);
    assert!(
        (matrix.get(&(2, 2)).copied().unwrap_or_default() - 1.0).abs() < 1.0e-12,
        "disabled matrix: {matrix:?}"
    );
    assert!(
        !matrix.contains_key(&(0, 2)),
        "disabled branch must stay open: {matrix:?}"
    );
    assert!(rhs.is_empty(), "disabled rhs: {rhs:?}");

    let mut enabled = native_contract_try_new("STATICBR2", model, &[1, 2])
        .expect("static branch model uses native JIT");
    enabled.set_branch_current_indices(&[3]);
    assert!(enabled.set_parameter("shorted", 1.0));
    enabled
        .try_resolve_parameter_defaults()
        .expect("native static branch refreshes after parameter update");
    let (matrix, rhs) = stamp_device(&mut enabled, &[1.0, 0.0, 0.0]);
    assert!(
        (matrix.get(&(0, 2)).copied().unwrap_or_default() - 1.0).abs() < 1.0e-12,
        "enabled matrix: {matrix:?}"
    );
    assert!(
        (matrix.get(&(2, 0)).copied().unwrap_or_default() - 1.0).abs() < 1.0e-12,
        "enabled matrix: {matrix:?}"
    );
    assert!(
        rhs.values().map(|value| value.abs()).sum::<f64>() < 1.0e-12,
        "enabled rhs: {rhs:?}"
    );
}

#[cfg(all(target_arch = "x86_64", feature = "native-bytecode-contract-tests"))]
#[test]
fn native_static_condition_rejects_dynamic_guard_bytecode_without_fallback() {
    let mut model = static_condition_model();
    for program in &mut model.stamp_programs {
        if let Some(static_condition) = program.static_condition.as_mut() {
            static_condition.instructions = vec![Instruction::PushVoltage(0, 1)];
        }
    }

    let err = compile_native(&model).expect_err("dynamic static-condition bytecode must hard-fail");
    let msg = err.to_string();

    assert_native_hard_fail_message(&msg);
    assert!(
        msg.contains("StaticCondition"),
        "error must identify static-condition entry, got: {msg}"
    );
    assert!(
        msg.contains("PushVoltage"),
        "error must identify rejected dynamic op, got: {msg}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_static_conditions_refresh_after_mfactor_update() {
    let model = static_condition_mfactor_branch_model();
    assert!(
        model
            .stamp_programs
            .iter()
            .any(|program| program.static_condition.is_some()),
        "fixture must contain a static condition program"
    );

    let mut device = native_contract_try_new("STATICM1", model, &[1, 2])
        .expect("mfactor static branch model uses native JIT");
    device.set_branch_current_indices(&[3]);
    let (matrix, _) = stamp_device(&mut device, &[1.0, 0.0, 0.0]);
    assert!(
        !matrix.contains_key(&(0, 2)),
        "default mfactor should leave branch open: {matrix:?}"
    );

    device.set_multiplicity(2.0);
    let (matrix, rhs) = stamp_device(&mut device, &[1.0, 0.0, 0.0]);
    assert!(
        (matrix.get(&(0, 2)).copied().unwrap_or_default() - 2.0).abs() < 1.0e-12,
        "mfactor-updated branch must activate and scale KCL coupling: {matrix:?}"
    );
    assert!(
        (matrix.get(&(2, 0)).copied().unwrap_or_default() - 1.0).abs() < 1.0e-12,
        "mfactor-updated branch row must activate: {matrix:?}"
    );
    assert!(
        rhs.values().map(|value| value.abs()).sum::<f64>() < 1.0e-12,
        "rhs: {rhs:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_dynamic_array_reads_without_fallback() {
    let model = dynamic_array_read_model();
    assert!(
        model
            .assignment_steps
            .iter()
            .all(|step| matches!(step, rspice_veriloga::codegen::AssignmentStep::Assign(_))),
        "fixture must use direct assignments only"
    );
    assert!(
        model.stamp_programs.iter().any(|program| {
            program
                .value_program
                .instructions
                .iter()
                .any(|instruction| {
                    matches!(
                        instruction,
                        rspice_veriloga::codegen::Instruction::PushVariableDyn { .. }
                    )
                })
        }),
        "fixture must contain a dynamic array read in a stamp expression"
    );

    let mut default_sel = native_contract_try_new("DYNARR1", model.clone(), &[1, 0])
        .expect("dynamic array read model uses native JIT");
    assert!(default_sel.is_using_native());
    default_sel.update_voltages(&[2.0]);
    let currents = default_sel
        .try_evaluate()
        .expect("native dynamic array read succeeds");
    assert!(
        (currents[0] - 8.0).abs() < 1.0e-12,
        "currents: {currents:?}"
    );

    let mut third = native_contract_try_new("DYNARR2", model.clone(), &[1, 0])
        .expect("dynamic array read model uses native JIT");
    assert!(third.set_parameter("sel", 3.0));
    third.update_voltages(&[2.0]);
    let currents = third
        .try_evaluate()
        .expect("native dynamic array read with rounded index succeeds");
    assert!(
        (currents[0] - 16.0).abs() < 1.0e-12,
        "currents: {currents:?}"
    );

    let mut out_of_range = native_contract_try_new("DYNARR3", model, &[1, 0])
        .expect("dynamic array read model uses native JIT");
    assert!(out_of_range.set_parameter("sel", 4.0));
    out_of_range.update_voltages(&[2.0]);
    let err = out_of_range
        .try_evaluate()
        .expect_err("dynamic array index outside bounds must hard-fail");
    let msg = err.to_string();
    assert_native_hard_fail_message(&msg);
    assert!(
        msg.contains("array index 4 outside declared bounds [1:3]"),
        "error must preserve array bounds diagnostic, got: {msg}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_large_signal_noise_terms_as_zero_without_fallback() {
    let model = noise_model();
    assert!(
        model.noise_sources.len() >= 2,
        "fixture must contain compiled white and flicker noise sources"
    );

    let mut device =
        native_contract_try_new("NOISE1", model, &[1, 0]).expect("noise model uses native JIT");
    assert!(device.is_using_native());
    device.update_voltages(&[4.0]);

    let currents = device
        .try_evaluate()
        .expect("native large-signal noise evaluation succeeds");
    assert_eq!(currents.len(), 1);
    assert!(
        (currents[0] - 4.0e-3).abs() < 1e-15,
        "currents: {currents:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_large_signal_noise_terms_as_zero_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_noisy(p, n);
    inout p, n;
    electrical p, n;
    analog begin
        I(p, n) <+ V(p, n) * 1.0e-3
                 + white_noise(1.0e-18, "thermal")
                 + flicker_noise(2.0e-18, 1.0, "flicker");
    end
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    assert!(
        model.noise_sources.len() >= 2,
        "fixture must contain compiled white and flicker noise sources"
    );
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");

    let mut device =
        VerilogADevice::try_new_with_canonical_ir("NOCANON1", model, &artifact, &[1, 0])
            .expect("noise model uses canonical native JIT path");
    assert!(device.is_using_native());
    device.update_voltages(&[4.0]);

    let currents = device
        .try_evaluate()
        .expect("canonical native large-signal noise evaluation succeeds");
    assert_eq!(currents.len(), 1);
    assert!(
        (currents[0] - 4.0e-3).abs() < 1e-15,
        "currents: {currents:?}"
    );
}

#[test]
fn native_noise_analysis_evaluates_noise_sources_without_fallback() {
    let model = noise_model();
    assert!(
        model.noise_sources.len() >= 2,
        "fixture must contain compiled white and flicker noise sources"
    );

    let mut device =
        native_contract_try_new("NOISE2", model, &[1, 0]).expect("noise model uses native JIT");
    assert_eq!(device.native_plan_stats().noise_source_entry_points, 3);
    let mut sources = device
        .try_noise_sources(&[4.0])
        .expect("native noise PSD evaluation succeeds");
    sources.sort_by(|left, right| left.name.cmp(&right.name));

    assert_eq!(
        sources
            .iter()
            .map(|source| source.name.as_str())
            .collect::<Vec<_>>(),
        ["flicker", "thermal"]
    );
    assert_eq!(sources[0].node_pos, 1);
    assert_eq!(sources[0].node_neg, 0);
    assert_eq!(sources[0].psd.to_bits(), 2.0e-18_f64.to_bits());
    assert_eq!(sources[0].exponent, Some(1.0));
    assert!(sources[0].table.is_none());

    assert_eq!(sources[1].node_pos, 1);
    assert_eq!(sources[1].node_neg, 0);
    assert_eq!(sources[1].psd.to_bits(), 1.0e-18_f64.to_bits());
    assert_eq!(sources[1].exponent, None);
    assert!(sources[1].table.is_none());
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_canonical_noise_analysis_preserves_table_metadata_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_noise_table_metadata(p, n);
    inout p, n;
    electrical p, n;
    parameter real s = 1.0e-18;
    parameter real ex = 2.0;
    analog begin
        I(p, n) <+ flicker_noise(s, ex, "fl");
        I(p, n) <+ noise_table('{10.0, 4.0e-18, 1.0, 2.0e-18}, "tbl");
        I(p, n) <+ noise_table_log('{10.0, 4.0e-18, 1.0, 2.0e-18}, "tbl_log");
    end
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    assert_eq!(model.noise_sources.len(), 3);
    assert!(
        model
            .noise_sources
            .iter()
            .any(|source| source.table.is_some()),
        "fixture must contain table-backed noise metadata"
    );
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");

    let mut device =
        VerilogADevice::try_new_with_canonical_ir("NOISETBL1", model, &artifact, &[1, 0])
            .expect("noise-table model uses canonical native JIT path");
    assert!(device.is_using_native());
    assert_eq!(device.native_plan_stats().noise_source_entry_points, 4);
    device.set_analysis_type(3);

    let mut sources = device
        .try_noise_sources(&[0.0])
        .expect("native table noise metadata evaluation succeeds");
    sources.sort_by(|left, right| left.name.cmp(&right.name));

    assert_eq!(
        sources
            .iter()
            .map(|source| source.name.as_str())
            .collect::<Vec<_>>(),
        ["fl", "tbl", "tbl_log"]
    );
    assert!((sources[0].psd - 1.0e-18).abs() < 1.0e-30);
    assert_eq!(sources[0].exponent, Some(2.0));
    assert!(sources[0].table.is_none());

    assert_eq!(sources[1].psd, 1.0);
    assert_eq!(sources[1].exponent, None);
    assert_eq!(
        sources[1]
            .table
            .as_ref()
            .map(|(points, _)| points.as_slice()),
        Some([(1.0, 2.0e-18), (10.0, 4.0e-18)].as_slice())
    );
    assert_eq!(
        sources[1]
            .table
            .as_ref()
            .map(|(points, log)| (points.len(), *log)),
        Some((2, false))
    );

    assert_eq!(sources[2].psd, 1.0);
    assert_eq!(sources[2].exponent, None);
    assert_eq!(
        sources[2]
            .table
            .as_ref()
            .map(|(points, _)| points.as_slice()),
        Some([(1.0, 2.0e-18), (10.0, 4.0e-18)].as_slice())
    );
    assert_eq!(
        sources[2]
            .table
            .as_ref()
            .map(|(points, log)| (points.len(), *log)),
        Some((2, true))
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_noise_analysis_evaluates_current_probe_psd_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_noise_current_probe(p, n);
    inout p, n;
    electrical p, n;
    analog begin
        I(p, n) <+ V(p, n) * 2.0e-3
            + white_noise(abs(I(p, n)) * 4.0, "shot");
    end
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    assert_eq!(model.noise_sources.len(), 1);
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");

    let mut device =
        VerilogADevice::try_new_with_canonical_ir("NOISECP1", model, &artifact, &[1, 0])
            .expect("canonical current-probe noise model uses native JIT");
    assert!(device.is_using_native());
    device.set_internal_node_indices(&[2]);
    device.set_analysis_type(3);

    let sources = device
        .try_noise_sources(&[3.0, -0.006])
        .expect("native current-probe noise evaluation succeeds");
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].name, "shot");
    assert!((sources[0].psd - 2.4e-2).abs() < 1.0e-15);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_noise_analysis_evaluates_named_branch_current_probe_psd_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_noise_named_current_probe(p, n);
    inout p, n;
    electrical p, n, sense_node;
    branch (sense_node) sense;
    analog begin
        I(sense) <+ V(p, n) * 2.0e-3;
        I(p, n) <+ white_noise(abs(I(sense)) * 4.0, "shot");
    end
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    assert_eq!(model.internal_nodes, 2);
    assert_eq!(model.noise_sources.len(), 1);
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");

    let mut device =
        VerilogADevice::try_new_with_canonical_ir("NOISENAMEDCP1", model, &artifact, &[1, 0])
            .expect("canonical named-branch current-probe noise model uses native JIT");
    assert!(device.is_using_native());
    device.set_internal_node_indices(&[2, 3]);
    device.set_analysis_type(3);

    let sources = device
        .try_noise_sources(&[3.0, 0.0, 0.006])
        .expect("native named-branch current-probe noise evaluation succeeds");
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].name, "shot");
    assert!((sources[0].psd - 2.4e-2).abs() < 1.0e-15);
}

#[cfg(all(target_arch = "x86_64", feature = "native-bytecode-contract-tests"))]
#[test]
fn native_compile_publishes_reactive_jacobian_entry_points_without_fallback() {
    let model = reactive_model();
    assert!(
        model
            .stamp_programs
            .iter()
            .any(|stamp| !stamp.reactive_jacobians.is_empty()),
        "fixture must contain compiled reactive Jacobians"
    );

    let native = compile_native(&model).expect("native JIT must compile ddt reactive coverage");

    assert!(
        native.plan_stats().reactive_jacobian_entry_points > 0,
        "reactive Jacobian entry points must be published"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_stamps_reactive_ddt_capacitance_without_fallback() {
    let model = reactive_model();
    let mut device =
        native_contract_try_new("C1", model, &[1, 0]).expect("capacitor model uses native JIT");
    assert!(device.is_using_native());

    let matrix = stamp_reactive_device(&mut device, &[2.0]);

    assert!(
        (matrix.get(&(0, 0)).copied().unwrap_or_default() - 1.0e-12).abs() < 1e-24,
        "matrix: {matrix:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_idt_current_and_jacobian_without_fallback() {
    let model = idt_current_model();
    let mut device =
        native_contract_try_new("IDT1", model, &[1, 0]).expect("idt model uses native JIT");
    assert!(device.is_using_native());

    device.update_voltages(&[2.0]);
    assert_eq!(
        device
            .try_evaluate()
            .expect("native idt DC evaluation succeeds")[0]
            .to_bits(),
        0.5_f64.to_bits()
    );
    device.advance_state();

    device.set_analysis_type(2);
    device.set_timestep(0.25);
    device.update_voltages(&[2.0]);
    assert_eq!(
        device
            .try_evaluate()
            .expect("native idt transient evaluation succeeds")[0]
            .to_bits(),
        1.0_f64.to_bits()
    );

    let (matrix, rhs) = stamp_device(&mut device, &[2.0]);
    assert!(
        (matrix.get(&(0, 0)).copied().unwrap_or_default() - 0.25).abs() < 1e-15,
        "matrix: {matrix:?}"
    );
    assert!(
        (rhs.get(&0).copied().unwrap_or_default() + 0.5).abs() < 1e-15,
        "rhs: {rhs:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_idtmod_current_without_fallback() {
    let model = idtmod_current_model();
    let mut device =
        native_contract_try_new("IMOD1", model, &[1, 0]).expect("idtmod model uses native JIT");
    assert!(device.is_using_native());

    device.update_voltages(&[0.0]);
    assert_eq!(
        device
            .try_evaluate()
            .expect("native idtmod DC evaluation succeeds")[0]
            .to_bits(),
        0.0_f64.to_bits()
    );
    device.advance_state();

    device.set_analysis_type(2);
    device.set_timestep(0.25);
    let mut phases = Vec::new();
    for _ in 0..6 {
        device.update_voltages(&[0.0]);
        phases.push(
            device
                .try_evaluate()
                .expect("native idtmod transient evaluation succeeds")[0],
        );
        device.advance_state();
    }

    let expected = [0.25, 0.5, 0.75, 0.0, 0.25, 0.5];
    assert_eq!(phases.len(), expected.len());
    for (index, (got, want)) in phases.iter().zip(expected).enumerate() {
        assert!(
            (got - want).abs() < 1.0e-12,
            "phase {index}: got {got}, want {want}, all {phases:?}"
        );
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_laplace_current_without_fallback() {
    let model = laplace_current_model();
    assert_eq!(
        model.laplace_filters.len(),
        1,
        "fixture must contain one compiled Laplace filter"
    );

    let mut device =
        native_contract_try_new("LAP1", model, &[1, 0]).expect("laplace model uses native JIT");
    assert!(device.is_using_native());

    device.update_voltages(&[4.0]);
    assert_eq!(
        device
            .try_evaluate()
            .expect("native Laplace DC evaluation succeeds")[0]
            .to_bits(),
        4.0_f64.to_bits()
    );

    let (matrix, rhs) = stamp_device(&mut device, &[4.0]);
    assert!(
        (matrix.get(&(0, 0)).copied().unwrap_or_default() - 1.0).abs() < 1.0e-12,
        "matrix: {matrix:?}"
    );
    assert!(
        rhs.get(&0).copied().unwrap_or_default().abs() < 1.0e-12,
        "rhs: {rhs:?}"
    );

    device.advance_state();
    device.set_analysis_type(2);
    device.set_timestep(0.5);
    device.update_voltages(&[4.0]);
    let currents = device
        .try_evaluate()
        .expect("native Laplace transient evaluation succeeds");
    assert!(
        (currents[0] - (4.0 / 3.0)).abs() < 1.0e-12,
        "currents: {currents:?}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_laplace_transient_operating_point_seeds_first_positive_step() {
    let model = laplace_current_model();
    let mut device = native_contract_try_new("LAP_OP_SEED1", model, &[1, 0])
        .expect("Laplace model uses native JIT");
    assert!(device.is_using_native());
    device
        .try_begin_analysis(2)
        .expect("begin transient with inactive integration");

    device.update_voltages(&[4.0]);
    assert_eq!(
        device
            .try_evaluate()
            .expect("t=0 Laplace operating-point evaluation")[0]
            .to_bits(),
        4.0_f64.to_bits()
    );

    device.update_voltages(&[6.0]);
    assert_eq!(
        device
            .try_evaluate()
            .expect("replacement t=0 Newton evaluation")[0]
            .to_bits(),
        6.0_f64.to_bits()
    );
    device
        .try_advance_state()
        .expect("accept final operating-point candidate");

    device.set_timestep(0.5);
    device.update_voltages(&[2.0]);
    let first_step = device
        .try_evaluate()
        .expect("first positive transient step after operating point")[0];
    assert!((first_step - (14.0 / 3.0)).abs() <= 1.0e-12);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_zi_current_without_fallback() {
    let model = zi_current_model();
    assert_eq!(
        model.zi_filters.len(),
        1,
        "fixture must contain one compiled zi filter"
    );

    let artifact = canonical_artifact_for_model(&model);
    let mut device =
        native_contract_try_new("ZI1", model, &[1, 0]).expect("zi model uses native JIT");
    assert!(device.is_using_native());

    device.set_analysis_type(0);
    device.update_voltages(&[2.0]);
    let currents = device
        .try_evaluate()
        .expect("native zi DC evaluation succeeds");
    assert!(
        (currents[0] - 2.0).abs() < 1.0e-12,
        "DC currents: {currents:?}"
    );
    observe(&mut device, &artifact);
    assert_eq!(device.variable("y"), Some(2.0));

    device.try_begin_analysis(2).unwrap();
    device.set_timestep(0.5e-6);

    device.set_time(0.0);
    device.update_voltages(&[1.0]);
    let first = device
        .try_evaluate()
        .expect("native zi first sample succeeds")[0];
    let repeated = device
        .try_evaluate()
        .expect("native zi repeated sample succeeds")[0];
    assert_eq!(first.to_bits(), repeated.to_bits());
    assert!((first - 0.25).abs() < 1.0e-12, "first sample: {first}");
    device.try_advance_state().unwrap();

    device.set_time(0.5e-6);
    device.update_voltages(&[1.0]);
    let held = device
        .try_evaluate()
        .expect("native zi hold evaluation succeeds")[0];
    assert!((held - 0.25).abs() < 1.0e-12, "held output: {held}");
    device.try_advance_state().unwrap();

    device.set_time(1.0e-6);
    device.update_voltages(&[1.0]);
    let next = device
        .try_evaluate()
        .expect("native zi second sample succeeds")[0];
    assert!((next - 0.4375).abs() < 1.0e-12, "second sample: {next}");
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_terminal_pair_current_probes_using_solver_current() {
    let model = current_probe_model();
    let mut device = native_contract_try_new("CP1", model, &[1, 0])
        .expect("current probe model uses native JIT");
    assert!(device.is_using_native());
    device.set_internal_node_indices(&[2]);
    device.update_all_voltages(&[4.0, -4.0 / 0.9]);

    let currents = device
        .try_evaluate()
        .expect("native current-probe evaluation succeeds");

    assert_eq!(currents.len(), 4);
    for (actual, expected) in currents
        .iter()
        .zip([4.0, 0.4 / 0.9, -4.0 / 0.9, -4.0 / 0.9])
    {
        assert!((actual - expected).abs() < 1e-12, "currents: {currents:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_executes_single_ended_current_probes_using_solver_current() {
    let model = single_ended_current_probe_model();
    let mut device = native_contract_try_new("CG1", model, &[1])
        .expect("single-ended current probe model uses native JIT");
    assert!(device.is_using_native());
    device.set_internal_node_indices(&[2]);
    device.update_all_voltages(&[4.0, -4.0 / 0.9]);

    let currents = device
        .try_evaluate()
        .expect("native single-ended current-probe evaluation succeeds");

    assert_eq!(currents.len(), 4);
    for (actual, expected) in currents
        .iter()
        .zip([4.0, 0.4 / 0.9, -4.0 / 0.9, -4.0 / 0.9])
    {
        assert!((actual - expected).abs() < 1e-12, "currents: {currents:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_device_with_canonical_ir_executes_explicit_ground_current_probe_without_fallback() {
    let source = r#"
`include "disciplines.vams"
module native_canonical_ground_current_probe(p);
    inout p;
    electrical p;
    analog begin
        I(p) <+ V(p);
        I(p) <+ I(p, 0) * 0.1;
    end
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler.compile(source).expect("compile bytecode model");
    let artifact = compiler
        .compile_canonical_ir(source)
        .expect("compile canonical IR");
    let mut device = VerilogADevice::try_new_with_canonical_ir("CGCANON1", model, &artifact, &[1])
        .expect("canonical single-ended current probe uses native JIT path");
    assert!(device.is_using_native());
    device.set_internal_node_indices(&[2]);
    device.update_all_voltages(&[4.0, -4.0 / 0.9]);

    let currents = device
        .try_evaluate()
        .expect("native canonical single-ended current-probe evaluation succeeds");

    assert_eq!(currents.len(), 4);
    for (actual, expected) in currents
        .iter()
        .zip([4.0, 0.4 / 0.9, -4.0 / 0.9, -4.0 / 0.9])
    {
        assert!((actual - expected).abs() < 1e-12, "currents: {currents:?}");
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn native_evaluate_rejects_nonfinite_contributions_before_current_probes() {
    let model = nonfinite_prior_current_probe_model();
    let mut device = native_contract_try_new("CPINF1", model, &[1, 0])
        .expect("structurally available current probe compiles native");
    device.update_voltages(&[4.0]);

    let err = device
        .try_evaluate()
        .expect_err("a non-finite contribution must be a runtime error");
    let msg = err.to_string();

    assert!(
        msg.contains("contribution 0") && msg.contains("inf"),
        "the first invalid numeric result must be reported before dependent probes, got: {msg}"
    );
}

#[test]
fn native_compile_failure_is_not_interpreter_fallback() {
    let model = native_uncompilable_model();

    let err = VerilogADevice::try_new("H1", model, &[1, 0])
        .expect_err("native mode must fail until a complete native image exists");
    let msg = err.to_string();

    assert_native_hard_fail_message(&msg);
}

#[test]
fn native_new_panics_instead_of_falling_back() {
    let model = native_uncompilable_model();

    let panic = std::panic::catch_unwind(|| {
        let _ = VerilogADevice::new("H2", model, &[1, 0]);
    })
    .expect_err("unchecked constructor must panic on native JIT failure");

    let msg = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&'static str>().copied())
        .unwrap_or("<non-string panic>");
    assert_native_hard_fail_message(msg);
}

fn thermal_voltage(temperature: f64) -> f64 {
    const K_BOLTZMANN: f64 = 1.380649e-23;
    const Q_ELECTRON: f64 = 1.602176634e-19;

    K_BOLTZMANN * temperature / Q_ELECTRON
}

/// The oracle these contract tests hold the JIT to.
///
/// This file used to carry its own transcription — the seventh — at a
/// threshold of 40 with a floor at `exp(-40)`, so it agreed with the backend
/// it was testing only for as long as that backend was wrong in the same way.
/// An oracle that is a copy of the thing under test cannot fail for the reason
/// it exists, so these three now read the workspace's one definition.
fn limexp(value: f64) -> f64 {
    rspice_veriloga_runtime::rspice_limexp(value)
}

fn assert_relative_close(actual: f64, expected: f64, case: &str, value_name: &str) {
    let tolerance = expected.abs().max(1.0) * 1.0e-12;
    assert!(
        (actual - expected).abs() <= tolerance,
        "{case} {value_name}: actual={actual:.17e} expected={expected:.17e} tolerance={tolerance:.17e}"
    );
}
