//! End-to-end qualification of structural Verilog-A elaboration.

mod support;

use rspice_veriloga::canonical_ir::HirExprKind;
use rspice_veriloga::{CompilerOptions, RuntimeQualificationOptions, VerilogACompiler};
use std::collections::HashSet;
use support::DeviceFixture;

fn compile_selected(source: &str, module: &str) -> DeviceFixture {
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler
        .compile_module(source, Some(module))
        .expect("selected hierarchy must compile to bytecode");
    let canonical_ir = compiler
        .compile_canonical_ir_module(source, Some(module))
        .expect("selected hierarchy must compile to canonical IR");
    DeviceFixture {
        model,
        canonical_ir,
    }
}

fn first_port_currents(
    model: &DeviceFixture,
    device: &mut rspice_veriloga::device::VerilogADevice,
) -> Vec<f64> {
    // Contribution values use each lowered branch's orientation. Compare
    // physical current into the module, which is independent of that choice.
    let values = device.try_evaluate().expect("hierarchy evaluates");
    assert_eq!(values.len(), model.stamp_programs.len());
    model
        .stamp_programs
        .iter()
        .zip(values)
        .map(|(program, value)| {
            assert!(program.branch_ordinal.is_none());
            program
                .stamp_locations
                .iter()
                .filter(|location| {
                    matches!(
                        location.row,
                        rspice_veriloga::codegen::StampIndex::Terminal(0)
                    )
                })
                .map(|location| -location.sign * value)
                .sum::<f64>()
        })
        .collect()
}

fn parameter_array_hierarchy(overrides: &str) -> String {
    [
        r#"
module shaped(p, n);
    inout p, n;
    electrical p, n;
    parameter integer width = 2;
    parameter real taps[width - 1:0] = '{1.0, 2.0};
    analog I(p, n) <+ 0.0;
endmodule
module parent(p, n);
    inout p, n;
    electrical p, n;
    shaped #("#,
        overrides,
        r#") stage(p, n);
endmodule
"#,
    ]
    .concat()
}

#[test]
fn hierarchy_array_shape_preserves_dependent_integer_division() {
    let source = r#"
module shaped(p, n);
    inout p, n;
    electrical p, n;
    parameter integer denominator = 2;
    parameter real left = 1 / denominator;
    parameter real taps[left:0] = '{1.0};
    analog I(p, n) <+ 0.0;
endmodule
module parent(p, n);
    inout p, n;
    electrical p, n;
    shaped stage(p, n);
endmodule
"#;

    VerilogACompiler::default()
        .compile_canonical_ir_module(source, Some("parent"))
        .expect("integer division must resolve the child array shape to one element");
}

#[test]
fn scalar_overrides_keep_parent_arithmetic_and_child_assignment_types() {
    for (kind, expression, gain) in [
        ("real", "n/2", [1.0, 2.0, -1.0]),
        ("integer", "n/2", [1.0, 2.0, -1.0]),
        ("real", "n/2.0", [1.5, 2.5, -1.5]),
        ("integer", "n/2.0", [2.0, 3.0, -2.0]),
        ("real", "8'd255+8'd2", [1.0; 3]),
        ("integer", "8'd255+8'd2", [257.0; 3]),
        ("real", "8'shff", [-1.0; 3]),
        ("real", "$rtoi(n/2.0)", [1.0, 2.0, -1.0]),
        ("real", "local_half", [1.0, 2.0, -1.0]),
    ] {
        let source = format!(
            "module cell_g(p); inout p; electrical p;
            parameter {kind} g=8; analog I(p)<+g*V(p); endmodule
            module parent(p); inout p; electrical p; parameter integer n=3;
            localparam real local_half=n/2;
            cell_g #(.g({expression})) a(p); endmodule"
        );
        let model = compile_selected(&source, "parent");
        let mut device = model.device("X", &[1]);
        for (n, g) in [3.0, 5.0, -3.0].into_iter().zip(gain) {
            device.try_set_parameter("n", n).unwrap();
            device.try_resolve_parameter_defaults().unwrap();
            device.update_voltages(&[2.0]);
            assert_eq!(
                first_port_currents(&model, &mut device),
                [2.0 * g],
                "{source}"
            );
        }
    }
}

#[test]
fn child_parameter_override_is_symbolic_and_not_public_abi() {
    let source = r#"
`include "disciplines.vams"
module gain_cell(p, n);
    inout p, n;
    electrical p, n;
    parameter real gain = 1.0 from (0:inf);
    real effective;
    analog begin
        effective = $param_given(gain) ? gain : 10.0;
        I(p, n) <+ effective * V(p, n);
    end
endmodule

module parent(p, n);
    inout p, n;
    electrical p, n;
    parameter real scale = 3.0 from (0:inf);
    gain_cell #(.gain(2.0 * scale)) stage (.p(p), .n(n));
endmodule
"#;
    let model = compile_selected(source, "parent");
    assert_eq!(
        model
            .parameters
            .iter()
            .filter(|parameter| parameter.is_public)
            .map(|parameter| parameter.name.as_str())
            .collect::<Vec<_>>(),
        vec!["scale"]
    );
    assert_eq!(model.parameters.len(), 2, "child keeps one private slot");

    let hidden_name = model
        .parameters
        .iter()
        .find(|parameter| !parameter.is_public)
        .expect("hidden child parameter")
        .name
        .clone();
    let mut device = model.device("X1", &[1, 0]);
    assert!(
        !device.set_parameter(hidden_name.as_str(), 99.0),
        "flattened child parameters must not be externally settable"
    );
    device.update_voltages(&[2.0]);
    assert_eq!(first_port_currents(&model, &mut device), vec![12.0]);
    assert!(device.set_parameter("scale", 4.0));
    device
        .try_resolve_parameter_defaults()
        .expect("public changes must refresh dependent child defaults");
    assert_eq!(first_port_currents(&model, &mut device), vec![16.0]);

    let report = VerilogACompiler::new(CompilerOptions::default())
        .compile_runtime_with_qualifications(
            source,
            Some("parent"),
            RuntimeQualificationOptions {
                generated_rust: true,
                interpreter_fallback: rspice_veriloga::InterpreterFallbackPolicy::Reject,
                ..RuntimeQualificationOptions::NONE
            },
        )
        .expect("runtime artifacts must agree on elaborated hierarchy");
    assert_eq!(report.abi.parameters.len(), 1);
    assert_eq!(report.abi.parameters[0].name, "scale");
    let state = report
        .generated_rust
        .as_ref()
        .expect("generated hierarchy runtime")
        .files
        .iter()
        .find(|file| file.relative_path.ends_with("state.rs"))
        .expect("generated state file");
    let lookup_start = state
        .contents
        .find("const PARAMETER_LOOKUP_NAMES")
        .expect("parameter lookup table");
    let lookup_end = state.contents[lookup_start..]
        .find("];\n")
        .map(|offset| lookup_start + offset)
        .expect("parameter lookup terminator");
    let lookup = &state.contents[lookup_start..lookup_end];
    assert!(lookup.contains("scale"));
    assert!(!lookup.contains(hidden_name.as_str()));
}

const PARAMSET_MASTER: &str = r#"
`include "disciplines.vams"
module res(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 1 from (0:inf);
    analog I(p, n) <+ V(p, n) / r;
endmodule
"#;

/// `paramset` (Verilog-AMS LRM 2.4 section 6.4): a named module plus
/// overrides, selected as an instance master. An instance sets the
/// paramset's own parameters, which keep their ranges; the module's
/// parameters are reached only through the paramset's assignments.
#[test]
fn a_paramset_instantiates_its_module_through_its_own_parameters() {
    let source = format!(
        "{PARAMSET_MASTER}
paramset smallres res;
    (* desc = \"half the resistance\" *) parameter real rr = 1k from (0:inf);
    localparam real twice = 2;
    .r = rr * twice;
endparamset
"
    );
    let model = compile_selected(&source, "smallres");
    assert_eq!(
        model
            .parameters
            .iter()
            .filter(|parameter| parameter.is_public)
            .map(|parameter| parameter.name.as_str())
            .collect::<Vec<_>>(),
        vec!["rr"]
    );
    let mut device = model.device("X1", &[1, 0]);
    device.update_voltages(&[2.0]);
    assert_eq!(first_port_currents(&model, &mut device), vec![2.0 / 2000.0]);
    assert!(device.set_parameter("rr", 500.0));
    device
        .try_resolve_parameter_defaults()
        .expect("a paramset parameter reaches the module through its assignment");
    assert_eq!(first_port_currents(&model, &mut device), vec![2.0 / 1000.0]);
    assert!(
        !device.set_parameter("r", 5.0),
        "an instance cannot set a module parameter the paramset does not declare"
    );
    assert!(
        device.try_set_parameter("rr", 0.0).is_err(),
        "rr keeps its range"
    );

    let compiler = VerilogACompiler::new(CompilerOptions::default());
    for (paramsets, expected) in [
        (
            "paramset b missing; parameter real x = 1; endparamset",
            "its module 'missing' is not declared in this source",
        ),
        (
            "paramset res res; parameter real x = 1; .r = x; endparamset",
            "Duplicate module or paramset declaration: 'res'",
        ),
        (
            "paramset c res; analog I(p) <+ 1; endparamset",
            "a paramset declares parameters and assigns module parameters",
        ),
    ] {
        let error = compiler
            .compile_module(&format!("{PARAMSET_MASTER}{paramsets}"), Some("res"))
            .expect_err("the paramset is refused")
            .to_string();
        assert!(error.contains(expected), "{error}");
    }
}

/// Same-named paramsets (Verilog-AMS LRM 2.4 section 6.4.2) become one module
/// each, so a simulator can pick among them per instance.
#[test]
fn overloaded_paramsets_compile_as_one_module_each() {
    let source = format!(
        "{PARAMSET_MASTER}
paramset rr res;
    parameter real w = 1 from (0:1];
    .r = 100;
endparamset
paramset rr res;
    parameter real w = 2 from (1:inf);
    .r = 200;
endparamset
"
    );
    for (module, ordinal, resistance) in [("rr#1", 1, 100.0), ("rr#2", 2, 200.0)] {
        assert_eq!(
            rspice_veriloga::paramset_overload(module),
            Some(("rr", ordinal))
        );
        let model = compile_selected(&source, module);
        let mut device = model.device("X1", &[1, 0]);
        device.update_voltages(&[1.0]);
        assert_eq!(
            first_port_currents(&model, &mut device),
            vec![1.0 / resistance]
        );
    }
    assert_eq!(rspice_veriloga::paramset_overload("rr"), None);
}

#[test]
fn defaulted_child_parameter_preserves_param_given_false() {
    let model = compile_selected(
        r#"
`include "disciplines.vams"
module gain_cell(p, n);
    inout p, n;
    electrical p, n;
    parameter real gain = 2.0;
    analog I(p, n) <+ ($param_given(gain) ? gain : 7.0) * V(p, n);
endmodule
module parent(p, n);
    inout p, n;
    electrical p, n;
    gain_cell stage (p, n);
endmodule
"#,
        "parent",
    );
    let mut device = model.device("X1", &[1, 0]);
    device.update_voltages(&[2.0]);
    assert_eq!(first_port_currents(&model, &mut device), vec![14.0]);
}

#[test]
fn named_and_ordered_ports_preserve_port_connected_semantics() {
    let model = compile_selected(
        r#"
`include "disciplines.vams"
module optional_cell(p, n, opt);
    inout p, n, opt;
    electrical p, n, opt;
    analog I(p, n) <+ ($port_connected(opt) ? 10.0 : 1.0) * V(p, n);
endmodule
module parent(p, n);
    inout p, n;
    electrical p, n;
    optional_cell named (.p(p), .n(n), .opt());
    optional_cell ordered (p, n, p);
endmodule
"#,
        "parent",
    );
    let mut device = model.device("X1", &[1, 0]);
    device.update_voltages(&[2.0]);
    assert_eq!(
        first_port_currents(&model, &mut device)
            .into_iter()
            .sum::<f64>(),
        22.0
    );
}

#[test]
fn nested_instances_retain_internal_nodes_variables_arrays_and_named_branches() {
    let source = r#"
`include "disciplines.vams"
module segment(p, n);
    inout p, n;
    electrical p, n;
    parameter real g = 2.0;
    real cache[0:1];
    branch (p, n) path;
    analog begin
        cache[0] = g;
        cache[1] = V(path);
        I(path) <+ cache[0] * cache[1];
    end
endmodule
module divider(p, n);
    inout p, n;
    electrical p, n, mid;
    segment first (p, mid);
    segment second (mid, n);
endmodule
module parent(p, n);
    inout p, n;
    electrical p, n;
    divider network (p, n);
endmodule
"#;
    let model = compile_selected(source, "parent");
    assert_eq!(model.internal_nodes, 1);
    assert_eq!(model.stamp_programs.len(), 2);
    assert!(model.num_variables >= 4);
    assert_eq!(
        model
            .parameters
            .iter()
            .filter(|parameter| !parameter.is_public)
            .count(),
        2
    );
    VerilogACompiler::new(CompilerOptions::default())
        .compile_runtime(source, Some("parent"))
        .expect("bytecode and canonical hierarchy artifacts must match");
}

#[test]
#[cfg(not(feature = "native"))]
fn runtime_indexed_arrays_are_rebased_per_child_instance() {
    let model = compile_selected(
        r#"
`include "disciplines.vams"
module indexed_cell(p, n);
    inout p, n;
    electrical p, n;
    parameter integer selected = 0 from [0:1];
    real cache[0:1];
    analog begin
        cache[selected] = V(p, n);
        I(p, n) <+ cache[selected];
    end
endmodule
module parent(p, n);
    inout p, n;
    electrical p, n;
    indexed_cell #(0) first (p, n);
    indexed_cell #(1) second (p, n);
endmodule
"#,
        "parent",
    );
    assert!(model.num_variables >= 4);
    let mut device = model.device("X1", &[1, 0]);
    device.update_voltages(&[3.0]);
    assert_eq!(first_port_currents(&model, &mut device), vec![3.0, 3.0]);
}

#[test]
fn repeated_child_noise_labels_are_instance_qualified() {
    let model = compile_selected(
        r#"
`include "disciplines.vams"
module noisy(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ white_noise(1.0, "thermal");
endmodule
module parent(p, n);
    inout p, n;
    electrical p, n;
    noisy first (p, n);
    noisy second (p, n);
endmodule
"#,
        "parent",
    );
    let names = model
        .noise_sources
        .iter()
        .map(|noise| noise.name.as_deref().expect("named source"))
        .collect::<Vec<_>>();
    assert_eq!(names.len(), 2);
    assert_ne!(names[0], names[1]);
    assert!(names.iter().all(|name| name.ends_with(":thermal")));
    assert_eq!(
        model
            .noise_sources
            .iter()
            .map(|source| source.process_id)
            .collect::<Vec<_>>(),
        vec![0, 1]
    );
}

#[test]
fn hierarchy_noise_process_ids_are_dense_across_root_and_repeated_children() {
    let source = r#"
`include "disciplines.vams"
module noisy_child(p, n);
    inout p, n; electrical p, n;
    real process;
    analog begin
        process = white_noise(1.0, "child");
        I(p, n) <+ process + process;
    end
endmodule
module noisy_parent(p, n);
    inout p, n; electrical p, n;
    analog I(p, n) <+ white_noise(2.0, "root");
    noisy_child first(p, n);
    noisy_child second(p, n);
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler
        .compile_module(source, Some("noisy_parent"))
        .expect("root and repeated noisy children compile");
    let artifact = compiler
        .compile_canonical_ir_module(source, Some("noisy_parent"))
        .expect("canonical noisy hierarchy compiles");
    let runtime_ids = model
        .noise_sources
        .iter()
        .map(|source| source.process_id)
        .collect::<Vec<_>>();
    assert_eq!(runtime_ids, vec![0, 1, 2]);

    let mut canonical_ids = artifact
        .hir
        .expressions
        .iter()
        .filter_map(|expression| match expression.kind {
            HirExprKind::NoiseSource { process_id, .. } => Some(process_id as usize),
            _ => None,
        })
        .collect::<Vec<_>>();
    canonical_ids.sort_unstable();
    canonical_ids.dedup();
    assert_eq!(canonical_ids, runtime_ids);
    compiler
        .compile_runtime(source, Some("noisy_parent"))
        .expect("bytecode and canonical noisy hierarchy artifacts match");
}

#[test]
fn nested_repeated_noisy_children_receive_distinct_process_ids() {
    let source = r#"
`include "disciplines.vams"
module noisy_leaf(p, n);
    inout p, n; electrical p, n;
    analog I(p, n) <+ white_noise(1.0, "leaf");
endmodule
module noisy_pair(p, n);
    inout p, n; electrical p, n;
    noisy_leaf left(p, n);
    noisy_leaf right(p, n);
endmodule
module noisy_tree(p, n);
    inout p, n; electrical p, n;
    noisy_pair first(p, n);
    noisy_pair second(p, n);
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    let model = compiler
        .compile_module(source, Some("noisy_tree"))
        .expect("nested repeated noisy hierarchy compiles");
    assert_eq!(
        model
            .noise_sources
            .iter()
            .map(|source| source.process_id)
            .collect::<Vec<_>>(),
        vec![0, 1, 2, 3]
    );
    let names = model
        .noise_sources
        .iter()
        .map(|source| source.name.as_deref().expect("qualified leaf label"))
        .collect::<HashSet<_>>();
    assert_eq!(names.len(), 4);
    compiler
        .compile_runtime(source, Some("noisy_tree"))
        .expect("nested bytecode and canonical artifacts match");
}

#[test]
fn child_parameter_ranges_are_enforced_after_override_binding() {
    let model = compile_selected(
        r#"
`include "disciplines.vams"
module constrained(p, n);
    inout p, n;
    electrical p, n;
    parameter real gain = 1.0 from (0:inf);
    analog I(p, n) <+ gain * V(p, n);
endmodule
module parent(p, n);
    inout p, n;
    electrical p, n;
    constrained #(.gain(-1.0)) invalid (p, n);
endmodule
"#,
        "parent",
    );
    let error = model
        .try_device("X1", &[1, 0])
        .expect_err("child override must satisfy the child's declared range");
    assert!(error.to_string().contains("violates range"), "{error}");
}

#[test]
fn hierarchy_rejects_cycles_mixed_bindings_and_discipline_mismatches() {
    let compiler = VerilogACompiler::new(CompilerOptions::default());
    for (source, expected) in [
        (
            r#"
module parent(p); inout p; electrical p; child next(p); endmodule
module child(p); inout p; electrical p; parent next(p); endmodule
"#,
            "Circular dependency",
        ),
        (
            r#"
module child(p, n); inout p, n; electrical p, n; endmodule
module parent(p, n); inout p, n; electrical p, n; child bad (p, .n(n)); endmodule
"#,
            "mixed named and ordered module port connections",
        ),
        (
            r#"
nature Heat; units = "K"; access = Temp; abstol = 1e-4; endnature
discipline thermal; potential Heat; enddiscipline
module child(p); inout p; thermal p; endmodule
module parent(p); inout p; electrical p; child bad(p); endmodule
"#,
            "do not match",
        ),
        (
            r#"
module child(p); inout p; electrical p; endmodule
module parent(p); inout p; electrical p; child duplicate (.p(), .p()); endmodule
"#,
            "Duplicate symbol",
        ),
    ] {
        let error = compiler
            .compile_module(source, Some("parent"))
            .expect_err("invalid hierarchy must fail closed");
        assert!(
            error.to_string().contains(expected),
            "unexpected error: {error}"
        );
    }
}

#[test]
fn hierarchy_parameter_array_width_change_without_replacement_is_rejected() {
    let error = VerilogACompiler::default()
        .compile_canonical_ir_module(&parameter_array_hierarchy(".width(3)"), Some("parent"))
        .expect_err("changed child array bounds require an atomic replacement");
    let message = error.to_string();
    assert!(
        message.contains("parent.stage"),
        "unexpected error: {message}"
    );
    assert!(
        message.contains("changes the bounds of parameter array 'taps' from [1:0] to [2:0]"),
        "unexpected error: {message}"
    );
    assert!(
        message.contains("in the same override list"),
        "unexpected error: {message}"
    );
}

#[test]
fn hierarchy_parameter_array_equal_extent_bound_change_keeps_declared_default() {
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir_module(&parameter_array_hierarchy(".width(0)"), Some("parent"))
        .expect("equal per-dimension extents do not require an array replacement");
    let taps = artifact
        .hir
        .parameters
        .iter()
        .find(|parameter| parameter.name.ends_with("_taps"))
        .expect("flattened child array parameter");
    let initializer = taps.default_expr.as_ref().expect("declared array default");
    assert!(matches!(
        artifact.hir.expressions[usize::from(initializer.id)].kind,
        HirExprKind::ArrayLiteral {
            ref elements,
            assignment_pattern: true,
        } if elements.len() == 2
    ));
}

#[test]
fn hierarchy_parameter_array_mismatched_replacement_is_rejected() {
    let error = VerilogACompiler::default()
        .compile_canonical_ir_module(
            &parameter_array_hierarchy(".width(3), .taps('{1.0, 2.0})"),
            Some("parent"),
        )
        .expect_err("replacement must exactly match the effective child shape");
    let message = error.to_string();
    assert!(
        message.contains("override of parameter array 'taps' at instance 'parent.stage'"),
        "unexpected error: {message}"
    );
    assert!(
        message.contains("effective shape [3]"),
        "unexpected error: {message}"
    );
    assert!(
        message.contains("dimension 1 has 2 elements"),
        "unexpected error: {message}"
    );
}

#[test]
fn hierarchy_parameter_array_matching_replacement_is_accepted_and_keeps_direction() {
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir_module(
            &parameter_array_hierarchy(".width(3), .taps('{1.0, 2.0, 3.0})"),
            Some("parent"),
        )
        .expect("matching atomic child array replacement must elaborate");
    let taps = artifact
        .hir
        .parameters
        .iter()
        .find(|parameter| parameter.name.ends_with("_taps"))
        .expect("flattened child array parameter");
    let initializer = taps
        .default_expr
        .as_ref()
        .map(|expression| &artifact.hir.expressions[usize::from(expression.id)].kind)
        .expect("array replacement expression");
    assert!(matches!(
        initializer,
        HirExprKind::ArrayLiteral {
            elements,
            assignment_pattern: true,
        } if elements.len() == 3
    ));

    let dimension = &taps.dimensions[0];
    assert!(matches!(
        &artifact.hir.expressions[usize::from(dimension.left.id)].kind,
        HirExprKind::Binary { op, .. } if op == "Sub"
    ));
    assert!(matches!(
        &artifact.hir.expressions[usize::from(dimension.right.id)].kind,
        HirExprKind::Number { value, .. } if *value == 0.0
    ));
}

#[test]
fn hierarchy_parameter_array_specialization_shares_typed_parent_values_across_domains() {
    let source = r#"
module shaped(p, n);
    inout p, n;
    electrical p, n;
    parameter integer width = 2;
    parameter real gain = 99.0;
    parameter [65:0] flags = 66'b0;
    parameter real taps[1:0][0:width-1] = '{'{1.0, 2.0}, '{3.0, 4.0}};
    parameter integer weights[0:1] = '{0, 0};
    reg [width-1:0] sampled;
    initial sampled = width;
    analog I(p, n) <+ gain * V(p, n);
endmodule
module parent(p, n);
    inout p, n;
    electrical p, n;
    parameter integer copies = 3;
    parameter real gain = 0.25;
    shaped #(.width(copies), .flags(66'h20000000000000001),
        .taps('{'{copies{gain + 1.0}}, '{copies{gain + 2.0}}}), .weights('{1.5, -1.5})) first(p, n);
    shaped #(.width(copies), .flags(66'h20000000000000001),
        .taps('{'{copies{gain + 11.0}}, '{copies{gain + 12.0}}}), .weights('{2.5, -2.5})) second(p, n);
endmodule
"#;
    for digital in [false, true] {
        let source = if digital {
            source.to_owned()
        } else {
            source.replace(
                "    reg [width-1:0] sampled;\n    initial sampled = width;",
                "",
            )
        };
        let artifact = VerilogACompiler::default()
            .compile_canonical_ir_module(&source, Some("parent"))
            .expect("array, packed, and structural overrides specialize together");
        let mut arrays = Vec::new();
        let mut weights = Vec::new();
        for parameter in &artifact.hir.parameters {
            if !parameter.name.ends_with("_taps") && !parameter.name.ends_with("_weights") {
                continue;
            }
            let mut pending = vec![parameter.default_expr.as_ref().unwrap().id];
            let mut values = Vec::new();
            while let Some(id) = pending.pop() {
                match &artifact.hir.expressions[usize::from(id)].kind {
                    HirExprKind::ArrayLiteral {
                        elements,
                        assignment_pattern: true,
                    } => {
                        pending.extend(elements.iter().rev().copied());
                    }
                    HirExprKind::Number { value, .. } => values.push(*value),
                    kind => panic!("override was not closed in the parent scope: {kind:?}"),
                }
            }
            if parameter.name.ends_with("_taps") {
                arrays.push(values);
            } else {
                weights.push(values);
            }
        }
        assert_eq!(
            arrays,
            vec![
                vec![1.25, 1.25, 1.25, 2.25, 2.25, 2.25],
                vec![11.25, 11.25, 11.25, 12.25, 12.25, 12.25]
            ]
        );
        assert_eq!(weights, vec![vec![2.0, -2.0], vec![3.0, -3.0]]);
        let gain = artifact
            .hir
            .parameters
            .iter()
            .find(|parameter| parameter.name == "gain")
            .unwrap();
        assert_eq!(
            gain.elaboration_value,
            Some(0.25),
            "closed array overrides retain parent dependency protection"
        );
    }
}

#[test]
fn foreign_parameters_preserve_target_types_dependencies_and_replay() {
    let source = r#"
module leaf;
 parameter integer N=1;
 aliasparam ALT=N;
 localparam integer L=N+1;
 parameter [65:0] BITS=66'h20000000000000001;
endmodule
module top(output electrical p);
 parameter integer SELECT=0,K=3;
 genvar i;
 generate for(i=0;i<2;i=i+1) begin : lanes
   leaf #(.ALT(K+i)) u();
 end endgenerate
 real sampled;
 initial sampled=lanes[SELECT].u.L+lanes[1-SELECT].u.BITS[65];
 analog V(p)<+sampled;
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..Default::default()
    });
    let initial = compiler.compile_runtime(source, Some("top")).unwrap();
    let specialized = compiler
        .specialize_mixed_runtime_typed(
            &initial.canonical_ir,
            &[
                ("SELECT", rspice_veriloga::ScalarParameterValue::Real(1.0)),
                ("K", rspice_veriloga::ScalarParameterValue::Real(5.0)),
            ],
            &rspice_veriloga::NoPipelineControl,
        )
        .unwrap();
    for (report, k, selection) in [(&initial, 3.0, 0.0), (&specialized, 5.0, 1.0)] {
        for (name, expected) in [("K", k), ("SELECT", selection)] {
            let parameter = report
                .canonical_ir
                .hir
                .parameters
                .iter()
                .find(|parameter| parameter.name == name)
                .unwrap();
            assert_eq!(
                parameter.elaboration_value,
                Some(expected),
                "{name} must be protected from stale foreign constants"
            );
        }
        let replay = compiler
            .prepare_artifact_runtime_source(
                &report.canonical_ir,
                &rspice_veriloga::NoPipelineControl,
            )
            .unwrap()
            .compile_runtime(None)
            .unwrap();
        assert_eq!(
            report.canonical_ir.digital.content_identity,
            replay.canonical_ir.digital.content_identity
        );
        assert_eq!(
            report.canonical_ir.runtime_source_identity(),
            replay.canonical_ir.runtime_source_identity()
        );
    }
}

#[test]
fn foreign_parameter_arrays_preserve_private_storage_guards_and_replay() {
    let source = r#"
module leaf;
 parameter integer N=2;
 parameter real G=1;
 parameter real taps[2:1][1:N]='{'{N{G+1}},'{N{G+2}}};
 localparam integer weights[3:2]='{1.5,-1.5};
endmodule
module top(output electrical p);
 parameter integer WIDTH=2;
 parameter real BASE=2;
 leaf #(.N(WIDTH),.G(BASE),.taps('{'{WIDTH{BASE+1}},'{WIDTH{BASE+2}}})) child();
 integer index;
 real sampled;
 initial begin index=WIDTH; sampled=child.taps[1][index]+child.weights[2]; end
 analog V(p)<+sampled+child.taps[2][1];
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..Default::default()
    });
    let initial = compiler.compile_runtime(source, Some("top")).unwrap();
    let specialized = compiler
        .specialize_mixed_runtime_typed(
            &initial.canonical_ir,
            &[
                ("WIDTH", rspice_veriloga::ScalarParameterValue::Real(3.0)),
                ("BASE", rspice_veriloga::ScalarParameterValue::Real(5.0)),
            ],
            &rspice_veriloga::NoPipelineControl,
        )
        .unwrap();
    for (artifact, width, base) in [(&initial, 2.0, 2.0), (&specialized, 3.0, 5.0)] {
        for (name, value) in [("WIDTH", width), ("BASE", base)] {
            let parameter = artifact
                .canonical_ir
                .hir
                .parameters
                .iter()
                .find(|parameter| parameter.name == name)
                .unwrap();
            assert_eq!(parameter.elaboration_value, Some(value), "{name}");
        }
        let public: Vec<_> = artifact
            .canonical_ir
            .hir
            .parameters
            .iter()
            .filter(|p| p.is_public)
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(public, ["WIDTH", "BASE"]);
        let replay = compiler
            .prepare_artifact_runtime_source(
                &artifact.canonical_ir,
                &rspice_veriloga::NoPipelineControl,
            )
            .unwrap()
            .compile_runtime(None)
            .unwrap();
        assert_eq!(
            artifact.canonical_ir.digital.content_identity,
            replay.canonical_ir.digital.content_identity
        );
        assert_eq!(
            artifact.canonical_ir.runtime_source_identity(),
            replay.canonical_ir.runtime_source_identity()
        );
    }
    for body in [
        "initial child.taps[1][1]=3;",
        "analog child.taps[1][1]=3;",
        "initial child.weights[2]=3;",
        "analog child.weights[2]=3;",
    ] {
        let invalid = source.replace("analog V(p)<+sampled+child.taps[2][1];", body);
        assert!(
            compiler.compile_runtime(&invalid, Some("top")).is_err(),
            "{body}"
        );
    }
    let invalid = source.replace(
        "leaf #(.N(WIDTH),.G(BASE),.taps('{'{WIDTH{BASE+1}},'{WIDTH{BASE+2}}})) child();",
        "leaf #(.N(3),.G(BASE)) child();",
    );
    let error = compiler
        .compile_runtime(&invalid, Some("top"))
        .expect_err("resized arrays require replacement")
        .to_string();
    assert!(
        error.contains("without giving a new array value"),
        "{error}"
    );
}

#[test]
fn root_parameter_array_specialization_preserves_replacement_contract() {
    use rspice_veriloga::{NoPipelineControl, ScalarParameterValue};

    let source = r#"
module top(output electrical p);
 parameter integer LEFT=2, RIGHT=1;
 aliasparam HIGH=LEFT;
 parameter real taps[LEFT:RIGHT]='{(LEFT-RIGHT+1){2.5}};
 real sampled;
 initial sampled=taps[RIGHT];
 analog V(p)<+sampled;
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..Default::default()
    });
    let initial = compiler.compile_runtime(source, Some("top")).unwrap();
    for overrides in [
        vec![("LEFT", 3.0)],
        vec![("HIGH", 3.0)],
        vec![("RIGHT", 0.0)],
    ] {
        let error = compiler
            .specialize_mixed_runtime_typed(
                &initial.canonical_ir,
                &overrides
                    .iter()
                    .map(|&(name, value)| {
                        (name, rspice_veriloga::ScalarParameterValue::Real(value))
                    })
                    .collect::<Vec<_>>(),
                &NoPipelineControl,
            )
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("without giving a new array value") && error.contains("taps"),
            "{error}"
        );
    }
    let shifted = compiler
        .specialize_mixed_runtime_typed(
            &initial.canonical_ir,
            &[
                ("HIGH", ScalarParameterValue::Integer(4)),
                ("RIGHT", ScalarParameterValue::Integer(3)),
            ],
            &NoPipelineControl,
        )
        .unwrap();
    let replay = compiler
        .prepare_artifact_runtime_source(&shifted.canonical_ir, &NoPipelineControl)
        .unwrap()
        .compile_runtime(None)
        .unwrap();
    assert_eq!(
        shifted.canonical_ir.runtime_source_identity(),
        replay.canonical_ir.runtime_source_identity()
    );

    // Private arrays derive their size from effective public parameters and
    // cannot receive an external replacement assignment.
    let local = compiler
        .compile_runtime(
            &source.replace("parameter real taps", "localparam real taps"),
            Some("top"),
        )
        .unwrap();
    compiler
        .specialize_mixed_runtime_typed(
            &local.canonical_ir,
            &[("LEFT", rspice_veriloga::ScalarParameterValue::Real(3.0))],
            &NoPipelineControl,
        )
        .unwrap();
}

#[test]
fn local_parameter_arrays_validate_shapes_types_and_readonly_access() {
    for declaration in [
        "localparam real a[1:0]='{1};",
        "localparam integer a[1:0]='{1,2147483648.0};",
        "localparam real a[0:1048576]='{1};",
        "localparam real a[1:0]='{V(p),2};",
        "localparam real a[1:0]='{1,2}; analog a[0]=3;",
    ] {
        let source =
            format!("module top(output electrical p); {declaration} analog V(p)<+1; endmodule");
        assert!(
            VerilogACompiler::default()
                .compile_canonical_ir_module(&source, Some("top"))
                .is_err(),
            "{declaration}"
        );
    }
}

#[test]
fn foreign_parameter_binding_rejects_illegal_defaults_writes_and_cycles() {
    let compiler = VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..Default::default()
    });
    for body in [
        "leaf u(); parameter integer BAD=u.N; analog V(p)<+BAD;",
        "leaf u(); parameter real BAD=1 from [0:u.N]; analog V(p)<+BAD;",
        "leaf u(); parameter real BAD=2 exclude u.N; analog V(p)<+BAD;",
        "leaf u(); initial u.N=3; analog V(p)<+1;",
        "leaf u(); analog begin u.N=3; V(p)<+1; end",
        "leaf #(.N(b.N)) a(); leaf #(.N(a.N)) b(); analog V(p)<+a.N;",
    ] {
        let source = format!(
            "module leaf; parameter integer N=1; endmodule module top(output electrical p); {body} endmodule"
        );
        assert!(
            compiler.compile_runtime(&source, Some("top")).is_err(),
            "illegal foreign parameter use compiled: {body}"
        );
    }
}

#[test]
fn foreign_functions_rebind_captured_parameters_and_scope_indices_on_replay() {
    let source = r#"
module leaf;
 parameter real G=2;
 analog function real helper; input x; real x;
   helper=G*x;
 endfunction
 analog function real calc; input x; real x; integer i;
   begin
     calc=helper(x);
     for(i=0;i<2;i=i+1) calc=calc+sin(i);
   end
 endfunction
endmodule
module top(output electrical p);
 parameter integer SELECT=0,K=3;
 genvar i;
 generate for(i=0;i<2;i=i+1) begin : lanes
   leaf #(.G(K+i)) u();
 end endgenerate
 analog function real helper; input x; real x; helper=-99; endfunction
 analog function real sin; inout x; real x; sin=10; endfunction
 analog V(p)<+lanes[SELECT].u.calc(1);
endmodule
"#;
    let compiler = VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..Default::default()
    });
    let initial = compiler.compile_runtime(source, Some("top")).unwrap();
    let specialized = compiler
        .specialize_mixed_runtime_typed(
            &initial.canonical_ir,
            &[
                ("SELECT", rspice_veriloga::ScalarParameterValue::Real(1.0)),
                ("K", rspice_veriloga::ScalarParameterValue::Real(5.0)),
            ],
            &rspice_veriloga::NoPipelineControl,
        )
        .unwrap();
    for (report, k, selection) in [(&initial, 3.0, 0.0), (&specialized, 5.0, 1.0)] {
        for (name, value) in [("K", k), ("SELECT", selection)] {
            let parameter = report
                .canonical_ir
                .hir
                .parameters
                .iter()
                .find(|parameter| parameter.name == name)
                .unwrap();
            assert_eq!(parameter.elaboration_value, Some(value));
        }
        let replay = compiler
            .prepare_artifact_runtime_source(
                &report.canonical_ir,
                &rspice_veriloga::NoPipelineControl,
            )
            .unwrap()
            .compile_runtime(None)
            .unwrap();
        assert_eq!(
            report.canonical_ir.runtime_source_identity(),
            replay.canonical_ir.runtime_source_identity()
        );
    }
}

#[test]
fn foreign_functions_reject_recursion_and_illegal_caller_capture() {
    let compiler = VerilogACompiler::new(CompilerOptions {
        enable_ams: true,
        ..Default::default()
    });
    for (expression, diagnostic) in [
        ("f(x)", "calls itself through a hierarchical reference"),
        ("v+x", "cannot capture"),
        (
            "missing(x)",
            "is not declared in the instance the reference names",
        ),
        ("ddt(x)", "cannot use analog operators"),
    ] {
        let source = format!(
            r#"
module leaf;
 real v=2;
 analog function real f; input x; real x; f={expression}; endfunction
endmodule
module top(output electrical p);
 real v=100;
 analog function real missing; input x; real x; missing=100; endfunction
 leaf u();
 analog V(p)<+u.f(1);
endmodule
"#
        );
        let error = compiler.compile_runtime(&source, Some("top")).unwrap_err();
        assert!(error.to_string().contains(diagnostic), "{error}");
    }
}

/// Each level conducts `count` mA/V into its own `mid`, and the recursion
/// ends in one plain unit where the generate stops instantiating.
const RECURSIVE_LADDER: &str = r#"
`include "disciplines.vams"
module unit(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ V(p, n) / 1000.0;
endmodule
module ladder(p, n);
    inout p, n;
    electrical p, n, mid;
    parameter integer count = 3 from [1:inf);
    analog I(p, mid) <+ V(p, mid) * count / 1000.0;
    generate if (count > 1) begin : more
        ladder #(.count(count - 1)) rest (mid, n);
    end else begin : last
        unit tail (mid, n);
    end endgenerate
endmodule
"#;

#[test]
fn a_finite_recursive_analog_hierarchy_elaborates_one_occurrence_per_level() {
    let model = compile_selected(RECURSIVE_LADDER, "ladder");
    // Three levels, each with its own `mid`; three level laws and the tail.
    assert_eq!(model.internal_nodes, 3);
    assert_eq!(model.stamp_programs.len(), 4);
    VerilogACompiler::new(CompilerOptions::default())
        .compile_runtime(RECURSIVE_LADDER, Some("ladder"))
        .expect("bytecode and canonical hierarchy artifacts must match");
}

#[test]
fn a_repeating_analog_specialization_is_a_cycle() {
    for source in [
        // The same closed value again repeats the parent's specialization.
        r#"
module again(p, n); inout p, n; electrical p, n; parameter integer side = 0;
    analog I(p, n) <+ V(p, n);
    generate if (1) begin : more again #(.side(side)) next (p, n); end endgenerate
endmodule
"#,
        // Alternating values repeat a specialization two levels up.
        r#"
module again(p, n); inout p, n; electrical p, n; parameter integer side = 0;
    analog I(p, n) <+ V(p, n);
    generate if (1) begin : more again #(.side(1 - side)) next (p, n); end endgenerate
endmodule
"#,
    ] {
        let error = VerilogACompiler::default()
            .compile_runtime(source, Some("again"))
            .expect_err("a repeated specialization cannot terminate")
            .to_string();
        assert!(error.contains("Circular dependency"), "{error}");
        assert!(error.contains("specialization repeats ancestor"), "{error}");
    }
}

#[test]
fn a_non_repeating_analog_recursion_stops_at_the_depth_limit() {
    let error = VerilogACompiler::default()
        .compile_runtime(
            r#"
module grow(p, n); inout p, n; electrical p, n; parameter integer depth = 0;
    analog I(p, n) <+ V(p, n);
    generate if (1) begin : more grow #(.depth(depth + 1)) next (p, n); end endgenerate
endmodule
"#,
            Some("grow"),
        )
        .expect_err("distinct values do not prove termination")
        .to_string();
    assert!(error.contains("depth limit of 256"), "{error}");
    assert!(!error.contains("Circular dependency"), "{error}");
}
