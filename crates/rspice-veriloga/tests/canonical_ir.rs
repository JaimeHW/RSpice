use std::collections::HashMap;

use rspice_veriloga::ast::{
    ArrayLiteralElement, ArrayLiteralExpr, Expression, NumberLit, PortDirection, ReplicationExpr,
};
use rspice_veriloga::canonical_ir::{
    BranchId, BranchUnknownId, CANONICAL_IR_SCHEMA_VERSION, ContributionId, EquationId, ExprId,
    ModuleId, NodeId, ParamId, PortId, StateId, VariableId,
};
use rspice_veriloga::canonical_ir::{
    CanonicalIrArtifact, CanonicalMetadata, CanonicalNoiseSourceKind, CanonicalValueType,
    CompilerPhase, HirAnalogOperator, HirContributionKind, HirExprKind, HirExprRef, HirExpression,
    HirLimiterArgument, HirLoop, HirModel, HirParamRange, HirStatement, IrDiagnostic,
    MirAnalysisDomain, MirEquationKind, MirModel, MirStateSlot, StableDigest,
};
use rspice_veriloga::source::Span;
use rspice_veriloga::{
    CompilerOptions, Lexer, ParameterScope, Parser, SemanticAnalyzer, SourceMap, VerilogACompiler,
};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

#[test]
fn mir_validation_rejects_shared_indirect_constraint_rows() {
    let source = "module sources(p); inout p; electrical p;
        analog begin V(p)<+1; V(p)<+2; end endmodule";
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(source)
        .unwrap();
    assert_eq!(artifact.mir.branch_unknowns.len(), 1);
    for indirect in [[true, false], [false, true], [true, true]] {
        let mut mir = artifact.mir.clone();
        for (equation, indirect) in mir.equations.iter_mut().zip(indirect) {
            if indirect {
                equation.kind = MirEquationKind::Indirect;
            }
        }
        let diagnostics = mir
            .validate()
            .expect_err("conflicting source rows must fail");
        assert!(
            diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("one indirect constraint"))
        );
    }
}

#[test]
fn switch_branch_metadata_rejects_invalid_state_slots() {
    let source = "module switched(p); inout p; electrical p; analog begin I(p)<+3*V(p); V(p)<+2*I(p); end endmodule";
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(source)
        .unwrap();
    assert_eq!(artifact.hir.switch_branch_variables.len(), 1);
    let kind = artifact.hir.switch_branch_variables[0];
    for slots in [
        vec![kind, kind],
        vec![VariableId::new(u32::MAX)],
        vec![VariableId::new(0)],
    ] {
        let mut hir = artifact.hir.clone();
        hir.switch_branch_variables = slots;
        assert!(
            hir.validate()
                .unwrap_err()
                .iter()
                .any(|d| d.message.contains("switch-branch"))
        );
    }
    let mut hir = artifact.hir;
    hir.variables[usize::from(kind)].is_state = false;
    assert!(
        hir.validate()
            .unwrap_err()
            .iter()
            .any(|d| d.message.contains("switch-branch"))
    );
}

#[test]
fn hir_rejects_misplaced_initialization_and_task_phase_metadata() {
    use rspice_veriloga::canonical_ir::hir::HirRegion;
    use rspice_veriloga_runtime::AnalogEvaluationPhase;
    let source = "module phases(p,n); inout p,n; electrical p,n; analog initial $finish(0); analog I(p,n)<+1; endmodule";
    let analyzed = analyze_fixture(source, "phases").unwrap();
    let metadata = CanonicalMetadata::for_source("fixture", source);
    let original = HirModel::from_analyzed_module(&metadata, &analyzed);
    original.validate().unwrap();
    let mut hir = original.clone();
    let HirStatement::Initialization { body, .. } = &mut hir.statements[0] else {
        panic!("initial phase");
    };
    let HirStatement::Task(task) = &mut body[0] else {
        panic!("initial task");
    };
    task.initialization = false;
    assert!(
        hir.validate()
            .unwrap_err()
            .iter()
            .any(|d| d.message.contains("execution phase"))
    );
    let mut hir = original.clone();
    let HirStatement::Initialization { body, span, .. } = &mut hir.statements[0] else {
        panic!("initial phase");
    };
    let nested = HirStatement::Initialization {
        phase: AnalogEvaluationPhase::Initialization,
        body: std::mem::take(body),
        span: *span,
    };
    body.push(nested);
    assert!(
        hir.validate()
            .unwrap_err()
            .iter()
            .any(|d| d.message.contains("top-level"))
    );
    let mut hir = original;
    let HirRegion::Initialization { phase, .. } = &mut hir.body[0] else {
        panic!("initial region");
    };
    *phase = AnalogEvaluationPhase::Declarations;
    assert!(
        hir.validate()
            .unwrap_err()
            .iter()
            .any(|d| d.message.contains("phase order"))
    );
}

fn analyze_fixture(
    source: &str,
    module_name: &str,
) -> rspice_veriloga::CompileResult<rspice_veriloga::semantic::AnalyzedModule> {
    let mut source_map = SourceMap::new();
    let source_id = source_map.add_source_mut("<fixture>", source);
    let tokens = Lexer::new(source, source_id).collect_tokens()?;
    let source_file = Parser::new(&tokens).parse()?;
    let analyzed = SemanticAnalyzer::new().analyze(&source_file)?;
    analyzed
        .modules
        .get(module_name)
        .cloned()
        .ok_or_else(|| rspice_veriloga::CompileError::ModuleSelection(module_name.to_string()))
}

#[test]
fn canonical_integer_array_constant_arithmetic_wraps_before_validation() {
    // Unwrapped expressions exceed i32 and would be rejected by the array
    // contract. Both element validation and subsequent scalar bounds use the
    // same typed result.
    VerilogACompiler::default().compile_canonical_ir(
        "module integer_arrays(p,n); inout p,n; electrical p,n; parameter integer value=2147483647+1; parameter integer taps[0:0]='{2147483647+1}; parameter integer more[0:0]='{2**31}; parameter real fractional[0:0]='{5/2}; analog I(p,n)<+V(p,n); endmodule"
    ).expect("integer array leaves use signed arithmetic before range validation");
}

#[test]
fn canonical_integer_parameter_arrays_convert_each_initializer_element() {
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(
            "module rounded_array(p,n); inout p,n; electrical p,n; parameter real base=1.5; parameter integer size=base; parameter integer taps[0:size-1][0:1]='{size{'{-1.5,base}}}; analog I(p,n)<+V(p,n); endmodule",
        )
        .expect("integer array defaults use numeric assignment conversion");
    let default = artifact.hir.parameters[2].default_expr.as_ref().unwrap().id;
    let HirExprKind::ArrayLiteral { elements, .. } =
        &artifact.hir.expressions[usize::from(default)].kind
    else {
        panic!("array default");
    };
    assert_eq!(
        elements.len(),
        2,
        "array bound uses the rounded scalar default"
    );
    for row in elements {
        let HirExprKind::ArrayLiteral { elements, .. } =
            &artifact.hir.expressions[usize::from(*row)].kind
        else {
            panic!("array row");
        };
        for element in elements {
            assert!(matches!(
                &artifact.hir.expressions[usize::from(*element)].kind,
                HirExprKind::Unary { op, .. } if op == "ToInteger"
            ));
        }
    }
}

#[test]
fn canonical_parameter_validation_preserves_integer_division() {
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(
            r#"
module typed_constants(p, n);
    inout p, n;
    electrical p, n;
    parameter real integer_division = 1 / 2;
    parameter real real_division = 1 / 2.0;
    parameter integer denominator = 2;
    parameter real dependent_integer_division = 1 / denominator;
    parameter real shaped[dependent_integer_division:0] = '{1.0};
    analog I(p, n) <+ V(p, n);
endmodule
"#,
        )
        .expect("typed constant canonical IR");

    let defaults = artifact
        .hir
        .parameters
        .iter()
        .map(|parameter| (parameter.name.as_str(), parameter.default))
        .collect::<HashMap<_, _>>();
    assert_eq!(defaults["integer_division"], Some(0.0));
    assert_eq!(defaults["real_division"], Some(0.5));
    assert_eq!(defaults["dependent_integer_division"], None);
}

#[test]
fn canonical_parameter_validation_preserves_exact_based_integer_identity() {
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(
            r#"
module based_constants(p, n);
    inout p, n;
    electrical p, n;
    parameter real exact_large = 54'h20_0000_0000_0000;
    parameter integer width = 4'b0011;
    parameter real shaped[width:0] = '{1.0, 2.0, 3.0, 4.0};
    analog I(p, n) <+ V(p, n);
endmodule
"#,
        )
        .expect("based integer canonical IR");

    let exact_large = artifact
        .hir
        .parameters
        .iter()
        .find(|parameter| parameter.name == "exact_large")
        .expect("exact large parameter");
    assert_eq!(exact_large.default, Some(9_007_199_254_740_992.0));
    let default_expression = exact_large
        .default_expr
        .as_ref()
        .expect("exact large default expression");
    // 70bb34d6b evaluates a closed default in its declared type, so a `real`
    // parameter's based-integer default enters HIR as the real it converts
    // to, no longer under its source spelling. What has to survive is the
    // exact value: 2^53 bit for bit, spelled so that it reparses to itself.
    assert!(matches!(
        &artifact.hir.expressions[usize::from(default_expression.id)].kind,
        HirExprKind::Number { value, raw }
            if value.to_bits() == 9_007_199_254_740_992.0_f64.to_bits()
                && raw
                    .parse::<f64>()
                    .is_ok_and(|parsed| parsed.to_bits() == value.to_bits())
    ));
}

#[test]
fn canonical_parameter_array_replication_materializes_without_a_schema_change() {
    let source = r#"
module replicated_array(p, n);
    inout p, n;
    electrical p, n;
    parameter integer copies = 2;
    parameter real taps[0:1][0:2] = '{copies{'{3{0.25}}}};
    analog I(p, n) <+ V(p, n);
endmodule
"#;
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(source)
        .expect("replicated parameter-array canonical IR");
    let default = artifact.hir.parameters[1]
        .default_expr
        .as_ref()
        .expect("array default")
        .id;
    let HirExprKind::ArrayLiteral { elements, .. } =
        &artifact.hir.expressions[usize::from(default)].kind
    else {
        panic!("expected outer assignment pattern");
    };
    assert_eq!(elements.len(), 2);
    for element in elements {
        let HirExprKind::ArrayLiteral {
            elements: inner, ..
        } = &artifact.hir.expressions[usize::from(*element)].kind
        else {
            panic!("expected inner assignment pattern");
        };
        assert_eq!(inner.len(), 3);
    }
}

#[test]
fn canonical_lowering_defensively_handles_retained_replication_without_panicking() {
    let source = r#"
module retained_replication(p, n);
    inout p, n;
    electrical p, n;
    parameter real taps[0:1] = '{1.0, 1.0};
    analog I(p, n) <+ V(p, n);
endmodule
"#;
    let mut analyzed = analyze_fixture(source, "retained_replication").expect("analyze fixture");
    analyzed.parameters[0].default_expr = Some(Expression::ArrayLiteral(ArrayLiteralExpr {
        elements: vec![ArrayLiteralElement::Replication(ReplicationExpr {
            count: Box::new(Expression::Number(NumberLit {
                value: 2.0,
                raw: "2".into(),
                span: Span::dummy(),
            })),
            elements: vec![ArrayLiteralElement::Value(Expression::Number(NumberLit {
                value: 1.0,
                raw: "1".into(),
                span: Span::dummy(),
            }))],
            span: Span::dummy(),
        })],
        keys: None,
        assignment_pattern: true,
        span: Span::dummy(),
    }));
    let metadata = CanonicalMetadata::for_source("fixture", source);
    let hir = HirModel::from_analyzed_module(&metadata, &analyzed);
    hir.validate()
        .expect("closed retained replication lowers defensively");

    let Expression::ArrayLiteral(default) = analyzed.parameters[0]
        .default_expr
        .as_mut()
        .expect("array default")
    else {
        panic!("expected array default");
    };
    let ArrayLiteralElement::Replication(replication) = &mut default.elements[0] else {
        panic!("expected retained replication");
    };
    *replication.count = Expression::Number(NumberLit {
        value: 2.0,
        raw: "2.0".into(),
        span: Span::dummy(),
    });
    let invalid = HirModel::from_analyzed_module(&metadata, &analyzed);
    assert_validation_message(&invalid, "__rspice_invalid_retained_replication");
}

#[test]
fn canonical_noise_plan_synchronizes_both_fresh_and_independently_supplied_arenas() {
    let mut artifact = VerilogACompiler::default()
        .compile_canonical_ir(
            r#"module synced(p); inout p; electrical p;
                analog I(p) <+ V(p)>0.0 ? 2*white_noise(V(p),"power") : 0.0;
                endmodule"#,
        )
        .unwrap();
    assert_eq!(artifact.hir.expressions, artifact.mir.expressions);
    assert!(artifact.noise_sources.sources[0].activation.is_some());

    // Public callers can supply a different MIR, even one of the same size.
    artifact.mir.expressions[0].kind = HirExprKind::NullArgument;
    assert_ne!(artifact.hir.expressions, artifact.mir.expressions);
    rspice_veriloga::canonical_ir::CanonicalNoiseSourcePlan::from_hir_and_mir(
        &mut artifact.hir,
        &mut artifact.mir,
    )
    .unwrap();
    assert_eq!(artifact.hir.expressions, artifact.mir.expressions);
}

#[test]
fn canonical_noise_plan_retains_scaled_guarded_sources_and_vbic13_names() {
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(
            r#"
module canonical_vbic13_noise(c, b, e);
    inout c, b, e;
    electrical c, b, e;
    electrical bi;
    parameter real gain = 2.0;
    analog begin
        I(b, bi) <+ gain * white_noise(2.0, "Ibei shot noise");
        I(b, bi) <+ (gain > 0.0) ? flicker_noise(3.0, 1.25, "Ibei flicker noise") : 0.0;
        V(bi, e) <+ white_noise(4.0, "rcx thermal noise");
        I(c, e) <+ noise_table({1.0, 2.0, 10.0, 5.0}, "transport table noise");
        I(c, b) <+ noise_table_log({1.0, 2.0, 10.0, 5.0}, "transport log table noise");
    end
endmodule
"#,
        )
        .expect("canonical noise plan");

    let sources = &artifact.noise_sources.sources;
    assert_eq!(sources.len(), 5);
    assert_eq!(
        sources
            .iter()
            .map(|source| source.label.as_deref().unwrap_or_default())
            .collect::<Vec<_>>(),
        [
            "Ibei shot noise",
            "Ibei flicker noise",
            "rcx thermal noise",
            "transport table noise",
            "transport log table noise",
        ]
    );
    assert_eq!(sources[0].mechanism, "WHITE_B_BI_IBEI_SHOT_NOISE");
    assert_eq!(sources[1].mechanism, "FLICKER_B_BI_IBEI_FLICKER_NOISE");
    assert_eq!(sources[2].mechanism, "WHITE_BI_E_RCX_THERMAL_NOISE");
    assert_eq!(sources[0].kind, CanonicalNoiseSourceKind::White);
    assert_eq!(sources[1].kind, CanonicalNoiseSourceKind::Flicker);
    assert!(sources[0].activation.is_none());
    assert!(sources[1].activation.is_some());
    assert!(sources[1].exponent.is_some());
    assert_eq!(sources[3].kind, CanonicalNoiseSourceKind::Table);
    assert_eq!(sources[3].table.as_ref().unwrap().operands.len(), 4);
    assert!(!sources[3].table.as_ref().unwrap().log_interp);
    assert!(sources[4].table.as_ref().unwrap().log_interp);
    assert!(sources[0].pos.is_internal || sources[0].neg.is_internal);
    assert!(sources[2].branch_ordinal.is_some());
    assert!(!sources[2].is_current);

    for source in sources {
        let psd = &artifact.hir.expressions[usize::from(source.psd.id)];
        assert!(matches!(
            psd.kind,
            HirExprKind::Binary { ref op, .. } if op == "Mul"
        ));
    }
    let scaled_psd = &artifact.hir.expressions[usize::from(sources[0].psd.id)];
    let squared = match scaled_psd.kind {
        HirExprKind::Binary { ref op, left, .. } if op == "Mul" => left,
        ref other => panic!("expected PSD multiply, got {other:?}"),
    };
    let squared = &artifact.hir.expressions[usize::from(squared)];
    assert!(matches!(
        squared.kind,
        HirExprKind::Binary {
            ref op,
            left,
            right,
        } if op == "Mul" && left == right
    ));
    let guarded_psd = &artifact.hir.expressions[usize::from(sources[1].psd.id)];
    let guarded_square = match guarded_psd.kind {
        HirExprKind::Binary { ref op, left, .. } if op == "Mul" => left,
        ref other => panic!("expected guarded PSD multiply, got {other:?}"),
    };
    let guarded_square = &artifact.hir.expressions[usize::from(guarded_square)];
    assert!(matches!(
        guarded_square.kind,
        HirExprKind::Binary {
            ref op,
            left,
            right,
        } if op == "Mul" && left == right
    ));
    let guarded_amplitude = match guarded_square.kind {
        HirExprKind::Binary { left, .. } => &artifact.hir.expressions[usize::from(left)],
        _ => unreachable!("guarded square shape was asserted above"),
    };
    assert!(matches!(
        guarded_amplitude.kind,
        HirExprKind::Number { value, .. } if value == 1.0
    ));
    assert_eq!(artifact.hir.expressions, artifact.mir.expressions);
    assert!(artifact.validate().is_ok());
}

#[test]
fn canonical_noise_plan_retains_distinct_nested_then_else_activations() {
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(
            r#"
module canonical_nested_noise_activation(p, n);
    inout p, n;
    electrical p, n;
    parameter integer outer = 1;
    parameter integer inner = 0;
    analog begin
        I(p, n) <+ outer
            ? (inner
                ? white_noise(1.0, "then")
                : white_noise(2.0, "inner else"))
            : white_noise(3.0, "outer else");
    end
endmodule
"#,
        )
        .expect("canonical nested noise activation plan");

    let sources = &artifact.noise_sources.sources;
    assert_eq!(sources.len(), 3);
    assert_eq!(
        sources
            .iter()
            .map(|source| source.label.as_deref().unwrap_or_default())
            .collect::<Vec<_>>(),
        ["then", "inner else", "outer else"]
    );

    let expression = |source_index: usize| {
        let activation = sources[source_index]
            .activation
            .as_ref()
            .expect("guarded source has activation");
        &artifact.hir.expressions[usize::from(activation.id)].kind
    };
    assert!(matches!(
        expression(0),
        HirExprKind::Binary { op, .. } if op == "And"
    ));
    assert!(matches!(
        expression(1),
        HirExprKind::Binary { op, right, .. }
            if op == "And"
                && matches!(
                    artifact.hir.expressions[usize::from(*right)].kind,
                    HirExprKind::Unary { ref op, .. } if op == "Not"
                )
    ));
    assert!(matches!(
        expression(2),
        HirExprKind::Unary { op, .. } if op == "Not"
    ));

    for source in sources {
        let psd = &artifact.hir.expressions[usize::from(source.psd.id)];
        let HirExprKind::Binary { left, .. } = psd.kind else {
            panic!("expected PSD multiply, got {:?}", psd.kind);
        };
        let square = &artifact.hir.expressions[usize::from(left)];
        let HirExprKind::Binary {
            ref op,
            left,
            right,
        } = square.kind
        else {
            panic!("expected amplitude square, got {:?}", square.kind);
        };
        assert_eq!(op, "Mul");
        assert_eq!(left, right);
        assert!(matches!(
            artifact.hir.expressions[usize::from(left)].kind,
            HirExprKind::Number { value, .. } if value == 1.0
        ));
    }

    assert_eq!(artifact.hir.expressions, artifact.mir.expressions);
    assert!(artifact.validate().is_ok());
}

#[test]
fn canonical_noise_plan_validation_rejects_missing_and_noisy_activations() {
    let mut artifact = VerilogACompiler::default()
        .compile_canonical_ir(
            r#"
module canonical_noise_activation_validation(p, n);
    inout p, n;
    electrical p, n;
    parameter integer enabled = 1;
    analog I(p, n) <+ enabled ? white_noise(1.0, "guarded") : 0.0;
endmodule
"#,
        )
        .expect("canonical guarded noise plan");

    let original_activation = artifact.noise_sources.sources[0]
        .activation
        .clone()
        .expect("fixture has activation");
    artifact.noise_sources.sources[0].activation = Some(HirExprRef {
        id: ExprId::from(artifact.hir.expressions.len()),
        ..original_activation.clone()
    });
    let diagnostics = artifact
        .validate()
        .expect_err("missing activation expression must fail validation");
    assert!(diagnostics.iter().any(|diagnostic| {
        diagnostic
            .message
            .contains("activation references missing expression")
    }));

    artifact.noise_sources.sources[0].activation =
        Some(artifact.mir.equations[0].expression.clone());
    let diagnostics = artifact
        .validate()
        .expect_err("noisy activation expression must fail validation");
    assert!(diagnostics.iter().any(|diagnostic| {
        diagnostic
            .message
            .contains("activation contains a noise function")
    }));
}

#[test]
fn canonical_static_noise_plan_defers_general_call_linearization() {
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(
            r#"
module canonical_nonlinear_noise(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ sqrt(V(p,n) + white_noise(1.0, "source"));
endmodule
"#,
        )
        .expect("the static projection must not reject a general call");
    assert!(artifact.noise_sources.sources.is_empty());
    assert!(artifact.hir.expressions.iter().any(|expression| matches!(
        expression.kind,
        rspice_veriloga::canonical_ir::HirExprKind::NoiseSource { .. }
    )));
    artifact.validate().unwrap();
}

#[test]
fn canonical_noise_plan_leaves_noise_products_to_grouped_linearization() {
    let source = r#"module m(p,n); inout p,n; electrical p,n;
        analog I(p,n)<+white_noise(1,"static") + white_noise(1,"left")*white_noise(2,"right");
        endmodule"#;
    let runtime = VerilogACompiler::default()
        .compile_runtime(source, None)
        .unwrap();
    assert_eq!(runtime.model.noise_sources.len(), 3);
    let projection = &runtime.canonical_ir.noise_sources.sources;
    assert_eq!(projection.len(), 1);
    assert_eq!(projection[0].label.as_deref(), Some("static"));
}

#[test]
fn canonical_noise_plan_rejects_zero_bias_divisors_and_noisy_conditions() {
    let cases = [
        ("1.0 / white_noise(1.0, \"divisor\")", "divisor"),
        ("white_noise(1.0, \"condition\") ? 1.0 : 0.0", "condition"),
    ];

    for (expression, expected) in cases {
        let source = format!(
            "module bad(p,n); inout p,n; electrical p,n; analog I(p,n) <+ {expression}; endmodule"
        );
        let error = VerilogACompiler::default()
            .compile_canonical_ir(&source)
            .expect_err("unsupported placement must fail");
        let findings = rspice_veriloga::compile_diagnostics(&source, &error);
        assert_eq!(findings.len(), 1, "{error}");
        assert_eq!(findings[0].code, "VA-SEM-INVALID-ANALOG-OPERATOR");
        let span = findings[0].span.as_ref().unwrap();
        assert_eq!(
            &source[span.byte_start as usize..span.byte_end as usize],
            format!("white_noise(1.0, \"{expected}\")")
        );
        let message = error.to_string();
        assert!(
            message.contains(expected),
            "unexpected diagnostic: {message}"
        );
    }
}

#[test]
fn canonical_noise_plan_preserves_all_vbic13_mechanism_spellings() {
    let specifications = [
        ("white", "bi", "ei", "Ibei shot noise"),
        ("flicker", "bi", "ei", "Ibei flicker noise"),
        ("white", "bx", "ei", "Ibex shot noise"),
        ("flicker", "bx", "ei", "Ibex flicker noise"),
        ("white", "ci", "ei", "transport current shot noise"),
        ("white", "bx", "bp", "Ibep shot noise"),
        ("flicker", "bx", "bp", "Ibep flicker noise"),
        ("white", "c", "cx", "rcx thermal noise"),
        ("white", "cx", "ci", "rci thermal noise"),
        ("white", "b", "bx", "rbx thermal noise"),
        ("white", "bx", "bi", "rbi thermal noise"),
        ("white", "e", "ei", "re thermal noise"),
        ("white", "bp", "cx", "rbp thermal noise"),
        (
            "white",
            "bx",
            "si",
            "parasitic transport current shot noise",
        ),
        ("white", "s", "si", "rs thermal noise"),
    ];
    let expected = [
        "WHITE_BI_EI_IBEI_SHOT_NOISE",
        "FLICKER_BI_EI_IBEI_FLICKER_NOISE",
        "WHITE_BX_EI_IBEX_SHOT_NOISE",
        "FLICKER_BX_EI_IBEX_FLICKER_NOISE",
        "WHITE_CI_EI_TRANSPORT_CURRENT_SHOT_NOISE",
        "WHITE_BX_BP_IBEP_SHOT_NOISE",
        "FLICKER_BX_BP_IBEP_FLICKER_NOISE",
        "WHITE_C_CX_RCX_THERMAL_NOISE",
        "WHITE_CX_CI_RCI_THERMAL_NOISE",
        "WHITE_B_BX_RBX_THERMAL_NOISE",
        "WHITE_BX_BI_RBI_THERMAL_NOISE",
        "WHITE_E_EI_RE_THERMAL_NOISE",
        "WHITE_BP_CX_RBP_THERMAL_NOISE",
        "WHITE_BX_SI_PARASITIC_TRANSPORT_CURRENT_SHOT_NOISE",
        "WHITE_S_SI_RS_THERMAL_NOISE",
    ];
    let contributions = specifications
        .iter()
        .enumerate()
        .map(|(index, (kind, pos, neg, label))| {
            if *kind == "flicker" {
                format!(
                    "I({pos},{neg}) <+ flicker_noise({}.0, 1.0, \"{label}\");",
                    index + 1
                )
            } else {
                format!(
                    "I({pos},{neg}) <+ white_noise({}.0, \"{label}\");",
                    index + 1
                )
            }
        })
        .collect::<String>();
    let source = format!(
        "module vbic13_names(c,b,e,s); inout c,b,e,s; electrical c,b,e,s; electrical bi,ei,bx,ci,bp,cx,si; analog begin {contributions} end endmodule"
    );
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(&source)
        .expect("VBIC 1.3 name fixture");
    let actual = artifact
        .noise_sources
        .sources
        .iter()
        .map(|source| source.mechanism.as_str())
        .collect::<Vec<_>>();

    assert_eq!(actual, expected);
}

#[test]
fn canonical_noise_plan_uses_xyce_endpoint_and_label_sanitization() {
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(
            r#"
module canonical_noise_names(di);
    inout di;
    electrical di;
    analog begin
        I(di, 0) <+ white_noise(1.0, "thermal noise in channel internal nodes #2");
        I(di, 0) <+ white_noise(2.0);
    end
endmodule
"#,
        )
        .expect("canonical Xyce noise names");

    assert_eq!(
        artifact.noise_sources.sources[0].mechanism,
        "WHITE_DI_GND_THERMAL_NOISE_IN_CHANNEL_INTERNAL_NODES_#2"
    );
    assert_eq!(artifact.noise_sources.sources[1].mechanism, "WHITE_DI_GND");
    assert_eq!(
        artifact.noise_sources.sources[0].label.as_deref(),
        Some("thermal noise in channel internal nodes #2")
    );
    assert_eq!(artifact.noise_sources.sources[1].label, None);
}

fn validation_messages(hir: &HirModel) -> Vec<String> {
    hir.validate()
        .expect_err("malformed HIR must fail validation")
        .into_iter()
        .map(|diagnostic| diagnostic.message)
        .collect()
}

fn assert_validation_message(hir: &HirModel, expected_substring: &str) {
    let messages = validation_messages(hir);
    assert!(
        messages
            .iter()
            .any(|message| message.contains(expected_substring)),
        "expected diagnostic containing {expected_substring:?}, got {messages:?}"
    );
}

/// A malformed-IR case: its name, the valid model it starts from, the one
/// corruption applied to it, and every diagnostic substring validation must
/// report.
type Rejection<T> = (&'static str, fn() -> T, fn(&mut T), &'static [&'static str]);

fn assert_rejections<T>(validate: fn(&T) -> Result<(), Vec<IrDiagnostic>>, cases: &[Rejection<T>]) {
    for (name, fixture, corrupt, expected) in cases {
        let mut model = fixture();
        corrupt(&mut model);
        let Err(diagnostics) = validate(&model) else {
            panic!("{name}: malformed IR must fail validation");
        };
        let messages: Vec<_> = diagnostics
            .iter()
            .map(|diagnostic| diagnostic.message.as_str())
            .collect();
        for &substring in *expected {
            assert!(
                messages.iter().any(|message| message.contains(substring)),
                "{name}: expected diagnostic containing {substring:?}, got {messages:?}"
            );
        }
    }
}

type IrParts = (CanonicalMetadata, HirModel, MirModel);

/// A mismatched-parts case: its name, the valid parts it starts from, the one
/// corruption applied to them, and the phase and message substring of the
/// diagnostic assembly must report (an empty substring accepts any message).
type ArtifactRejection = (
    &'static str,
    fn() -> IrParts,
    fn(&mut IrParts),
    CompilerPhase,
    &'static str,
);

fn assert_artifact_rejections(cases: &[ArtifactRejection]) {
    for (name, fixture, corrupt, phase, expected) in cases {
        let mut parts = fixture();
        corrupt(&mut parts);
        let (metadata, hir, mir) = parts;
        let Err(diagnostics) = CanonicalIrArtifact::from_parts(metadata, hir, mir) else {
            panic!("{name}: mismatched parts must not assemble an artifact");
        };
        assert!(
            diagnostics.iter().any(|diagnostic| {
                diagnostic.phase == *phase && diagnostic.message.contains(expected)
            }),
            "{name}: expected {phase:?} diagnostic containing {expected:?}, got {diagnostics:#?}"
        );
    }
}

fn lower_tiny_resistor_mir() -> MirModel {
    let analyzed = analyze_fixture(tiny_resistor_source(), "tiny_res").expect("analyze fixture");
    let metadata = CanonicalMetadata::for_source("fixture", tiny_resistor_source());
    let hir = HirModel::from_analyzed_module(&metadata, &analyzed);

    MirModel::from_hir(&hir).expect("lower MIR")
}

#[test]
fn hir_retains_typed_custom_limit_abi_and_implicit_inputs() {
    let source = r#"
module typed_limit(p, n);
    inout p, n;
    electrical p, n;
    analog function real trunc_ev;
        input proposed, previous, lower, upper;
        real proposed, previous, lower, upper;
        begin
            if (proposed > previous + upper)
                trunc_ev = previous + upper;
            else
                trunc_ev = proposed;
        end
    endfunction
    analog I(p, n) <+ $limit(V(p, n), "trunc_ev", "typed", -1.0, -0.7, 0.7);
endmodule
"#;
    let analyzed = analyze_fixture(source, "typed_limit").expect("analyze typed limiter");
    let metadata = CanonicalMetadata::for_source("fixture", source);
    let hir = HirModel::from_analyzed_module(&metadata, &analyzed);
    hir.validate().expect("valid limiter HIR");

    let (candidate, proposed, type_metadata) = hir
        .expressions
        .iter()
        .find_map(|expression| match &expression.kind {
            HirExprKind::AnalogOperator {
                op:
                    HirAnalogOperator::Limit {
                        proposed,
                        candidate,
                        type_metadata,
                        selector,
                    },
            } => {
                assert_eq!(selector, "trunc_ev");
                Some((*candidate, *proposed, *type_metadata))
            }
            _ => None,
        })
        .expect("stateful limit HIR node");
    assert!(matches!(
        hir.expressions[usize::from(proposed)].kind,
        HirExprKind::BranchAccess { .. }
    ));
    assert!(type_metadata.is_some());

    let mut stack = vec![candidate];
    let mut arguments = Vec::new();
    while let Some(id) = stack.pop() {
        match &hir.expressions[usize::from(id)].kind {
            HirExprKind::AnalogOperator {
                op: HirAnalogOperator::LimiterArgument { argument },
            } => arguments.push(*argument),
            HirExprKind::Binary { left, right, .. } => stack.extend([*left, *right]),
            HirExprKind::Unary { operand, .. } => stack.push(*operand),
            HirExprKind::Conditional {
                condition,
                then_expr,
                else_expr,
            } => stack.extend([*condition, *then_expr, *else_expr]),
            _ => {}
        }
    }
    assert!(arguments.contains(&HirLimiterArgument::Proposed));
    assert!(arguments.contains(&HirLimiterArgument::Previous));

    MirModel::from_hir(&hir).expect("lower limiter MIR");
}

fn lower_fixture_parts(source: &str, module_name: &str) -> (CanonicalMetadata, HirModel, MirModel) {
    let analyzed = analyze_fixture(source, module_name).expect("analyze fixture");
    let metadata = CanonicalMetadata::for_source("fixture", source);
    let hir = HirModel::from_analyzed_module(&metadata, &analyzed);
    let mir = MirModel::from_hir(&hir).expect("lower MIR");
    (metadata, hir, mir)
}
fn lower_tiny_resistor_parts() -> (CanonicalMetadata, HirModel, MirModel) {
    lower_fixture_parts(tiny_resistor_source(), "tiny_res")
}

fn contribution_branch_access_id(hir: &HirModel) -> ExprId {
    let root_id = hir.contributions[0].expression.id;
    let HirExprKind::Binary { left, .. } = &hir.expressions[usize::from(root_id)].kind else {
        panic!("expected contribution expression to be binary");
    };

    *left
}

fn lower_fixture_hir(source: &str, module_name: &str) -> HirModel {
    let analyzed = analyze_fixture(source, module_name).expect("analyze fixture");
    let metadata = CanonicalMetadata::for_source("fixture", source);
    HirModel::from_analyzed_module(&metadata, &analyzed)
}

fn tiny_resistor_hir() -> HirModel {
    lower_fixture_hir(tiny_resistor_source(), "tiny_res")
}

#[test]
fn nature_tolerances_follow_actuals_and_children_independently() {
    let source = r#"
discipline precise;
    potential Voltage;
    flow Current;
    potential.abstol = 1e-18;
    flow.abstol = 1e-20;
enddiscipline
discipline flow_only;
    potential Voltage;
    flow Current;
    flow.abstol = 0;
enddiscipline
module branch_cell(a,b);
    inout a,b;
    precise a;
    flow_only b,mid;
    analog begin
        I(a,mid) <+ V(a,mid);
        I(mid,b) <+ V(mid,b);
    end
endmodule
module top(p,n,untouched);
    inout p,n,untouched;
    electrical p,n,untouched;
    branch_cell first(p,p);
    branch_cell second(n,p);
endmodule"#;
    let mut hir = VerilogACompiler::default()
        .compile_canonical_ir_module(source, Some("top"))
        .unwrap()
        .hir;
    let entries: Vec<_> = hir
        .node_tolerances
        .iter()
        .map(|&(index, tol)| (index, tol.potential, tol.flow))
        .collect();
    assert_eq!(
        entries,
        [
            (0, Some(1e-18), Some(0.0)),
            (1, Some(1e-18), Some(1e-20)),
            (3, None, Some(0.0)),
            (4, None, Some(0.0)),
        ]
    );
    assert!(tiny_resistor_hir().node_tolerances.is_empty());
    hir.validate().unwrap();
    for invalid in [-1.0, f64::INFINITY, f64::NAN] {
        hir.node_tolerances[0].1.flow = Some(invalid);
        hir.validate().unwrap_err();
    }
    hir.node_tolerances[0].1.flow = Some(0.0);
    hir.node_tolerances[0].0 = 1;
    hir.validate().unwrap_err();
    hir.node_tolerances[0].0 = 0;
    hir.node_tolerances[3].0 = 5;
    hir.validate().unwrap_err();
}

fn dynamic_array_hir() -> HirModel {
    lower_fixture_hir(dynamic_array_source(), "dyn_array")
}

fn named_branch_hir() -> HirModel {
    lower_fixture_hir(named_branch_potential_source(), "branch_potential")
}

fn array_access_index(hir: &HirModel) -> usize {
    hir.expressions
        .iter()
        .position(|expression| matches!(expression.kind, HirExprKind::ArrayAccess { .. }))
        .expect("dynamic array expression")
}

fn named_branch_mir() -> MirModel {
    lower_fixture_parts(named_branch_potential_source(), "branch_potential").2
}

/// Two named branches over one physical branch, the first contributed twice.
fn shared_branch_unknown_mir() -> MirModel {
    let source = "module shared(p,n); inout p,n; electrical p,n; branch(p,n) a,b; analog begin V(a)<+2*I(a); V(b)<+3*I(b); V(a)<+4*I(a); end endmodule";
    lower_fixture_parts(source, "shared").2
}

fn parameter_array_artifact() -> CanonicalIrArtifact {
    VerilogACompiler::default()
        .compile_canonical_ir(parameter_array_source())
        .expect("parameter-array canonical IR")
}

fn tiny_resistor_source() -> &'static str {
    r#"
module tiny_res(p, n);
    inout p, n;
    electrical p, n;
    parameter real r = 1000.0 from (0:inf);
    analog I(p, n) <+ V(p, n) / r;
endmodule
"#
}

fn parameter_array_source() -> &'static str {
    r#"
module parameter_array_metadata(p, n);
    inout p, n;
    electrical p, n;
    parameter integer width = 2;
    parameter real coefficients[0:width-1][width:1]
        = '{'{1.0, 2.0}, '{3.0, 4.0}};
    analog I(p, n) <+ 0.0;
endmodule
"#
}

fn integer_parameter_array_source() -> &'static str {
    r#"
module integer_parameter_array_metadata(p, n);
    inout p, n;
    electrical p, n;
    parameter integer codes[0:1] = '{1, 2};
    analog I(p, n) <+ 0.0;
endmodule
"#
}

fn assert_matching_parameter_array_tamper_rejected(
    source: &str,
    parameter_index: usize,
    expected: &str,
    mutate: impl FnOnce(&mut HirModel, &mut MirModel),
) {
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(source)
        .expect("valid parameter-array canonical IR");
    let CanonicalIrArtifact {
        metadata,
        mut hir,
        mut mir,
        ..
    } = artifact;
    mutate(&mut hir, &mut mir);

    assert_eq!(
        hir.parameters[parameter_index].dimensions, mir.parameters[parameter_index].dimensions,
        "test mutation must keep HIR/MIR array dimensions identical"
    );
    let diagnostics = CanonicalIrArtifact::from_parts(metadata, hir, mir)
        .expect_err("matching malformed HIR/MIR must fail before artifact sealing");
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.message.contains(expected)),
        "expected diagnostic containing {expected:?}, got {diagnostics:#?}"
    );
}

fn install_deep_shared_parameter_array_bound(hir: &mut HirModel, mir: &mut MirModel, depth: usize) {
    let mut previous = hir.parameters[0]
        .default_expr
        .as_ref()
        .expect("scalar width default expression")
        .id;
    let span = hir.parameters[1].dimensions[0].left.span;
    for _ in 0..depth {
        let id = ExprId::from(hir.expressions.len());
        hir.expressions.push(HirExpression {
            id,
            kind: HirExprKind::Binary {
                op: "Add".into(),
                left: previous,
                right: previous,
            },
            span,
        });
        previous = id;
    }

    mir.expressions = hir.expressions.clone();
    let hostile_bound = HirExprRef {
        id: previous,
        kind: "binary".into(),
        span,
    };
    hir.parameters[1].dimensions[0].left = hostile_bound.clone();
    mir.parameters[1].dimensions[0].left = hostile_bound;
}

fn multi_module_source() -> &'static str {
    r#"
module first_res(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ V(p, n);
endmodule

module second_res(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ 2.0 * V(p, n);
endmodule
"#
}

fn dynamic_array_source() -> &'static str {
    r#"
module dyn_array(p, n);
    inout p, n;
    electrical p, n;
    parameter integer pick = 1;
    parameter real scale = 2.0;
    real xs[0:3];
    analog begin
        xs[pick] = scale;
        I(p, n) <+ xs[pick] * V(p, n);
    end
endmodule
"#
}

fn scalar_assignment_source() -> &'static str {
    r#"
module scalar_assign(p, n);
    inout p, n;
    electrical p, n;
    real x;
    analog begin
        x = 1.0;
        I(p, n) <+ x * V(p, n);
    end
endmodule
"#
}

fn internal_node_source() -> &'static str {
    r#"
module has_mid(p, n);
    inout p, n;
    electrical p, n;
    electrical mid;
    analog begin
        I(p, mid) <+ V(p, mid);
        I(mid, n) <+ V(mid, n);
    end
endmodule
"#
}

fn named_branch_potential_source() -> &'static str {
    r#"
module branch_potential(p, n);
    inout p, n;
    electrical p, n;
    branch (p, n) res;
    analog V(res) <+ 1.0;
endmodule
"#
}

fn named_branch_access_source() -> &'static str {
    r#"
module named_branch_access(p, n);
    inout p, n;
    electrical p, n;
    electrical x;
    branch (x) probe;
    analog begin
        I(probe) <+ V(probe);
        I(p, n) <+ I(probe);
    end
endmodule
"#
}

fn implicit_terminal_branch_access_source() -> &'static str {
    r#"
module implicit_terminal_branch_access(p, n);
    inout p, n;
    electrical p, n;
    real ip;
    analog begin
        ip = I(<p>);
        I(p, n) <+ ip;
    end
endmodule
"#
}

fn hir_validation_surface_source() -> &'static str {
    r#"
module validation_surface(p, n);
    inout p, n;
    electrical p, n;
    electrical mid;
    parameter real gain = 1.0;
    branch (p, mid) probe;
    analog begin
        I(probe) <+ gain * V(probe);
        I(mid, n) <+ V(mid, n);
    end
endmodule
"#
}

fn ground_alias_source() -> &'static str {
    r#"
module ground_alias(p);
    inout p;
    electrical p;
    electrical mid, earth;
    ground earth;
    analog I(mid, earth) <+ V(mid);
endmodule
"#
}

fn ground_positive_source() -> &'static str {
    r#"
module ground_positive(p);
    inout p;
    electrical p;
    ground earth;
    analog I(earth, p) <+ V(p);
endmodule
"#
}

fn ground_positive_named_branch_source() -> &'static str {
    r#"
module ground_positive_branch(p);
    inout p;
    electrical p;
    ground earth;
    branch (earth, p) res;
    analog V(res) <+ 1.0;
endmodule
"#
}

struct TempSourceFile {
    path: std::path::PathBuf,
}

struct TempSourceDir {
    path: std::path::PathBuf,
}

impl TempSourceFile {
    fn new(contents: &str) -> Self {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("rspice-canonical-ir-{unique}.va"));
        std::fs::write(&path, contents).expect("write fixture");

        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl TempSourceDir {
    fn new() -> Self {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("rspice-canonical-ir-dir-{unique}"));
        std::fs::create_dir(&path).expect("create fixture dir");

        Self { path }
    }

    fn write_file(&self, name: &str, contents: &str) -> std::path::PathBuf {
        let path = self.path.join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create fixture parent directory");
        }
        std::fs::write(&path, contents).expect("write fixture");
        path
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempSourceFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Drop for TempSourceDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[test]
fn compiler_can_emit_canonical_ir_without_bytecode_runtime() {
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(tiny_resistor_source())
        .expect("compile canonical IR");

    assert_eq!(artifact.hir.module_name.as_str(), "tiny_res");
    assert_eq!(artifact.mir.equations.len(), 1);
    assert!(artifact.dump_text().contains("canonical-veriloga-ir"));
}

#[test]
fn compiler_can_emit_canonical_ir_for_selected_module() {
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir_module(multi_module_source(), Some("second_res"))
        .expect("compile selected module");

    assert_eq!(artifact.hir.module_name.as_str(), "second_res");
    assert_eq!(artifact.mir.module_name.as_str(), "second_res");
}

#[test]
fn compiler_rejects_ambiguous_canonical_ir_module_selection() {
    let err = VerilogACompiler::default()
        .compile_canonical_ir(multi_module_source())
        .expect_err("multi-module source requires a module name");

    assert_eq!(
        err.to_string(),
        "the file declares multiple modules: first_res, second_res; select one by name"
    );
}

#[test]
fn canonical_ir_compile_preserves_parse_errors() {
    let err = VerilogACompiler::default()
        .compile_canonical_ir("module broken(")
        .expect_err("invalid source must fail");

    assert!(
        matches!(err, rspice_veriloga::CompileError::Parser(_)),
        "expected parser error, got {err:?}"
    );
}

#[test]
fn compiler_can_emit_file_canonical_ir_with_metadata() {
    let fixture = TempSourceFile::new(tiny_resistor_source());
    let canonical_path = fixture
        .path()
        .canonicalize()
        .expect("canonical fixture path");
    let logical_path = canonical_path
        .file_name()
        .expect("fixture file name")
        .to_string_lossy()
        .into_owned();

    let compiled = VerilogACompiler::default()
        .compile_file_canonical_ir_with_metadata(fixture.path(), None)
        .expect("compile canonical IR from file");

    assert!(compiled.artifact.validate().is_ok());
    assert_eq!(compiled.dependencies, vec![canonical_path]);
    assert_eq!(
        compiled.artifact.metadata.source_package.as_str(),
        logical_path
    );
    assert_eq!(compiled.artifact.hir.source_package.as_str(), logical_path);
    assert!(
        compiled
            .artifact
            .dump_text()
            .contains(&format!("source_package={logical_path}"))
    );
}

#[test]
fn compiler_can_emit_file_runtime_artifacts_with_metadata() {
    let fixture = TempSourceFile::new(tiny_resistor_source());
    let canonical_path = fixture
        .path()
        .canonicalize()
        .expect("canonical fixture path");
    let logical_path = canonical_path
        .file_name()
        .expect("fixture file name")
        .to_string_lossy()
        .into_owned();

    let compiled = VerilogACompiler::default()
        .compile_file_runtime_with_metadata_and_control(
            fixture.path(),
            None,
            &rspice_veriloga::NoPipelineControl,
        )
        .expect("compile runtime artifacts from file");

    assert_eq!(compiled.model.name.as_str(), "tiny_res");
    assert_eq!(compiled.canonical_ir.hir.module_name.as_str(), "tiny_res");
    assert_eq!(compiled.canonical_ir.mir.module_name.as_str(), "tiny_res");
    assert_eq!(
        compiled.model.stamp_programs.len(),
        compiled.canonical_ir.mir.equations.len()
    );
    assert_eq!(compiled.dependencies, vec![canonical_path]);
    assert_eq!(
        compiled.canonical_ir.metadata.source_package.as_str(),
        logical_path
    );
    assert!(compiled.canonical_ir.validate().is_ok());
}

#[test]
fn file_canonical_ir_metadata_uses_root_path_when_include_sorts_first() {
    let fixture = TempSourceDir::new();
    let include_path = fixture.write_file("aaa_include.va", "`define ROOT_GAIN 1.0\n");
    let root_path = fixture.write_file(
        "models/zzz_root.va",
        r#"
`include "aaa_include.va"
module root_with_include(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ `ROOT_GAIN * V(p, n);
endmodule
"#,
    );
    let canonical_include_path = include_path.canonicalize().expect("canonical include path");
    let canonical_root_path = root_path.canonicalize().expect("canonical root path");
    let mut options = CompilerOptions::default();
    options.include_paths.push(fixture.path().to_path_buf());

    let compiled = VerilogACompiler::new(options)
        .compile_file_canonical_ir_with_metadata(&root_path, None)
        .expect("compile canonical IR from file");

    assert_eq!(
        compiled.dependencies,
        vec![canonical_include_path, canonical_root_path]
    );
    assert_eq!(
        compiled.artifact.metadata.source_package.as_str(),
        "models/zzz_root.va"
    );
    assert_eq!(
        compiled.artifact.hir.source_package.as_str(),
        "models/zzz_root.va"
    );
    assert!(compiled.artifact.validate().is_ok());
}

#[test]
fn file_canonical_ir_is_identical_across_physical_package_roots() {
    let first_root = TempSourceDir::new();
    let second_root = TempSourceDir::new();
    let include_source = "`define ROOT_GAIN 2.0\n";
    let root_source = r#"
`include "includes/gain.va"
module relocated_root(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ `ROOT_GAIN * V(p, n);
endmodule
"#;

    first_root.write_file("models/includes/gain.va", include_source);
    second_root.write_file("models/includes/gain.va", include_source);
    let first_source = first_root.write_file("models/root.va", root_source);
    let second_source = second_root.write_file("models/root.va", root_source);

    let mut first_options = CompilerOptions::default();
    first_options
        .include_paths
        .push(first_root.path().to_path_buf());
    let mut second_options = CompilerOptions::default();
    second_options
        .include_paths
        .push(second_root.path().to_path_buf());

    let first = VerilogACompiler::new(first_options)
        .compile_file_canonical_ir_with_metadata(&first_source, None)
        .expect("compile first relocated package");
    let second = VerilogACompiler::new(second_options)
        .compile_file_canonical_ir_with_metadata(&second_source, None)
        .expect("compile second relocated package");

    assert_ne!(first.dependencies, second.dependencies);
    assert_eq!(first.artifact.metadata.source_package, "models/root.va");
    assert_eq!(first.artifact, second.artifact);
    assert_eq!(first.artifact.dump_text(), second.artifact.dump_text());
}

#[test]
fn standalone_file_canonical_ir_is_independent_of_parent_directory() {
    let first_root = TempSourceDir::new();
    let second_root = TempSourceDir::new();
    let first_source = first_root.write_file("standalone.va", tiny_resistor_source());
    let second_source = second_root.write_file("standalone.va", tiny_resistor_source());

    let first = VerilogACompiler::default()
        .compile_file_canonical_ir_with_metadata(&first_source, None)
        .expect("compile first standalone file");
    let second = VerilogACompiler::default()
        .compile_file_canonical_ir_with_metadata(&second_source, None)
        .expect("compile second standalone file");

    assert_eq!(first.artifact.metadata.source_package, "standalone.va");
    assert_eq!(first.artifact, second.artifact);
}

#[test]
#[should_panic(expected = "canonical IR id overflow")]
fn next_panics_on_overflow() {
    let _ = ModuleId::new(u32::MAX).next();
}

#[cfg(target_pointer_width = "64")]
#[test]
#[should_panic(expected = "canonical IR id index exceeds u32::MAX")]
fn from_usize_panics_when_index_exceeds_u32_max() {
    let _ = ModuleId::from(u32::MAX as usize + 1);
}

#[test]
fn metadata_digest_is_stable_and_hex_encoded() {
    let vectors = [
        ("", "cbf29ce484222325"),
        ("a", "af63dc4c8601ec8c"),
        ("module tiny; endmodule", "b6b5ff4fe150c2db"),
    ];

    for (text, expected) in vectors {
        assert_eq!(StableDigest::from_text(text).as_hex(), expected);
    }

    let digest = StableDigest::from_text("module tiny; endmodule");
    assert_eq!(digest.as_hex().len(), 16);
    assert_eq!(digest, StableDigest::from_text("module tiny; endmodule"));
    assert_ne!(digest, StableDigest::from_text("module other; endmodule"));

    let metadata = CanonicalMetadata::for_source("fixture", "module tiny; endmodule");
    assert_eq!(metadata.schema_version, CANONICAL_IR_SCHEMA_VERSION);
    assert_eq!(metadata.source_package.as_str(), "fixture");
    assert_eq!(metadata.source_digest.as_str(), digest.as_hex());
}

#[test]
fn canonical_hir_rejects_filter_concatenations_at_the_operand_span() {
    let source = r#"
module filter_pattern(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ laplace_nd(V(p, n), '{1.0}, '{1.0, 1.0});
endmodule
"#;
    let analyzed = analyze_fixture(source, "filter_pattern").expect("analyze fixture");
    let metadata = CanonicalMetadata::for_source("fixture", source);
    let mut hir = HirModel::from_analyzed_module(&metadata, &analyzed);
    hir.validate()
        .expect("assignment-pattern filter operands must validate");

    let numerator = hir
        .expressions
        .iter()
        .find_map(|expression| match &expression.kind {
            HirExprKind::Call { name, args } if name == "laplace_nd" => Some(args[1]),
            _ => None,
        })
        .expect("laplace numerator expression");
    let operand_span = hir.expressions[usize::from(numerator)].span;
    let HirExprKind::ArrayLiteral {
        assignment_pattern, ..
    } = &mut hir.expressions[usize::from(numerator)].kind
    else {
        panic!("expected assignment-pattern numerator");
    };
    *assignment_pattern = false;

    let diagnostics = hir
        .validate()
        .expect_err("ordinary concatenation must fail canonical HIR validation");
    assert!(diagnostics.iter().any(|diagnostic| {
        diagnostic.phase == CompilerPhase::HirValidation
            && diagnostic.span == Some(operand_span)
            && diagnostic.message.contains("ordinary concatenation")
            && diagnostic.message.contains("assignment pattern")
    }));
}

#[test]
fn hir_lowering_preserves_analyzed_module_surface() {
    let analyzed = analyze_fixture(tiny_resistor_source(), "tiny_res").expect("analyze fixture");
    let metadata = CanonicalMetadata::for_source("fixture", tiny_resistor_source());
    let hir = HirModel::from_analyzed_module(&metadata, &analyzed);

    assert_eq!(hir.module_name.as_str(), "tiny_res");
    assert_eq!(hir.ports.len(), 2);
    assert_eq!(hir.ports[0].name.as_str(), "p");
    assert_eq!(hir.ports[1].name.as_str(), "n");
    assert_eq!(hir.parameters.len(), 1);
    assert_eq!(hir.parameters[0].name.as_str(), "r");
    assert_eq!(hir.parameters[0].default, Some(1000.0));
    assert_eq!(hir.contributions.len(), 1);
    assert_eq!(hir.contributions[0].kind, HirContributionKind::Current);
    assert!(hir.validate().is_ok());
}

#[test]
fn canonical_ir_preserves_parameter_dependent_ranges() {
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(
            r#"
module canonical_dependent_range(p, n);
    inout p, n;
    electrical p, n;
    parameter real lower = 1.0;
    parameter real upper = 5.0;
    parameter real forbidden = 4.0;
    parameter real value = 3.0 from [lower:upper] exclude forbidden;
    analog I(p, n) <+ value * V(p, n);
endmodule
"#,
        )
        .expect("canonical IR");
    let range = artifact.hir.parameters[3]
        .range
        .as_ref()
        .expect("dependent range");

    assert_eq!(range.min_parameter.as_deref(), Some("lower"));
    assert_eq!(range.max_parameter.as_deref(), Some("upper"));
    assert_eq!(range.exclude_parameters, ["forbidden"]);
    assert_eq!(artifact.mir.parameters[3].range.as_ref(), Some(range));
    assert!(artifact.validate().is_ok());
}

#[test]
fn canonical_ir_preserves_multidimensional_parameter_bounds_and_direction() {
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(parameter_array_source())
        .expect("parameter-array canonical IR");
    let parameter = &artifact.hir.parameters[1];

    assert_eq!(parameter.name.as_str(), "coefficients");
    assert_eq!(parameter.dimensions.len(), 2);
    assert_eq!(artifact.mir.parameters[1].dimensions, parameter.dimensions);
    assert!(parameter.default.is_none());
    assert!(parameter.default_expr.is_some());

    let first = &parameter.dimensions[0];
    let second = &parameter.dimensions[1];
    assert!(matches!(
        &artifact.hir.expressions[usize::from(first.left.id)].kind,
        HirExprKind::Number { value, .. } if *value == 0.0
    ));
    assert!(matches!(
        &artifact.hir.expressions[usize::from(second.right.id)].kind,
        HirExprKind::Number { value, .. } if *value == 1.0
    ));
    assert!(matches!(
        &artifact.hir.expressions[usize::from(second.left.id)].kind,
        HirExprKind::Identifier { name } if name == "width"
    ));
    assert!(artifact.validate().is_ok());
    assert!(artifact.dump_text().contains("dimensions=list:2:"));
}

#[test]
fn parameter_array_values_have_executable_and_generated_storage() {
    let compiler = VerilogACompiler::default();
    let artifact = compiler
        .compile_canonical_ir(parameter_array_source())
        .expect("parameter-array canonical IR");

    let model = compiler
        .compile(parameter_array_source())
        .expect("numeric parameter arrays have executable declaration storage");
    assert!(
        model
            .parameters
            .iter()
            .any(|parameter| parameter.name == "coefficients" && parameter.is_array)
    );

    let generated = rspice_veriloga::rust_backend::RustTranspiler::default()
        .transpile(&artifact)
        .expect("generated Rust initializes numeric array storage");
    assert!(!generated.files.is_empty());
}

#[test]
fn slew_source_contract_accepts_one_to_three_arguments_and_rejects_other_arities() {
    let compiler = VerilogACompiler::default();
    for arguments in ["V(p, n)", "V(p, n), 1.0", "V(p, n), 1.0, -1.0"] {
        let source = format!(
            r#"
`include "disciplines.vams"
module slew_arity_ok(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ slew({arguments});
endmodule
"#
        );
        compiler
            .compile_canonical_ir(&source)
            .unwrap_or_else(|error| panic!("slew({arguments}) must compile: {error}"));
    }

    for arguments in ["", "V(p, n), 1.0, -1.0, 0.0"] {
        let source = format!(
            r#"
`include "disciplines.vams"
module slew_arity_bad(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ slew({arguments});
endmodule
"#
        );
        assert!(
            compiler.compile_canonical_ir(&source).is_err(),
            "slew({arguments}) must reject invalid arity"
        );
    }
}

#[test]
fn generated_checkpoint_shape_tracks_transition_sites_and_their_tolerances() {
    let shape = |body: &str| {
        let source =
            format!("module s(x,y); inout x,y; electrical x,y; analog I(y)<+{body}; endmodule");
        let artifact = VerilogACompiler::default()
            .compile_canonical_ir(&source)
            .unwrap();
        rspice_veriloga::rust_backend::RustTranspiler::default()
            .transpile(&artifact)
            .unwrap()
            .accepted_state_shape_identity
    };
    let single = "transition(V(x),0,1)";
    assert_ne!(shape("V(x)"), shape(single));
    assert_ne!(
        shape(single),
        shape("transition(V(x),0,1)+transition(-V(x),0,1)")
    );
    // Equal source spans, so the two tolerance lanes determine the order.
    let pair = "transition(V(x),0,1,1,0)+transition(-V(x),0,1,1,1)";
    let expected = shape(pair);
    assert_ne!(
        expected,
        shape("transition(V(x),0,1,1,1)+transition(-V(x),0,1,1,0)")
    );
    assert_eq!(shape(pair), expected);
}

/// A rate-limited call must own history, even when both rates are literals.
/// The real-runtime host additionally checks saturation, retry and errors.
#[test]
fn generated_rust_owns_a_stateful_slew_site_for_asymmetric_limits() {
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(
            "module generated_slew(p,n); inout p,n; electrical p,n;
             analog I(p,n)<+slew(V(p,n),1.0,-1.0); endmodule",
        )
        .unwrap();
    let device = rspice_veriloga::rust_backend::RustTranspiler::default()
        .transpile(&artifact)
        .unwrap();
    let contents = |name: &str| {
        &device
            .files
            .iter()
            .find(|file| file.relative_path == name)
            .unwrap()
            .contents
    };
    assert!(contents("state.rs").contains(".with_slew(1)"));
    assert!(contents("stamp.rs").contains("self.histories.slew[0].evaluate("));
}

/// Each fixture must reach its stateful CFG kind and emit a complete
/// generated device. The real-runtime host exercises the resulting stamps.
#[test]
fn generated_rust_emits_stateful_filters() {
    use rspice_veriloga::canonical_ir::CfgValueKind;

    type Reaches = fn(&CfgValueKind) -> bool;
    type EmittedCase = (&'static str, &'static str, Reaches);

    fn artifact_of(
        name: &str,
        expression: &str,
    ) -> rspice_veriloga::canonical_ir::CanonicalIrArtifact {
        let source = format!(
            r#"
`include "disciplines.vams"
module generated_rust_{name}(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ {expression};
endmodule
"#
        );
        VerilogACompiler::default()
            .compile_canonical_ir(&source)
            .unwrap_or_else(|error| panic!("{name} must compile to canonical IR: {error}"))
    }

    fn assert_reaches_kind(
        name: &str,
        artifact: &rspice_veriloga::canonical_ir::CanonicalIrArtifact,
        kind: fn(&CfgValueKind) -> bool,
    ) {
        let cfg = rspice_veriloga::canonical_ir::CfgModel::from_hir(&artifact.hir, &artifact.mir)
            .unwrap_or_else(|diagnostics| panic!("{name} must lower to a CFG: {diagnostics:?}"));
        assert!(
            cfg.function.values.iter().any(|value| kind(&value.kind)),
            "{name} must reach its own canonical kind"
        );
    }

    // The integrators the backend keeps history for. `idtmod` was refused here
    // until the generated circular integrators landed; the refusal is gone and
    // this is what says so.
    //
    // `idt` is written with its initial condition: the one-argument form is
    // given a solver equation by semantic lowering rather than an integrator
    // node, so it never reaches the kind this row is about.
    let emitted: [EmittedCase; 9] = [
        (
            "transition",
            "transition(V(p,n),0.0,2e-9,1e-9,1e-12)",
            |kind| matches!(kind, CfgValueKind::Transition { .. }),
        ),
        ("slew", "1.0e-3 * slew(V(p, n),1.0e6)", |kind| {
            matches!(kind, CfgValueKind::Slew { .. })
        }),
        ("idt", "1.0e-3 * idt(V(p, n), 0.0)", |kind| {
            matches!(kind, CfgValueKind::Idt { .. })
        }),
        (
            "idtmod",
            "1.0e-3 * idtmod(V(p, n), 0.0, 1.0, -0.5)",
            |kind| matches!(kind, CfgValueKind::IdtMod { .. }),
        ),
        (
            "laplace_nd",
            "1.0e-3 * laplace_nd(V(p, n), '{1.0, 0.5}, '{1.0, 0.25})",
            |kind| matches!(kind, CfgValueKind::Laplace { .. }),
        ),
        (
            "laplace_zp",
            "1.0e-3 * laplace_zp(V(p, n), '{0.0, 0.0}, '{-1.0e6, 0.0})",
            |kind| matches!(kind, CfgValueKind::Laplace { .. }),
        ),
        (
            "zi_nd",
            "1.0e-3 * zi_nd(V(p, n), '{1.0}, '{1.0, 1.0}, 1.0e-9)",
            |kind| matches!(kind, CfgValueKind::Zi { .. }),
        ),
        (
            "zi_zp",
            "1.0e-3 * zi_zp(V(p, n), '{0.0, 0.0}, '{0.5, 0.0}, 1.0e-9)",
            |kind| matches!(kind, CfgValueKind::Zi { .. }),
        ),
        ("absdelay", "1.0e-3 * absdelay(V(p, n), 1.0e-9)", |kind| {
            matches!(kind, CfgValueKind::AbsDelay { .. })
        }),
    ];
    for (name, expression, kind) in emitted {
        let artifact = artifact_of(name, expression);
        assert_reaches_kind(name, &artifact, kind);
        rspice_veriloga::rust_backend::RustTranspiler::default()
            .transpile(&artifact)
            .unwrap_or_else(|error| {
                panic!("{name} must be emitted by the direct Rust backend: {error}")
            });
    }
}

/// An analog event takes effect at its instant: the point that finds it
/// solves the left limit and its body runs once at the accepted solution. The
/// direct generated-Rust backend would run the body inside the trial that
/// finds it, so it refuses each event control by name rather than emit a
/// device that silently differs from the interpreter and the native routes.
#[test]
fn generated_rust_refuses_analog_events_by_name() {
    use rspice_veriloga::canonical_ir::CfgValueKind;

    /// Spelling, event statement, the canonical kind it must reach.
    type EventCase = (&'static str, &'static str, fn(&CfgValueKind) -> bool);
    let cases: [EventCase; 3] = [
        ("cross", "@(cross(V(p, n), 1)) s = 1.0;", |kind| {
            matches!(kind, CfgValueKind::Cross { .. })
        }),
        ("above", "@(above(V(p, n) - 0.5)) s = 1.0;", |kind| {
            matches!(kind, CfgValueKind::Above { .. })
        }),
        ("timer", "@(timer(1.0e-9)) s = 1.0;", |kind| {
            matches!(kind, CfgValueKind::Timer { .. })
        }),
    ];
    for (name, event, kind) in cases {
        let source = format!(
            r#"
`include "disciplines.vams"
module generated_rust_{name}_event(p, n);
    inout p, n;
    electrical p, n;
    real s;
    analog begin
        {event}
        I(p, n) <+ s * V(p, n);
    end
endmodule
"#
        );
        let artifact = VerilogACompiler::default()
            .compile_canonical_ir(&source)
            .unwrap_or_else(|error| panic!("{name} must compile to canonical IR: {error}"));
        let cfg = rspice_veriloga::canonical_ir::CfgModel::from_hir(&artifact.hir, &artifact.mir)
            .unwrap_or_else(|diagnostics| panic!("{name} must lower to a CFG: {diagnostics:?}"));
        assert!(
            cfg.function.values.iter().any(|value| kind(&value.kind)),
            "{name} must reach its own canonical kind"
        );
        let error = rspice_veriloga::rust_backend::RustTranspiler::default()
            .transpile(&artifact)
            .err()
            .unwrap_or_else(|| {
                panic!("a {name} event must not be emitted by the direct Rust backend")
            });
        assert!(
            error.kind == rspice_veriloga::rust_backend::RustBackendErrorKind::Unsupported,
            "{name}: error={error:?}"
        );
        let expected = format!("the {name} event control");
        assert!(
            error.message.contains(&expected) && error.message.contains("at its instant"),
            "{name}: error={error:?} does not name `{expected}`"
        );
    }
}

#[test]
fn generated_rust_supports_stateless_slew_passthrough() {
    let source = r#"
`include "disciplines.vams"
module generated_rust_slew_passthrough(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ slew(V(p, n));
endmodule
"#;
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(source)
        .expect("compile stateless slew canonical IR");
    rspice_veriloga::rust_backend::RustTranspiler::default()
        .transpile(&artifact)
        .expect("one-argument slew call must transpile as its input");
}

#[test]
fn canonical_parameter_array_contract_rejects_matching_default_and_metadata_tampering() {
    assert_matching_parameter_array_tamper_rejected(
        parameter_array_source(),
        1,
        "must not carry a folded scalar default",
        |hir, mir| {
            hir.parameters[1].default = Some(1.0);
            mir.parameters[1].default = Some(1.0);
        },
    );

    assert_matching_parameter_array_tamper_rejected(
        parameter_array_source(),
        1,
        "requires a constant assignment-pattern default",
        |hir, mir| {
            hir.parameters[1].default_expr = None;
            mir.parameters[1].default_expr = None;
        },
    );

    assert_matching_parameter_array_tamper_rejected(
        parameter_array_source(),
        1,
        "must have real or integer elements",
        |hir, mir| {
            hir.parameters[1].value_type = CanonicalValueType::String;
            mir.parameters[1].value_type = CanonicalValueType::String;
        },
    );

    let scalar_range = HirParamRange {
        min: Some(0.0),
        max: Some(1.0),
        min_parameter: None,
        max_parameter: None,
        min_expression: None,
        max_expression: None,
        min_exclusive: false,
        max_exclusive: false,
        exclude: Vec::new(),
        exclude_parameters: Vec::new(),
        exclude_expressions: Vec::new(),
        min_text: None,
        max_text: None,
        exclude_texts: Vec::new(),
        intervals: Vec::new(),
        interval_texts: Vec::new(),
    };
    assert_matching_parameter_array_tamper_rejected(
        parameter_array_source(),
        1,
        "may not carry scalar range metadata",
        move |hir, mir| {
            hir.parameters[1].range = Some(scalar_range.clone());
            mir.parameters[1].range = Some(scalar_range);
        },
    );
}

#[test]
fn parameter_array_instance_values_cannot_determine_shape_or_hide_bad_dependencies() {
    let source = "module m(p); inout p; electrical p;
        parameter real t=$temperature;
        parameter real a[0:0]='{2*t};
        analog I(p)<+a[0]; endmodule";
    assert_matching_parameter_array_tamper_rejected(
        source,
        1,
        "requires a declaration-time integer",
        |hir, mir| {
            for expr in [
                &mut hir.expressions[usize::from(hir.parameters[1].dimensions[0].left.id)],
                &mut mir.expressions[usize::from(mir.parameters[1].dimensions[0].left.id)],
            ] {
                expr.kind = HirExprKind::Identifier { name: "t".into() };
            }
        },
    );
    assert_matching_parameter_array_tamper_rejected(
        source,
        1,
        "is not an earlier scalar parameter",
        |hir, mir| {
            for (nodes, root) in [
                (
                    &mut hir.expressions,
                    hir.parameters[1].default_expr.as_ref().unwrap().id,
                ),
                (
                    &mut mir.expressions,
                    mir.parameters[1].default_expr.as_ref().unwrap().id,
                ),
            ] {
                let HirExprKind::ArrayLiteral { elements, .. } = &nodes[usize::from(root)].kind
                else {
                    panic!("expected array default");
                };
                let HirExprKind::Binary { left, .. } = nodes[usize::from(elements[0])].kind else {
                    panic!("expected product");
                };
                nodes[usize::from(left)].kind = HirExprKind::Identifier {
                    name: "missing".into(),
                };
            }
        },
    );
}

#[test]
fn canonical_parameter_array_contract_rejects_matching_expression_and_shape_tampering() {
    assert_matching_parameter_array_tamper_rejected(
        parameter_array_source(),
        1,
        "default must be an assignment pattern",
        |hir, mir| {
            let hir_default = hir.parameters[1]
                .default_expr
                .as_ref()
                .expect("array default")
                .id;
            let mir_default = mir.parameters[1]
                .default_expr
                .as_ref()
                .expect("array default")
                .id;
            let HirExprKind::ArrayLiteral {
                assignment_pattern, ..
            } = &mut hir.expressions[usize::from(hir_default)].kind
            else {
                panic!("expected HIR assignment pattern");
            };
            *assignment_pattern = false;
            let HirExprKind::ArrayLiteral {
                assignment_pattern, ..
            } = &mut mir.expressions[usize::from(mir_default)].kind
            else {
                panic!("expected MIR assignment pattern");
            };
            *assignment_pattern = false;
        },
    );

    assert_matching_parameter_array_tamper_rejected(
        parameter_array_source(),
        1,
        "does not resolve to a finite signed 64-bit integer",
        |hir, mir| {
            let hir_bound = hir.parameters[1].dimensions[0].left.id;
            let mir_bound = mir.parameters[1].dimensions[0].left.id;
            let HirExprKind::Number { value, raw } =
                &mut hir.expressions[usize::from(hir_bound)].kind
            else {
                panic!("expected numeric HIR bound");
            };
            *value = 0.5;
            *raw = "0.5".into();
            let HirExprKind::Number { value, raw } =
                &mut mir.expressions[usize::from(mir_bound)].kind
            else {
                panic!("expected numeric MIR bound");
            };
            *value = 0.5;
            *raw = "0.5".into();
        },
    );

    assert_matching_parameter_array_tamper_rejected(
        parameter_array_source(),
        1,
        "dimension 1 has 1 elements; expected 2",
        |hir, mir| {
            let hir_default = hir.parameters[1]
                .default_expr
                .as_ref()
                .expect("array default")
                .id;
            let mir_default = mir.parameters[1]
                .default_expr
                .as_ref()
                .expect("array default")
                .id;
            let HirExprKind::ArrayLiteral { elements, .. } =
                &mut hir.expressions[usize::from(hir_default)].kind
            else {
                panic!("expected HIR assignment pattern");
            };
            elements.pop();
            let HirExprKind::ArrayLiteral { elements, .. } =
                &mut mir.expressions[usize::from(mir_default)].kind
            else {
                panic!("expected MIR assignment pattern");
            };
            elements.pop();
        },
    );
}

#[test]
fn canonical_parameter_array_safety_rejects_deep_shared_constant_dag_with_bounded_diagnostic() {
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(parameter_array_source())
        .expect("valid parameter-array canonical IR");
    let CanonicalIrArtifact {
        metadata,
        mut hir,
        mut mir,
        ..
    } = artifact;
    install_deep_shared_parameter_array_bound(&mut hir, &mut mir, 130);

    let diagnostics = CanonicalIrArtifact::from_parts(metadata, hir, mir)
        .expect_err("over-deep shared constant DAG must fail closed");
    assert!(
        diagnostics.iter().any(|diagnostic| {
            diagnostic
                .message
                .contains("constant expression depth exceeds the safety limit of 128")
        }),
        "unexpected diagnostics: {diagnostics:#?}"
    );
}

#[test]
fn canonical_parameter_array_contract_checks_scalar_defaults_with_indexed_reads() {
    let source = r#"
module chained(p);
    inout p; electrical p;
    parameter integer slot = 2;
    parameter real samples[3:2] = '{9,1.5};
    parameter integer q = samples[slot];
    parameter real coeff[0:1] = '{q,0};
    analog I(p) <+ V(p)*coeff[0];
endmodule"#;
    assert_matching_parameter_array_tamper_rejected(
        source,
        2,
        "scalar parameter 'q' folded default 77 contradicts its default expression value 2",
        |hir, mir| {
            hir.parameters[2].default = Some(77.);
            mir.parameters[2].default = Some(77.);
        },
    );
}

#[test]
fn canonical_parameter_array_safety_rejects_contradictory_folded_scalar_default() {
    assert_matching_parameter_array_tamper_rejected(
        parameter_array_source(),
        0,
        "scalar parameter 'width' folded default 3 contradicts its default expression value 2",
        |hir, mir| {
            hir.parameters[0].default = Some(3.0);
            mir.parameters[0].default = Some(3.0);
        },
    );
}

#[test]
fn canonical_parameter_array_safety_rejects_rounded_integer_literal_payload() {
    assert_matching_parameter_array_tamper_rejected(
        integer_parameter_array_source(),
        0,
        "resolves to 9007199254740993, which is not represented exactly",
        |hir, mir| {
            let hir_default = hir.parameters[0]
                .default_expr
                .as_ref()
                .expect("integer array default")
                .id;
            let mir_default = mir.parameters[0]
                .default_expr
                .as_ref()
                .expect("integer array default")
                .id;
            let HirExprKind::ArrayLiteral {
                elements: hir_elements,
                ..
            } = &hir.expressions[usize::from(hir_default)].kind
            else {
                panic!("expected HIR assignment pattern");
            };
            let hir_element = hir_elements[0];
            let HirExprKind::ArrayLiteral {
                elements: mir_elements,
                ..
            } = &mir.expressions[usize::from(mir_default)].kind
            else {
                panic!("expected MIR assignment pattern");
            };
            let mir_element = mir_elements[0];
            hir.expressions[usize::from(hir_element)].kind = HirExprKind::Number {
                value: 9_007_199_254_740_992.0,
                raw: "54'h20_0000_0000_0001".into(),
            };
            mir.expressions[usize::from(mir_element)].kind = HirExprKind::Number {
                value: 9_007_199_254_740_992.0,
                raw: "54'h20_0000_0000_0001".into(),
            };
        },
    );
}

#[test]
fn canonical_parameter_array_contract_rejects_fractional_integer_elements() {
    assert_matching_parameter_array_tamper_rejected(
        integer_parameter_array_source(),
        0,
        "invalid Integer element value 1.5",
        |hir, mir| {
            let hir_default = hir.parameters[0]
                .default_expr
                .as_ref()
                .expect("integer array default")
                .id;
            let mir_default = mir.parameters[0]
                .default_expr
                .as_ref()
                .expect("integer array default")
                .id;
            let HirExprKind::ArrayLiteral {
                elements: hir_elements,
                ..
            } = &hir.expressions[usize::from(hir_default)].kind
            else {
                panic!("expected HIR assignment pattern");
            };
            let hir_element = hir_elements[0];
            let HirExprKind::ArrayLiteral {
                elements: mir_elements,
                ..
            } = &mir.expressions[usize::from(mir_default)].kind
            else {
                panic!("expected MIR assignment pattern");
            };
            let mir_element = mir_elements[0];
            let HirExprKind::Number { value, raw } =
                &mut hir.expressions[usize::from(hir_element)].kind
            else {
                panic!("expected numeric HIR element");
            };
            *value = 1.5;
            *raw = "1.5".into();
            let HirExprKind::Number { value, raw } =
                &mut mir.expressions[usize::from(mir_element)].kind
            else {
                panic!("expected numeric MIR element");
            };
            *value = 1.5;
            *raw = "1.5".into();
        },
    );
}

#[test]
fn canonical_parameter_array_contract_rejects_numeric_payload_tampering() {
    assert_matching_parameter_array_tamper_rejected(
        parameter_array_source(),
        1,
        "integer literal raw text '0' resolves to 0, which is not represented exactly by stored value 0.5",
        |hir, mir| {
            let hir_bound = hir.parameters[1].dimensions[0].left.id;
            let mir_bound = mir.parameters[1].dimensions[0].left.id;
            let HirExprKind::Number { value, .. } =
                &mut hir.expressions[usize::from(hir_bound)].kind
            else {
                panic!("expected numeric HIR bound");
            };
            *value = 0.5;
            let HirExprKind::Number { value, .. } =
                &mut mir.expressions[usize::from(mir_bound)].kind
            else {
                panic!("expected numeric MIR bound");
            };
            *value = 0.5;
        },
    );
}

#[test]
#[cfg(feature = "wasm-jit")]
fn shared_wasm_plan_gate_rejects_parameter_arrays_before_scalar_model_lowering() {
    let compiler = VerilogACompiler::default();
    let artifact = compiler
        .compile_canonical_ir(parameter_array_source())
        .expect("valid parameter-array canonical IR");
    let mut scalar_model = compiler
        .compile(
            r#"
module parameter_array_metadata(p, n);
    inout p, n;
    electrical p, n;
    parameter integer width = 2;
    parameter real coefficients = width + 0.0;
    analog I(p, n) <+ 0.0;
endmodule
"#,
        )
        .expect("scalar model used to probe executable gate");
    scalar_model.source_digest = artifact.metadata.source_digest.clone();

    // c4803e791 gave parameter arrays an executable ABI and replaced the
    // blanket "array-valued executable ABI" refusal with a storage-metadata
    // contract: a model that compiled `coefficients` as a scalar must still
    // be refused against an artifact that declares it an array.
    let qualification_error =
        rspice_veriloga::wasm_jit::qualify_model_plan(&scalar_model, &artifact)
            .expect_err("wasm qualification must reject a scalar model of a parameter array");
    assert!(
        qualification_error
            .to_string()
            .contains("array storage metadata does not match compiled parameter metadata"),
        "unexpected qualification error: {qualification_error}"
    );

    let emission_error =
        rspice_veriloga::wasm_jit::compile_model_value_module(&scalar_model, &artifact)
            .expect_err("wasm emission must reject a scalar model of a parameter array");
    assert!(
        emission_error
            .to_string()
            .contains("array storage metadata does not match compiled parameter metadata"),
        "unexpected emission error: {emission_error}"
    );
}

#[test]
fn hierarchy_rewrites_parameter_array_bounds_in_child_scope_and_overrides_in_parent_scope() {
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir_module(
            r#"
module parameter_array_child(p, n);
    inout p, n;
    electrical p, n;
    parameter integer width = 2;
    parameter real taps[width:1] = '{1.0, 2.0};
    analog I(p, n) <+ 0.0;
endmodule

module parameter_array_parent(p, n);
    inout p, n;
    electrical p, n;
    parameter integer selected_width = 3;
    parameter_array_child #(
        .width(selected_width),
        .taps('{1.0, 2.0, 3.0})
    ) child(p, n);
endmodule
"#,
            Some("parameter_array_parent"),
        )
        .expect("hierarchical parameter-array canonical IR");

    let taps = artifact
        .hir
        .parameters
        .iter()
        .find(|parameter| parameter.name.ends_with("_taps"))
        .expect("flattened child array parameter");
    let width = artifact
        .hir
        .parameters
        .iter()
        .find(|parameter| !parameter.is_public && parameter.name.ends_with("_width"))
        .expect("flattened child width parameter");
    let bound = &artifact.hir.expressions[usize::from(taps.dimensions[0].left.id)].kind;
    assert!(matches!(
        bound,
        HirExprKind::Identifier { name } if name == &width.name
    ));
    // `width` sizes `taps`' storage. Since c4803e791 parameter-array bounds
    // size checked storage, which (c6adb4c1d) binds the parameters they read
    // to elaboration, and 6d476b5dc specializes an elaboration-bound child input
    // before flattening: its override is fixed to the elaborated value rather
    // than left as a symbolic read of `selected_width`. The parent input is
    // bound too, so changing it goes through source specialization.
    let width_override = width.default_expr.as_ref().expect("child width override");
    assert!(matches!(
        &artifact.hir.expressions[usize::from(width_override.id)].kind,
        HirExprKind::Number { value, .. } if *value == 3.0
    ));
    assert_eq!(width.elaboration_value, Some(3.0));
    let selected_width = artifact
        .hir
        .parameters
        .iter()
        .find(|parameter| parameter.name == "selected_width")
        .expect("parent width parameter");
    assert_eq!(selected_width.elaboration_value, Some(3.0));
    let taps_override = taps.default_expr.as_ref().expect("child array override");
    assert!(matches!(
        &artifact.hir.expressions[usize::from(taps_override.id)].kind,
        HirExprKind::ArrayLiteral { .. }
    ));
}

#[test]
fn canonical_ir_preserves_computed_parameter_ranges() {
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(
            r#"
module canonical_computed_range(p, n);
    inout p, n;
    electrical p, n;
    parameter real lower = 1.0;
    parameter real upper = 5.0;
    parameter real scale = 2.0;
    parameter real offset = 1.0;
    parameter real value = 8.0 from [lower:upper * scale + offset]
        exclude lower + offset;
    analog I(p, n) <+ value * V(p, n);
endmodule
"#,
        )
        .expect("canonical IR");
    let range = artifact.hir.parameters[4]
        .range
        .as_ref()
        .expect("computed range");

    assert_eq!(range.min_parameter.as_deref(), Some("lower"));
    assert!(range.max_expression.is_some());
    assert_eq!(range.exclude_expressions.len(), 1);
    assert_eq!(artifact.mir.parameters[4].range.as_ref(), Some(range));
    assert!(artifact.validate().is_ok());
}

#[test]
fn mir_lowering_makes_contributions_explicit_equations() {
    let mir = lower_tiny_resistor_mir();

    assert_eq!(mir.module_name.as_str(), "tiny_res");
    assert_eq!(mir.nodes.len(), 2);
    assert_eq!(mir.nodes[0].name.as_str(), "p");
    assert_eq!(mir.nodes[0].id, NodeId::new(0));
    assert!(mir.nodes[0].is_external);
    assert_eq!(mir.nodes[1].name.as_str(), "n");
    assert_eq!(mir.nodes[1].id, NodeId::new(1));
    assert!(mir.nodes[1].is_external);

    assert_eq!(mir.equations.len(), 1);
    assert_eq!(mir.equations[0].id, EquationId::new(0));
    assert_eq!(mir.equations[0].contribution, ContributionId::new(0));
    assert_eq!(mir.equations[0].kind, MirEquationKind::Current);
    assert_eq!(mir.equations[0].branch.label.as_str(), "p,n");
    assert_eq!(mir.equations[0].branch.declared_name.as_deref(), None);
    assert_eq!(mir.equations[0].branch.pos_node, Some(NodeId::new(0)));
    assert_eq!(mir.equations[0].branch.neg_node, Some(NodeId::new(1)));
    assert!(
        mir.equations[0]
            .active_domains
            .contains(&MirAnalysisDomain::Dc)
    );
    assert!(mir.validate().is_ok());
}

#[test]
fn artifact_dump_is_deterministic_and_contains_phase_summaries() {
    let (metadata, hir, mir) = lower_tiny_resistor_parts();

    let artifact = CanonicalIrArtifact::from_parts(metadata, hir, mir).expect("build artifact");
    let first = artifact.dump_text();
    let second = artifact.dump_text();

    assert_eq!(first, second);
    assert!(first.contains("canonical-veriloga-ir"));
    assert!(first.contains(&format!("schema_version={CANONICAL_IR_SCHEMA_VERSION}")));
    assert!(first.contains("source_package=fixture"));
    assert!(first.contains("source_digest="));
    assert!(first.contains("source_identity="));
    assert!(first.contains("compiler_version="));
    assert!(first.contains("hir_digest="));
    assert!(first.contains("mir_digest="));
    assert!(!first.contains("direct_zi_sites"));
    assert!(first.contains("hir module=tiny_res ports=2 parameters=1 contributions=1"));
    assert!(first.contains("mir nodes=2 equations=1"));
}

#[test]
fn canonical_ir_preserves_verilog_declared_parameter_scope() {
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(
            r#"
module scoped_parameters(p, n);
    inout p, n;
    electrical p, n;
    parameter real model_gain = 2.0;
    (* type = "instance" *) parameter real width = 1.0e-6;
    (* TYPE = "MODEL" *) parameter real explicit_model = 3.0;
    analog I(p, n) <+ model_gain * width * explicit_model * V(p, n);
endmodule
"#,
        )
        .expect("parameter scopes compile");

    let expected = [
        ParameterScope::Model,
        ParameterScope::Instance,
        ParameterScope::Model,
    ];
    assert_eq!(
        artifact
            .hir
            .parameters
            .iter()
            .map(|parameter| parameter.scope)
            .collect::<Vec<_>>(),
        expected
    );
    assert_eq!(
        artifact
            .mir
            .parameters
            .iter()
            .map(|parameter| parameter.scope)
            .collect::<Vec<_>>(),
        expected
    );
    assert!(artifact.validate().is_ok());
}

/// Every parameter is per instance in the LRM, so a model parameter whose
/// default reads instance geometry resolves that default per instance when
/// the card leaves it unset; the values are pinned in parameter_validation.
#[test]
fn model_parameter_defaults_may_read_instance_geometry() {
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(
            r#"
module geometry_default(p, n);
    inout p, n;
    electrical p, n;
    (* type = "instance" *) parameter real width = 1.0e-6;
    parameter real model_gain = width * 2.0;
    analog I(p, n) <+ model_gain * V(p, n);
endmodule
"#,
        )
        .expect("a model default may read an instance parameter");
    let gain = artifact
        .mir
        .parameters
        .iter()
        .find(|parameter| parameter.name == "model_gain")
        .expect("model_gain is a parameter");
    assert_eq!(gain.scope, ParameterScope::Model);
    assert!(gain.default_expr.is_some(), "{gain:?}");
    assert!(artifact.validate().is_ok());
}

#[test]
fn model_parameter_ranges_may_reference_instance_geometry() {
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(
            r#"
module scoped_range(p, n);
    inout p, n;
    electrical p, n;
    (* type = "instance" *) parameter real length = 1.0e-6;
    parameter real lateral_offset = 0.0 from [-inf:length);
    analog I(p, n) <+ lateral_offset * V(p, n);
endmodule
"#,
        )
        .expect("instance-dependent validation bounds preserve model scope");

    assert_eq!(artifact.mir.parameters[1].scope, ParameterScope::Model);
}

#[test]
fn parameter_scope_rejects_unknown_type_attributes() {
    let error = VerilogACompiler::default()
        .compile_canonical_ir(
            r#"
module invalid_type(p, n);
    inout p, n;
    electrical p, n;
    (* type = "global" *) parameter real gain = 1.0;
    analog I(p, n) <+ gain * V(p, n);
endmodule
"#,
        )
        .expect_err("unknown parameter storage scope must not be guessed");
    assert!(
        error
            .to_string()
            .contains("has the type attribute \"global\""),
        "{error}"
    );
}

#[test]
fn artifact_validation_rejects_mismatched_parts() {
    assert_artifact_rejections(&[
        (
            "mismatched module names",
            lower_tiny_resistor_parts,
            |(_, _, mir)| mir.module_name = "other_module".into(),
            CompilerPhase::Artifact,
            "module names must match",
        ),
        (
            "metadata feature flag mismatch",
            lower_tiny_resistor_parts,
            |(metadata, _, _)| metadata.feature_flags.push("artifact-only".into()),
            CompilerPhase::Artifact,
            "feature_flags",
        ),
        // An unsupported schema fails closed even when both versions agree.
        (
            "schema below the supported version",
            lower_tiny_resistor_parts,
            |(metadata, hir, _)| {
                metadata.schema_version = metadata.schema_version.checked_add_signed(-1).unwrap();
                hir.schema_version = metadata.schema_version;
            },
            CompilerPhase::Artifact,
            "unsupported canonical IR schema_version",
        ),
        (
            "schema above the supported version",
            lower_tiny_resistor_parts,
            |(metadata, hir, _)| {
                metadata.schema_version = metadata.schema_version.checked_add_signed(1).unwrap();
                hir.schema_version = metadata.schema_version;
            },
            CompilerPhase::Artifact,
            "unsupported canonical IR schema_version",
        ),
        (
            "HIR/MIR parameter mismatch",
            lower_tiny_resistor_parts,
            |(_, _, mir)| mir.parameters[0].name = "conductance".into(),
            CompilerPhase::Artifact,
            "parameter 0",
        ),
        (
            "HIR/MIR parameter dimension mismatch",
            || {
                let artifact = parameter_array_artifact();
                (artifact.metadata, artifact.hir, artifact.mir)
            },
            |(_, _, mir)| mir.parameters[1].dimensions[0].span.end += 1,
            CompilerPhase::Artifact,
            "parameter 1",
        ),
        (
            "HIR/MIR equation expression mismatch",
            lower_tiny_resistor_parts,
            |(_, _, mir)| mir.equations[0].expression.span.end += 1,
            CompilerPhase::Artifact,
            "equation 0 expression",
        ),
        (
            "HIR/MIR ground node mismatch",
            || lower_fixture_parts(ground_alias_source(), "ground_alias"),
            |(_, _, mir)| {
                assert!(mir.validate().is_ok());
                mir.ground_nodes = vec!["different_ground".into()];
                assert!(mir.validate().is_ok());
            },
            CompilerPhase::Artifact,
            "ground nodes",
        ),
        (
            "invalid child IR",
            lower_tiny_resistor_parts,
            |(_, _, mir)| mir.equations[0].active_domains.clear(),
            CompilerPhase::MirValidation,
            "",
        ),
    ]);
}

#[test]
fn canonical_parameter_array_safety_stale_schema_short_circuits_hostile_children() {
    for (stale_hir, expected) in [
        (false, "unsupported canonical IR schema_version"),
        (true, "unsupported HIR schema_version"),
    ] {
        let artifact = VerilogACompiler::default()
            .compile_canonical_ir(parameter_array_source())
            .expect("valid parameter-array canonical IR");
        let CanonicalIrArtifact {
            mut metadata,
            mut hir,
            mut mir,
            noise_sources,
            ..
        } = artifact;
        install_deep_shared_parameter_array_bound(&mut hir, &mut mir, 130);
        if stale_hir {
            hir.schema_version += 1;
        } else {
            metadata.schema_version += 1;
        }

        let diagnostics =
            CanonicalIrArtifact::from_parts_with_noise_plan(metadata, hir, mir, noise_sources)
                .expect_err("stale schema must fail before hostile child traversal");
        assert_eq!(
            diagnostics.len(),
            1,
            "unexpected diagnostics: {diagnostics:#?}"
        );
        assert_eq!(diagnostics[0].phase, CompilerPhase::Artifact);
        assert!(
            diagnostics[0].message.contains(expected),
            "unexpected diagnostic: {diagnostics:#?}"
        );
        assert!(!diagnostics[0].message.contains("constant expression depth"));
    }
}

#[test]
fn parameter_dimension_direction_changes_canonical_digest() {
    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(parameter_array_source())
        .expect("parameter-array canonical IR");
    let mut hir = artifact.hir.clone();
    let mut mir = artifact.mir.clone();
    {
        let dimension = &mut hir.parameters[1].dimensions[0];
        std::mem::swap(&mut dimension.left, &mut dimension.right);
    }
    {
        let dimension = &mut mir.parameters[1].dimensions[0];
        std::mem::swap(&mut dimension.left, &mut dimension.right);
    }

    let reversed = CanonicalIrArtifact::from_parts(artifact.metadata.clone(), hir, mir)
        .expect("reversed direction remains structurally valid");

    assert_ne!(artifact.hir_digest, reversed.hir_digest);
    assert_ne!(artifact.mir_digest, reversed.mir_digest);
}

#[test]
fn artifact_validate_rejects_stale_digest_and_dump_recomputes_digest() {
    let (metadata, hir, mir) = lower_tiny_resistor_parts();
    let mut artifact = CanonicalIrArtifact::from_parts(metadata, hir, mir).expect("build artifact");
    let expected_digest = artifact.hir_digest.clone();
    artifact.hir_digest = "bogus".into();

    let diagnostics = artifact.validate().expect_err("stale digest must fail");

    assert!(diagnostics.iter().any(|diagnostic| {
        diagnostic.phase == CompilerPhase::Artifact && diagnostic.message.contains("hir_digest")
    }));
    let dump = artifact.dump_text();
    assert!(dump.contains(&format!("hir_digest={expected_digest}")));
    assert!(!dump.contains("hir_digest=bogus"));
}

#[test]
fn artifact_digest_encoding_distinguishes_delimited_alias_lists() {
    let (metadata, mut hir, _) = lower_tiny_resistor_parts();
    hir.parameters[0].aliases = vec!["a,b".into()];
    let mir = MirModel::from_hir(&hir).expect("lower comma alias MIR");
    let comma_alias = CanonicalIrArtifact::from_parts(metadata.clone(), hir, mir)
        .expect("build comma alias artifact");

    let (_, mut hir, _) = lower_tiny_resistor_parts();
    hir.parameters[0].aliases = vec!["a".into(), "b".into()];
    let mir = MirModel::from_hir(&hir).expect("lower split alias MIR");
    let split_alias =
        CanonicalIrArtifact::from_parts(metadata, hir, mir).expect("build split alias artifact");

    assert_ne!(comma_alias.hir_digest, split_alias.hir_digest);
    assert_ne!(comma_alias.mir_digest, split_alias.mir_digest);
}

#[test]
fn artifact_digests_distinguish_same_count_ir_content() {
    let (metadata, hir, mir) = lower_tiny_resistor_parts();
    let baseline = CanonicalIrArtifact::from_parts(metadata.clone(), hir.clone(), mir.clone())
        .expect("build baseline artifact");
    let mut changed_hir = hir;
    changed_hir.ports[0].direction = PortDirection::Output;
    let changed = CanonicalIrArtifact::from_parts(metadata, changed_hir, mir)
        .expect("build changed artifact");

    assert_ne!(baseline.hir_digest, changed.hir_digest);
    assert_eq!(baseline.mir_digest, changed.mir_digest);
}

#[test]
fn mir_validation_rejects_malformed_models() {
    assert_rejections(
        MirModel::validate,
        &[
            (
                "equations referencing removed nodes",
                lower_tiny_resistor_mir,
                |mir| mir.nodes.clear(),
                &["MIR unknown branch access node"],
            ),
            (
                "non-dense node and equation ids",
                lower_tiny_resistor_mir,
                |mir| {
                    mir.nodes[1].id = NodeId::new(9);
                    mir.equations[0].id = EquationId::new(3);
                },
                &[
                    "MIR node IDs must be dense",
                    "MIR equation IDs must be dense",
                ],
            ),
            (
                "equation with empty active domains",
                lower_tiny_resistor_mir,
                |mir| mir.equations[0].active_domains.clear(),
                &["must have at least one active domain"],
            ),
            (
                "equation contribution out of range",
                lower_tiny_resistor_mir,
                |mir| mir.equations[0].contribution = ContributionId::new(42),
                &["contribution ContributionId(42) must match equation id EquationId(0)"],
            ),
            (
                "duplicate contribution refs",
                || lower_fixture_parts(internal_node_source(), "has_mid").2,
                |mir| {
                    assert_eq!(mir.equations.len(), 2);
                    mir.equations[1].contribution = ContributionId::new(0);
                },
                &["contribution ContributionId(0) must match equation id EquationId(1)"],
            ),
            (
                "parameter alias name collision",
                lower_tiny_resistor_mir,
                |mir| {
                    mir.parameters[0].aliases.push("other".into());
                    let mut other = mir.parameters[0].clone();
                    other.id = ParamId::new(1);
                    other.name = "other".into();
                    other.aliases.clear();
                    mir.parameters.push(other);
                },
                &["parameter alias 'other' collides with parameter name"],
            ),
            (
                "equation expression ref out of range",
                lower_tiny_resistor_mir,
                |mir| mir.equations[0].expression.id = ExprId::from(mir.expressions.len()),
                &["equation 0 expression id ExprId"],
            ),
            (
                "equation expression kind mismatch",
                lower_tiny_resistor_mir,
                |mir| mir.equations[0].expression.kind = "identifier".into(),
                &["equation 0 expression kind 'identifier' does not match 'binary'"],
            ),
            (
                "parameter default expr out of range",
                lower_tiny_resistor_mir,
                |mir| {
                    let default_expr = mir.parameters[0]
                        .default_expr
                        .as_mut()
                        .expect("tiny resistor parameter default expr");
                    default_expr.id = ExprId::from(mir.expressions.len());
                },
                &["parameter 'r' default id ExprId"],
            ),
            (
                "missing branch unknown table",
                shared_branch_unknown_mir,
                |mir| mir.branch_unknowns.clear(),
                &["branch unknown BranchUnknownId(0) is out of range"],
            ),
            (
                "missing branch unknown link",
                shared_branch_unknown_mir,
                |mir| mir.equations[2].branch_unknown = None,
                &["branch unknown presence does not match Potential"],
            ),
            (
                "branch unknown link to a different physical branch",
                shared_branch_unknown_mir,
                |mir| mir.equations[2].branch_unknown = Some(BranchUnknownId::new(1)),
                &["references a different physical branch"],
            ),
            (
                "branch unknown representative after its first contribution",
                shared_branch_unknown_mir,
                |mir| mir.branch_unknowns[0].equation = EquationId::new(2),
                &["representative must be its first contribution"],
            ),
            (
                "duplicate solver unknown for one physical branch",
                shared_branch_unknown_mir,
                |mir| {
                    let mut extra = mir.branch_unknowns[0].clone();
                    extra.id = BranchUnknownId::new(2);
                    extra.equation = EquationId::new(2);
                    mir.branch_unknowns.push(extra);
                    mir.equations[2].branch_unknown = Some(BranchUnknownId::new(2));
                },
                &["duplicate solver unknown for physical branch"],
            ),
            (
                "non-dense branch unknown id",
                named_branch_mir,
                |mir| mir.branch_unknowns[0].id = BranchUnknownId::new(7),
                &["MIR branch unknown IDs must be dense"],
            ),
            (
                "duplicate branch unknown equation",
                named_branch_mir,
                |mir| {
                    let mut duplicate = mir.branch_unknowns[0].clone();
                    duplicate.id = BranchUnknownId::new(1);
                    mir.branch_unknowns.push(duplicate);
                },
                &["duplicate branch unknown for equation EquationId(0)"],
            ),
            (
                "branch unknown for non-potential equation",
                named_branch_mir,
                |mir| mir.equations[0].kind = MirEquationKind::Current,
                &[
                    "branch unknown BranchUnknownId(0) must reference a potential or indirect equation",
                ],
            ),
            (
                "branch unknown equation table mismatch",
                named_branch_mir,
                |mir| mir.equations[0].id = EquationId::new(7),
                &[
                    "branch unknown BranchUnknownId(0) equation EquationId(0) does not match equation table entry EquationId(7)",
                ],
            ),
            (
                "branch unknown declared name mismatch",
                named_branch_mir,
                |mir| mir.branch_unknowns[0].declared_name = Some("other".into()),
                &[
                    "branch unknown BranchUnknownId(0) declared name does not match equation EquationId(0) branch",
                ],
            ),
            (
                "branch unknown endpoint mismatch",
                named_branch_mir,
                |mir| mir.branch_unknowns[0].neg_node = None,
                &[
                    "branch unknown BranchUnknownId(0) endpoints do not match equation EquationId(0) branch endpoints",
                ],
            ),
            (
                "branch unknown pos_node out of range",
                named_branch_mir,
                |mir| mir.branch_unknowns[0].pos_node = Some(NodeId::new(99)),
                &["branch unknown BranchUnknownId(0) pos_node NodeId(99) is out of range"],
            ),
            (
                "branch unknown without concrete endpoint",
                named_branch_mir,
                |mir| {
                    mir.branch_unknowns[0].pos_node = None;
                    mir.branch_unknowns[0].neg_node = None;
                },
                &["branch unknown BranchUnknownId(0) must have a concrete endpoint"],
            ),
            (
                "branch participation out of range",
                lower_tiny_resistor_mir,
                |mir| mir.equations[0].branch.pos_node = Some(NodeId::new(99)),
                &["branch pos_node NodeId(99) is out of range"],
            ),
            (
                "branch label endpoint mismatch",
                lower_tiny_resistor_mir,
                |mir| mir.equations[0].branch.label = "n,p".into(),
                &["branch label 'n,p' does not match endpoints p,n"],
            ),
            (
                "state slot owner out of range",
                lower_tiny_resistor_mir,
                |mir| {
                    mir.state_slots.push(MirStateSlot {
                        id: StateId::new(0),
                        name: "hidden_state".into(),
                        owner: EquationId::new(7),
                    })
                },
                &["owner EquationId(7) is out of range"],
            ),
            (
                "external node after internal node",
                || lower_fixture_parts(internal_node_source(), "has_mid").2,
                |mir| {
                    mir.nodes[1].is_external = false;
                    mir.nodes[2].is_external = true;
                },
                &["external nodes must precede internal nodes"],
            ),
            (
                "duplicate active domains",
                lower_tiny_resistor_mir,
                |mir| mir.equations[0].active_domains.push(MirAnalysisDomain::Dc),
                &["duplicate active domain Dc"],
            ),
            (
                "empty module name",
                lower_tiny_resistor_mir,
                |mir| mir.module_name = "".into(),
                &["MIR module name must not be empty"],
            ),
            (
                "ground-ground branch participation",
                lower_tiny_resistor_mir,
                |mir| {
                    mir.equations[0].branch.pos_node = None;
                    mir.equations[0].branch.neg_node = None;
                    mir.equations[0].branch.label = "0,0".into();
                },
                &["must have at least one concrete endpoint"],
            ),
            (
                "noncanonical grounded branch label",
                lower_tiny_resistor_mir,
                |mir| {
                    mir.equations[0].branch.neg_node = None;
                    mir.equations[0].branch.label = "p,gnd".into();
                },
                &["branch label 'p,gnd' does not match endpoints p,0"],
            ),
            (
                "expression child out of range",
                lower_tiny_resistor_mir,
                |mir| {
                    let root_id = mir.equations[0].expression.id;
                    let dangling_id = ExprId::from(mir.expressions.len());
                    let HirExprKind::Binary { left, .. } =
                        &mut mir.expressions[usize::from(root_id)].kind
                    else {
                        panic!("expected MIR equation expression to be binary");
                    };
                    *left = dangling_id;
                },
                &["child left ExprId"],
            ),
            (
                "expression child postorder violation",
                lower_tiny_resistor_mir,
                |mir| {
                    let root_id = mir.equations[0].expression.id;
                    let HirExprKind::Binary { left, .. } =
                        &mut mir.expressions[usize::from(root_id)].kind
                    else {
                        panic!("expected MIR equation expression to be binary");
                    };
                    *left = root_id;
                },
                &["violates expression postorder"],
            ),
            (
                "expression branch access missing node",
                lower_tiny_resistor_mir,
                |mir| {
                    let root_id = mir.equations[0].expression.id;
                    let HirExprKind::Binary { left, .. } =
                        &mir.expressions[usize::from(root_id)].kind
                    else {
                        panic!("expected MIR equation expression to be binary");
                    };
                    let branch_access_id = *left;
                    let HirExprKind::BranchAccess { pos, .. } =
                        &mut mir.expressions[usize::from(branch_access_id)].kind
                    else {
                        panic!("expected branch access expression");
                    };
                    *pos = "missing".into();
                },
                &["unknown branch access node 'missing'"],
            ),
            (
                "expression named branch access missing branch",
                named_branch_mir,
                |mir| {
                    let root_id = mir.equations[0].expression.id;
                    mir.expressions[usize::from(root_id)].kind = HirExprKind::NamedBranchAccess {
                        access: "V".into(),
                        kind: rspice_veriloga::ast::AccessKind::Potential,
                        name: "missing".into(),
                    };
                    mir.equations[0].expression.kind = "branch_access".into();
                },
                &["unknown named branch access 'missing'"],
            ),
            (
                "empty state slot name",
                lower_tiny_resistor_mir,
                |mir| {
                    mir.state_slots.push(MirStateSlot {
                        id: StateId::new(0),
                        name: "".into(),
                        owner: EquationId::new(0),
                    })
                },
                &["state slot StateId(0) name must not be empty"],
            ),
            (
                "duplicate state slot name",
                lower_tiny_resistor_mir,
                |mir| {
                    mir.state_slots.push(MirStateSlot {
                        id: StateId::new(0),
                        name: "state".into(),
                        owner: EquationId::new(0),
                    });
                    mir.state_slots.push(MirStateSlot {
                        id: StateId::new(1),
                        name: "state".into(),
                        owner: EquationId::new(0),
                    });
                },
                &["duplicate state slot name 'state'"],
            ),
            (
                "unknown identifier expression",
                lower_tiny_resistor_mir,
                |mir| {
                    let root_id = mir.equations[0].expression.id;
                    let HirExprKind::Binary { right, .. } =
                        mir.expressions[usize::from(root_id)].kind
                    else {
                        panic!("expected equation expression to be binary");
                    };
                    let HirExprKind::Identifier { name } =
                        &mut mir.expressions[usize::from(right)].kind
                    else {
                        panic!("expected binary rhs to be an identifier");
                    };
                    *name = "__missing".into();
                },
                &["unknown identifier '__missing'"],
            ),
            (
                "duplicate value symbol",
                lower_tiny_resistor_mir,
                |mir| mir.value_symbols.push("r".into()),
                &["duplicate value symbol 'r'"],
            ),
            (
                "unsorted value symbols",
                lower_tiny_resistor_mir,
                |mir| mir.value_symbols.push("a".into()),
                &["value symbols must be sorted"],
            ),
            (
                "alias identifier expression",
                || {
                    let mut hir = tiny_resistor_hir();
                    hir.parameters[0].aliases.push("res".into());
                    MirModel::from_hir(&hir).expect("lower alias MIR")
                },
                |mir| {
                    let root_id = mir.equations[0].expression.id;
                    let HirExprKind::Binary { right, .. } =
                        mir.expressions[usize::from(root_id)].kind
                    else {
                        panic!("expected equation expression to be binary");
                    };
                    let HirExprKind::Identifier { name } =
                        &mut mir.expressions[usize::from(right)].kind
                    else {
                        panic!("expected binary rhs to be an identifier");
                    };
                    *name = "res".into();
                },
                &["unknown identifier 'res'"],
            ),
            (
                "parameter dimension bound ref out of range",
                || parameter_array_artifact().mir,
                |mir| {
                    mir.parameters[1].dimensions[1].right.id = ExprId::from(mir.expressions.len())
                },
                &["parameter 'coefficients' dimension 1 right bound"],
            ),
        ],
    );
}

#[test]
fn mir_lowering_preserves_equation_expression_arena() {
    let analyzed = analyze_fixture(tiny_resistor_source(), "tiny_res").expect("analyze fixture");
    let metadata = CanonicalMetadata::for_source("fixture", tiny_resistor_source());
    let hir = HirModel::from_analyzed_module(&metadata, &analyzed);
    let mir = MirModel::from_hir(&hir).expect("lower MIR");

    assert_eq!(mir.expressions, hir.expressions);
    assert_eq!(mir.equations[0].expression, hir.contributions[0].expression);

    let HirExprKind::Binary { op, left, right } =
        &mir.expressions[usize::from(mir.equations[0].expression.id)].kind
    else {
        panic!("expected MIR equation expression to resolve to binary");
    };
    assert_eq!(op.as_str(), "Div");
    assert!(matches!(
        mir.expressions[usize::from(*left)].kind,
        HirExprKind::BranchAccess { .. }
    ));
    assert!(matches!(
        mir.expressions[usize::from(*right)].kind,
        HirExprKind::Identifier { .. }
    ));
}

#[test]
fn mir_lowering_preserves_parameter_semantics() {
    let analyzed = analyze_fixture(tiny_resistor_source(), "tiny_res").expect("analyze fixture");
    let metadata = CanonicalMetadata::for_source("fixture", tiny_resistor_source());
    let hir = HirModel::from_analyzed_module(&metadata, &analyzed);
    let mir = MirModel::from_hir(&hir).expect("lower MIR");

    assert_eq!(mir.parameters.len(), 1);
    assert_eq!(mir.parameters[0].value_type, hir.parameters[0].value_type);
    assert_eq!(mir.parameters[0].default, Some(1000.0));
    assert_eq!(
        mir.parameters[0].default_expr,
        hir.parameters[0].default_expr
    );
    assert_eq!(mir.parameters[0].range, hir.parameters[0].range);
}

#[test]
fn mir_lowering_resolves_named_branch_endpoints() {
    let analyzed = analyze_fixture(named_branch_potential_source(), "branch_potential")
        .expect("analyze fixture");
    let metadata = CanonicalMetadata::for_source("fixture", named_branch_potential_source());
    let hir = HirModel::from_analyzed_module(&metadata, &analyzed);
    let mir = MirModel::from_hir(&hir).expect("lower MIR");

    assert_eq!(mir.equations[0].branch.label.as_str(), "p,n");
    assert_eq!(mir.equations[0].branch.pos_node, Some(NodeId::new(0)));
    assert_eq!(mir.equations[0].branch.neg_node, Some(NodeId::new(1)));
}

#[test]
fn mir_repeated_potential_sites_share_physical_unknowns_without_merging_named_branches() {
    for (declarations, body, expected) in [
        ("", "V(p,n)<+2*I(p,n); V(n,p)<+3*I(n,p);", vec![0, 0]),
        (
            "branch(p,n) a,b;",
            "V(a)<+2*I(a); V(b)<+3*I(b); V(a)<+ddt(I(a));",
            vec![0, 1, 0],
        ),
        (
            "branch(p,n) a;",
            "V(p,n)<+2*I(p,n); V(a)<+3*I(a); V(n,p)<+4*I(n,p);",
            vec![0, 1, 0],
        ),
    ] {
        let source = format!(
            "module shared(p,n); inout p,n; electrical p,n; {declarations} analog begin {body} end endmodule"
        );
        let (_, _, mir) = lower_fixture_parts(&source, "shared");
        assert_eq!(
            mir.branch_unknowns.len(),
            1 + *expected.iter().max().unwrap() as usize
        );
        assert_eq!(
            mir.equations.len(),
            expected.len(),
            "contribution sites retain separate evaluation and state"
        );
        for (site, expected) in expected.into_iter().enumerate() {
            assert_eq!(
                mir.equations[site].branch_unknown,
                Some(BranchUnknownId::new(expected))
            );
            assert_eq!(mir.equations[site].contribution.index(), site as u32);
        }
    }
}

#[test]
fn mir_lowering_promotes_potential_contributions_to_branch_unknowns() {
    let analyzed = analyze_fixture(named_branch_potential_source(), "branch_potential")
        .expect("analyze fixture");
    let metadata = CanonicalMetadata::for_source("fixture", named_branch_potential_source());
    let hir = HirModel::from_analyzed_module(&metadata, &analyzed);
    let mir = MirModel::from_hir(&hir).expect("lower MIR");

    assert_eq!(mir.branch_unknowns.len(), 1);
    assert_eq!(mir.branch_unknowns[0].id, BranchUnknownId::new(0));
    assert_eq!(mir.branch_unknowns[0].equation, EquationId::new(0));
    assert_eq!(mir.branch_unknowns[0].declared_name.as_deref(), Some("res"));
    assert_eq!(mir.branch_unknowns[0].pos_node, Some(NodeId::new(0)));
    assert_eq!(mir.branch_unknowns[0].neg_node, Some(NodeId::new(1)));
}

#[test]
fn mir_lowering_preserves_branch_table_for_named_accesses() {
    let analyzed = analyze_fixture(named_branch_potential_source(), "branch_potential")
        .expect("analyze fixture");
    let metadata = CanonicalMetadata::for_source("fixture", named_branch_potential_source());
    let hir = HirModel::from_analyzed_module(&metadata, &analyzed);
    let mut mir = MirModel::from_hir(&hir).expect("lower MIR");

    assert_eq!(mir.branches.len(), 1);
    assert_eq!(mir.branches[0].id, BranchId::new(0));
    assert_eq!(mir.branches[0].name.as_str(), "res");
    assert_eq!(mir.branches[0].pos_node, Some(NodeId::new(0)));
    assert_eq!(mir.branches[0].neg_node, Some(NodeId::new(1)));
    assert_eq!(mir.branches[0].discipline.as_str(), "electrical");

    let root_id = mir.equations[0].expression.id;
    mir.expressions[usize::from(root_id)].kind = HirExprKind::NamedBranchAccess {
        access: "V".into(),
        kind: rspice_veriloga::ast::AccessKind::Potential,
        name: "res".into(),
    };
    mir.equations[0].expression.kind = "branch_access".into();

    assert!(mir.expressions.iter().any(|expression| matches!(
        &expression.kind,
        HirExprKind::NamedBranchAccess { name, .. } if name.as_str() == "res"
    )));
    assert!(mir.validate().is_ok());
}

#[test]
fn mir_lowering_canonicalizes_ground_alias_branch_labels() {
    let analyzed = analyze_fixture(ground_alias_source(), "ground_alias").expect("analyze fixture");
    let metadata = CanonicalMetadata::for_source("fixture", ground_alias_source());
    let hir = HirModel::from_analyzed_module(&metadata, &analyzed);
    let mir = MirModel::from_hir(&hir).expect("lower MIR");

    assert_eq!(mir.nodes.len(), 2);
    assert_eq!(mir.equations[0].branch.pos_node, Some(NodeId::new(1)));
    assert_eq!(mir.equations[0].branch.neg_node, None);
    assert_eq!(mir.equations[0].branch.label.as_str(), "mid,0");
    assert!(mir.validate().is_ok());
}

#[test]
fn mir_lowering_supports_ground_positive_contribution() {
    let analyzed =
        analyze_fixture(ground_positive_source(), "ground_positive").expect("analyze fixture");
    let metadata = CanonicalMetadata::for_source("fixture", ground_positive_source());
    let hir = HirModel::from_analyzed_module(&metadata, &analyzed);
    let mir = MirModel::from_hir(&hir).expect("lower MIR without panicking");

    assert_eq!(mir.nodes.len(), 1);
    assert_eq!(mir.equations[0].branch.pos_node, None);
    assert_eq!(mir.equations[0].branch.neg_node, Some(NodeId::new(0)));
    assert_eq!(mir.equations[0].branch.label.as_str(), "0,p");
    assert!(mir.validate().is_ok());
}

#[test]
fn mir_lowering_supports_ground_positive_named_branch() {
    let analyzed = analyze_fixture(
        ground_positive_named_branch_source(),
        "ground_positive_branch",
    )
    .expect("analyze fixture");
    let metadata = CanonicalMetadata::for_source("fixture", ground_positive_named_branch_source());
    let hir = HirModel::from_analyzed_module(&metadata, &analyzed);
    let mir = MirModel::from_hir(&hir).expect("lower MIR without panicking");

    assert_eq!(mir.branches.len(), 1);
    assert_eq!(mir.branches[0].pos_node, None);
    assert_eq!(mir.branches[0].neg_node, Some(NodeId::new(0)));
    assert_eq!(mir.equations[0].branch.pos_node, None);
    assert_eq!(mir.equations[0].branch.neg_node, Some(NodeId::new(0)));
    assert_eq!(mir.equations[0].branch.label.as_str(), "0,p");
    assert!(mir.validate().is_ok());
}

#[test]
fn hir_lowering_preserves_expression_tree_structure() {
    let analyzed = analyze_fixture(tiny_resistor_source(), "tiny_res").expect("analyze fixture");
    let metadata = CanonicalMetadata::for_source("fixture", tiny_resistor_source());
    let hir = HirModel::from_analyzed_module(&metadata, &analyzed);
    let contribution_expr = &hir.contributions[0].expression;

    assert_eq!(
        hir.expressions[usize::from(contribution_expr.id)].id,
        contribution_expr.id
    );
    let HirExprKind::Binary { op, left, right } =
        &hir.expressions[usize::from(contribution_expr.id)].kind
    else {
        panic!("expected top-level contribution expression to be binary");
    };
    assert_eq!(op.as_str(), "Div");

    let HirExprKind::BranchAccess {
        access, pos, neg, ..
    } = &hir.expressions[usize::from(*left)].kind
    else {
        panic!("expected binary lhs to preserve branch access");
    };
    assert_eq!(access.as_str(), "V");
    assert_eq!(pos.as_str(), "p");
    assert_eq!(neg.as_deref(), Some("n"));

    let HirExprKind::Identifier { name } = &hir.expressions[usize::from(*right)].kind else {
        panic!("expected binary rhs to preserve identifier");
    };
    assert_eq!(name.as_str(), "r");
}

#[test]
fn hir_lowering_maps_builtin_constants_to_numbers() {
    let source = r#"
module builtin_constants(p, n);
    inout p, n;
    electrical p, n;
    analog I(p, n) <+ M_PI + M_E;
endmodule
"#;
    let analyzed = analyze_fixture(source, "builtin_constants").expect("analyze fixture");
    let metadata = CanonicalMetadata::for_source("fixture", source);
    let hir = HirModel::from_analyzed_module(&metadata, &analyzed);
    hir.validate()
        .expect("builtin constants must validate as numeric HIR expressions");

    let contribution_expr = &hir.contributions[0].expression;
    let HirExprKind::Binary { left, right, .. } =
        &hir.expressions[usize::from(contribution_expr.id)].kind
    else {
        panic!("expected top-level contribution expression to be binary");
    };

    let HirExprKind::Number { value: pi, raw } = &hir.expressions[usize::from(*left)].kind else {
        panic!("expected M_PI to lower to number");
    };
    assert_eq!(raw.as_str(), "M_PI");
    assert_eq!(pi.to_bits(), std::f64::consts::PI.to_bits());

    let HirExprKind::Number { value: e, raw } = &hir.expressions[usize::from(*right)].kind else {
        panic!("expected M_E to lower to number");
    };
    assert_eq!(raw.as_str(), "M_E");
    assert_eq!(e.to_bits(), std::f64::consts::E.to_bits());
}

#[test]
fn hir_lowering_preserves_dynamic_array_assignment_target_and_index() {
    let analyzed = analyze_fixture(dynamic_array_source(), "dyn_array").expect("analyze fixture");
    let metadata = CanonicalMetadata::for_source("fixture", dynamic_array_source());
    let hir = HirModel::from_analyzed_module(&metadata, &analyzed);
    let array = analyzed.arrays.get("xs").expect("array layout");
    let array_len: u32 = hir.arrays[0].len;

    let assignment = hir
        .statements
        .iter()
        .find_map(|statement| match statement {
            HirStatement::Assignment(assignment) if assignment.target_name.as_str() == "xs" => {
                Some(assignment)
            }
            _ => None,
        })
        .expect("dynamic array assignment");

    assert_eq!(array_len, 4);
    assert_eq!(assignment.target, VariableId::from(array.base));
    assert_eq!(assignment.target_name.as_str(), "xs");
    assert_eq!(
        assignment.index.as_ref().map(|expr| expr.kind.as_str()),
        Some("identifier")
    );
    assert_eq!(assignment.expr.kind.as_str(), "identifier");
    assert!(hir.validate().is_ok());
}

#[test]
fn hir_validation_rejects_malformed_models() {
    assert_rejections(
        HirModel::validate,
        &[
            (
                "stale schema",
                tiny_resistor_hir,
                |hir| hir.schema_version -= 1,
                &["unsupported HIR schema version"],
            ),
            (
                "parameter dimension bound ref out of range",
                || parameter_array_artifact().hir,
                |hir| hir.parameters[1].dimensions[0].left.id = ExprId::from(hir.expressions.len()),
                &["parameter 'coefficients' dimension 0 left bound"],
            ),
            (
                "missing contribution branch",
                tiny_resistor_hir,
                |hir| hir.contributions[0].branch = "missing".into(),
                &["unknown contribution branch 'missing'"],
            ),
            (
                "missing contribution node",
                tiny_resistor_hir,
                |hir| hir.contributions[0].branch = "p,missing".into(),
                &["unknown contribution branch 'p,missing'"],
            ),
            (
                "dangling contribution expression ref",
                tiny_resistor_hir,
                |hir| hir.contributions[0].expression.id = ExprId::from(hir.expressions.len()),
                &["expression ref contribution 0 expression id ExprId"],
            ),
            (
                "mismatched contribution expression ref kind",
                tiny_resistor_hir,
                |hir| hir.contributions[0].expression.kind = "identifier".into(),
                &[
                    "expression ref contribution 0 expression kind 'identifier' does not match 'binary'",
                ],
            ),
            (
                "dangling binary child",
                tiny_resistor_hir,
                |hir| {
                    let dangling_id = ExprId::from(hir.expressions.len());
                    let root_id = hir.contributions[0].expression.id;
                    let HirExprKind::Binary { left, .. } =
                        &mut hir.expressions[usize::from(root_id)].kind
                    else {
                        panic!("expected contribution expression to be binary");
                    };
                    *left = dangling_id;
                },
                &["child left ExprId"],
            ),
            (
                "non-postorder binary child",
                tiny_resistor_hir,
                |hir| {
                    let root_id = hir.contributions[0].expression.id;
                    let HirExprKind::Binary { left, .. } =
                        &mut hir.expressions[usize::from(root_id)].kind
                    else {
                        panic!("expected contribution expression to be binary");
                    };
                    *left = root_id;
                },
                &["violates expression postorder"],
            ),
            (
                "unknown identifier expression",
                tiny_resistor_hir,
                |hir| {
                    let root_id = hir.contributions[0].expression.id;
                    let HirExprKind::Binary { right, .. } =
                        hir.expressions[usize::from(root_id)].kind
                    else {
                        panic!("expected contribution expression to be binary");
                    };
                    let HirExprKind::Identifier { name } =
                        &mut hir.expressions[usize::from(right)].kind
                    else {
                        panic!("expected binary rhs to be an identifier");
                    };
                    *name = "__missing".into();
                },
                &["unknown identifier '__missing'"],
            ),
            (
                "alias identifier expression",
                tiny_resistor_hir,
                |hir| {
                    hir.parameters[0].aliases.push("res".into());
                    let root_id = hir.contributions[0].expression.id;
                    let HirExprKind::Binary { right, .. } =
                        hir.expressions[usize::from(root_id)].kind
                    else {
                        panic!("expected contribution expression to be binary");
                    };
                    let HirExprKind::Identifier { name } =
                        &mut hir.expressions[usize::from(right)].kind
                    else {
                        panic!("expected binary rhs to be an identifier");
                    };
                    *name = "res".into();
                },
                &["unknown identifier 'res'"],
            ),
            (
                "dangling assignment index expression ref",
                dynamic_array_hir,
                |hir| {
                    let dangling_id = ExprId::from(hir.expressions.len());
                    let HirStatement::Assignment(assignment) = &mut hir.statements[0] else {
                        panic!("expected dynamic array assignment");
                    };
                    assignment.index.as_mut().expect("assignment index").id = dangling_id;
                },
                &["expression ref assignment 'xs' index id ExprId"],
            ),
            (
                "unknown branch access pos node",
                tiny_resistor_hir,
                |hir| {
                    let branch_access_id = contribution_branch_access_id(hir);
                    let HirExprKind::BranchAccess { pos, .. } =
                        &mut hir.expressions[usize::from(branch_access_id)].kind
                    else {
                        panic!("expected branch access expression");
                    };
                    *pos = "missing".into();
                },
                &["unknown branch access node 'missing'"],
            ),
            (
                "unknown branch access neg node",
                tiny_resistor_hir,
                |hir| {
                    let branch_access_id = contribution_branch_access_id(hir);
                    let HirExprKind::BranchAccess { neg, .. } =
                        &mut hir.expressions[usize::from(branch_access_id)].kind
                    else {
                        panic!("expected branch access expression");
                    };
                    *neg = Some("missing".into());
                },
                &["unknown branch access node 'missing'"],
            ),
            (
                "unknown named branch access",
                named_branch_hir,
                |hir| {
                    let root_id = hir.contributions[0].expression.id;
                    hir.expressions[usize::from(root_id)].kind = HirExprKind::NamedBranchAccess {
                        access: "V".into(),
                        kind: rspice_veriloga::ast::AccessKind::Potential,
                        name: "missing".into(),
                    };
                    hir.contributions[0].expression.kind = "branch_access".into();
                },
                &["unknown named branch access 'missing'"],
            ),
            (
                "empty branch name",
                named_branch_hir,
                |hir| hir.branches[0].name = "".into(),
                &["branch name must not be empty"],
            ),
            (
                "duplicate branch name",
                named_branch_hir,
                |hir| {
                    let mut duplicate_branch = hir.branches[0].clone();
                    duplicate_branch.id = BranchId::new(1);
                    hir.branches.push(duplicate_branch);
                },
                &["duplicate branch name 'res'"],
            ),
            (
                "unknown branch pos_node",
                named_branch_hir,
                |hir| hir.branches[0].pos_node = "missing".into(),
                &["branch 'res' pos_node 'missing' is unknown"],
            ),
            (
                "unknown branch neg_node",
                named_branch_hir,
                |hir| hir.branches[0].neg_node = "missing".into(),
                &["branch 'res' neg_node 'missing' is unknown"],
            ),
            (
                "empty parameter alias",
                tiny_resistor_hir,
                |hir| hir.parameters[0].aliases.push("".into()),
                &["parameter alias for 'r' must not be empty"],
            ),
            (
                "parameter alias collides with its name",
                tiny_resistor_hir,
                |hir| hir.parameters[0].aliases.push("r".into()),
                &["parameter alias 'r' collides with parameter name"],
            ),
            (
                "duplicate parameter name",
                tiny_resistor_hir,
                |hir| {
                    let mut duplicate = hir.parameters[0].clone();
                    duplicate.id = ParamId::new(1);
                    duplicate.aliases.clear();
                    hir.parameters.push(duplicate);
                },
                &["duplicate parameter name 'r'"],
            ),
            (
                "scalar assignment target name and index",
                || lower_fixture_hir(scalar_assignment_source(), "scalar_assign"),
                |hir| {
                    let HirStatement::Assignment(scalar_assignment) = &mut hir.statements[0] else {
                        panic!("expected scalar assignment");
                    };
                    scalar_assignment.target_name = "not_x".into();
                    scalar_assignment.index = Some(scalar_assignment.expr.clone());
                },
                &[
                    "target name 'not_x' does not match variable 'x'",
                    "scalar assignment 'not_x' must not have an index",
                ],
            ),
            (
                "indexed assignment target name",
                dynamic_array_hir,
                |hir| {
                    let HirStatement::Assignment(array_assignment) = &mut hir.statements[0] else {
                        panic!("expected array assignment");
                    };
                    array_assignment.target_name = "xs[0]".into();
                },
                &["indexed assignment target name 'xs[0]' does not match array 'xs'"],
            ),
            (
                "array assignment without index",
                dynamic_array_hir,
                |hir| {
                    let HirStatement::Assignment(array_assignment) = &mut hir.statements[0] else {
                        panic!("expected array assignment");
                    };
                    array_assignment.index = None;
                },
                &["array assignment 'xs' must include an index"],
            ),
            (
                "malformed structure",
                || lower_fixture_hir(hir_validation_surface_source(), "validation_surface"),
                |hir| {
                    hir.ports[1].id = PortId::new(7);
                    hir.parameters[0].aliases.push("shared".into());
                    hir.parameters.push(hir.parameters[0].clone());
                    hir.parameters[1].id = ParamId::new(1);
                    hir.parameters[1].aliases.push("shared".into());
                    hir.branches[0].id = BranchId::new(7);
                    hir.contributions[0].id = ContributionId::new(9);
                    hir.internal_nodes[0].id = NodeId::new(11);
                    hir.internal_nodes[0].index = 17;
                },
                &[
                    "port IDs must be dense",
                    "duplicate parameter alias 'shared'",
                    "branch IDs must be dense",
                    "contribution IDs must be dense",
                    "internal node IDs must be dense",
                    "internal node index 17 does not match id NodeId(11)",
                ],
            ),
            (
                "zero-length array",
                dynamic_array_hir,
                |hir| hir.arrays[0].len = 0,
                &["array 'xs' must not have zero length"],
            ),
            (
                "duplicate array",
                dynamic_array_hir,
                |hir| {
                    let mut duplicate_array = hir.arrays[0].clone();
                    duplicate_array.id = rspice_veriloga::canonical_ir::ArrayId::new(1);
                    hir.arrays.push(duplicate_array);
                },
                &["duplicate array name 'xs'", "overlaps array 'xs'"],
            ),
            (
                "overlapping arrays",
                dynamic_array_hir,
                |hir| {
                    let mut overlapping_array = hir.arrays[0].clone();
                    overlapping_array.id = rspice_veriloga::canonical_ir::ArrayId::new(1);
                    overlapping_array.name = "ys".into();
                    overlapping_array.base = VariableId::new(1);
                    overlapping_array.len = 3;
                    hir.arrays.push(overlapping_array);
                },
                &["array 'ys' storage range [1:4) overlaps array 'xs'"],
            ),
            (
                "mixed array element types",
                dynamic_array_hir,
                |hir| hir.variables[1].value_type = CanonicalValueType::Integer,
                &["array 'xs' mixes element type Real"],
            ),
            (
                "unknown array access target",
                dynamic_array_hir,
                |hir| {
                    let access_index = array_access_index(hir);
                    let HirExprKind::ArrayAccess { array, .. } =
                        &mut hir.expressions[access_index].kind
                    else {
                        unreachable!("located array access");
                    };
                    *array = "missing".into();
                },
                &["unknown array access target 'missing'"],
            ),
            (
                "indexed scalar symbol",
                dynamic_array_hir,
                |hir| {
                    let access_index = array_access_index(hir);
                    let HirExprKind::ArrayAccess { array, .. } =
                        &mut hir.expressions[access_index].kind
                    else {
                        unreachable!("located array access");
                    };
                    *array = "scale".into();
                },
                &["scalar symbol 'scale' must not be indexed"],
            ),
            (
                "unindexed array identifier",
                dynamic_array_hir,
                |hir| {
                    let access_index = array_access_index(hir);
                    hir.expressions[access_index].kind =
                        HirExprKind::Identifier { name: "xs".into() };
                },
                &["array identifier 'xs' requires an index"],
            ),
        ],
    );
}

#[test]
fn hir_lowering_preserves_internal_node_metadata() {
    let analyzed = analyze_fixture(internal_node_source(), "has_mid").expect("analyze fixture");
    let metadata = CanonicalMetadata::for_source("fixture", internal_node_source());
    let hir = HirModel::from_analyzed_module(&metadata, &analyzed);

    assert_eq!(hir.internal_nodes.len(), 1);
    assert_eq!(hir.internal_nodes[0].id, NodeId::new(0));
    assert_eq!(hir.internal_nodes[0].name.as_str(), "mid");
    assert_eq!(hir.internal_nodes[0].discipline.as_str(), "electrical");
    assert_eq!(hir.internal_nodes[0].index, 0);
    assert!(hir.validate().is_ok());
}

#[test]
fn mir_lowering_appends_internal_nodes_after_external_ports() {
    let analyzed = analyze_fixture(internal_node_source(), "has_mid").expect("analyze fixture");
    let metadata = CanonicalMetadata::for_source("fixture", internal_node_source());
    let hir = HirModel::from_analyzed_module(&metadata, &analyzed);
    let mir = MirModel::from_hir(&hir).expect("lower MIR");

    assert_eq!(mir.nodes.len(), 3);
    assert_eq!(mir.nodes[0].id, NodeId::new(0));
    assert_eq!(mir.nodes[0].name.as_str(), "p");
    assert!(mir.nodes[0].is_external);
    assert_eq!(mir.nodes[1].id, NodeId::new(1));
    assert_eq!(mir.nodes[1].name.as_str(), "n");
    assert!(mir.nodes[1].is_external);
    assert_eq!(mir.nodes[2].id, NodeId::new(2));
    assert_eq!(mir.nodes[2].name.as_str(), "mid");
    assert!(!mir.nodes[2].is_external);
    assert!(mir.validate().is_ok());
}

#[test]
fn hir_lowering_represents_named_branch_potential_contribution() {
    let analyzed = analyze_fixture(named_branch_potential_source(), "branch_potential")
        .expect("analyze fixture");
    let metadata = CanonicalMetadata::for_source("fixture", named_branch_potential_source());
    let hir = HirModel::from_analyzed_module(&metadata, &analyzed);

    assert_eq!(hir.branches.len(), 1);
    assert_eq!(hir.branches[0].name.as_str(), "res");
    assert_eq!(hir.contributions.len(), 1);
    assert_eq!(hir.contributions[0].branch.as_str(), "p,n");
    assert_eq!(hir.contributions[0].kind, HirContributionKind::Potential);
    assert!(hir.validate().is_ok());
}

#[test]
fn hir_lowering_canonicalizes_single_argument_named_branch_accesses() {
    let analyzed = analyze_fixture(named_branch_access_source(), "named_branch_access")
        .expect("analyze fixture");
    let metadata = CanonicalMetadata::for_source("fixture", named_branch_access_source());
    let hir = HirModel::from_analyzed_module(&metadata, &analyzed);

    assert!(hir.expressions.iter().any(|expression| matches!(
        &expression.kind,
        HirExprKind::NamedBranchAccess { access, name, .. }
            if access.as_str() == "I" && name.as_str() == "probe"
    )));
    assert!(hir.expressions.iter().any(|expression| matches!(
        &expression.kind,
        HirExprKind::NamedBranchAccess { access, name, .. }
            if access.as_str() == "V" && name.as_str() == "probe"
    )));
    assert!(hir.validate().is_ok());
}

#[test]
fn hir_lowering_preserves_angle_bracket_terminal_current_accesses() {
    let analyzed = analyze_fixture(
        implicit_terminal_branch_access_source(),
        "implicit_terminal_branch_access",
    )
    .expect("analyze fixture");
    let metadata =
        CanonicalMetadata::for_source("fixture", implicit_terminal_branch_access_source());
    let hir = HirModel::from_analyzed_module(&metadata, &analyzed);

    assert!(hir.branches.is_empty());
    assert!(hir.expressions.iter().any(|expression| matches!(
        &expression.kind,
        HirExprKind::BranchAccess { access, pos, neg, .. }
            if access.as_str() == "I" && pos.as_str() == "p" && neg.is_none()
    )));
    assert!(!hir.expressions.iter().any(|expression| matches!(
        &expression.kind,
        HirExprKind::NamedBranchAccess { access, name, .. }
            if access.as_str() == "I" && name.as_str() == "p"
    )));
    assert!(hir.validate().is_ok());
}

#[test]
fn hir_validation_rejects_malformed_array_contribution_and_statement_paths() {
    let analyzed = analyze_fixture(dynamic_array_source(), "dyn_array").expect("analyze fixture");
    let metadata = CanonicalMetadata::for_source("fixture", dynamic_array_source());
    let mut hir = HirModel::from_analyzed_module(&metadata, &analyzed);
    let variable_count = hir.variables.len();

    hir.arrays[0].base = VariableId::from(variable_count);
    hir.contributions[0].branch = "".into();

    let mut invalid_assignment = hir
        .statements
        .iter()
        .find_map(|statement| match statement {
            HirStatement::Assignment(assignment) => Some(assignment.clone()),
            HirStatement::Loop(_) | HirStatement::Task(_) | HirStatement::Initialization { .. } => {
                None
            }
        })
        .expect("assignment statement");
    invalid_assignment.target = VariableId::from(variable_count);

    let mut nested_invalid_assignment = invalid_assignment.clone();
    nested_invalid_assignment.target = VariableId::from(variable_count + 1);
    let nested_loop = HirStatement::Loop(HirLoop {
        condition: nested_invalid_assignment.expr.clone(),
        body: vec![HirStatement::Assignment(nested_invalid_assignment)],
        span: invalid_assignment.span,
    });
    hir.statements = vec![HirStatement::Assignment(invalid_assignment), nested_loop];

    let diagnostics = hir.validate().expect_err("malformed HIR must fail");
    let messages: Vec<_> = diagnostics
        .iter()
        .map(|diagnostic| diagnostic.message.as_str())
        .collect();

    assert!(
        messages
            .iter()
            .any(|message| message.contains("array 'xs' base"))
    );
    assert!(
        messages
            .iter()
            .any(|message| message.contains("contribution branch name must not be empty"))
    );
    assert!(messages.iter().any(|message| {
        message.contains(&format!("assignment target VariableId({variable_count})"))
    }));
    assert!(messages.iter().any(|message| message.contains(&format!(
        "assignment target VariableId({})",
        variable_count + 1
    ))));
}

/// The flat statement list and the equations are one program, not two views of
/// one.
///
/// A guarded contribution's equation does not carry its guard as a condition.
/// It reads a `__guard` variable the front end snapshots the condition into,
/// and the only place that variable is ever assigned is
/// `HirModel::statements`. The structured body has no assignment to it at all —
/// it does not need one, because a region tree spells the guard as control
/// flow.
///
/// That is why the flat list cannot be retired from one backend at a time. A
/// consumer taking its variable assignments from the structured body (or from
/// the CFG built out of it) and its equations from MIR would evaluate every
/// equation against a snapshot slot nothing had written. The two
/// representations are replaced together or not at all, which is a fact about
/// the artifact rather than about any one backend, so it is pinned here.
#[test]
fn a_guarded_equation_reads_a_snapshot_only_the_flat_statement_list_defines() {
    use rspice_veriloga::canonical_ir::hir::HirRegion;

    let artifact = VerilogACompiler::default()
        .compile_canonical_ir(
            r#"
module guarded(p, n);
    inout p, n;
    electrical p, n;
    parameter real g = 1.0e-3;
    analog begin
        if (V(p, n) > 0.5) begin
            I(p, n) <+ g * V(p, n);
        end
    end
endmodule
"#,
        )
        .expect("guarded fixture must compile to canonical IR");

    let snapshot = artifact
        .hir
        .variables
        .iter()
        .find(|variable| variable.name.starts_with("__guard"))
        .expect("a non-trivial guard is snapshotted into its own variable");

    let flat_writes = artifact
        .hir
        .statements
        .iter()
        .filter(|statement| match statement {
            HirStatement::Assignment(assignment) => assignment.target == snapshot.id,
            HirStatement::Loop(_) | HirStatement::Task(_) | HirStatement::Initialization { .. } => {
                false
            }
        })
        .count();
    assert_eq!(
        flat_writes, 1,
        "the flat statement list is where the snapshot is assigned"
    );

    fn region_writes(regions: &[HirRegion], target: VariableId) -> usize {
        regions
            .iter()
            .map(|region| match region {
                HirRegion::Assignment(assignment) => usize::from(assignment.target == target),
                HirRegion::Contribution(_) | HirRegion::Task(_) => 0,
                HirRegion::Conditional {
                    then_body,
                    else_body,
                    ..
                } => region_writes(then_body, target) + region_writes(else_body, target),
                HirRegion::Loop { body, .. } | HirRegion::Initialization { body, .. } => {
                    region_writes(body, target)
                }
            })
            .sum()
    }
    assert_eq!(
        region_writes(&artifact.hir.body, snapshot.id),
        0,
        "the structured body spells the guard as control flow and never assigns the snapshot"
    );

    fn reads(mir: &MirModel, expression: ExprId, name: &str) -> bool {
        let Some(expression) = mir.expressions.get(usize::from(expression)) else {
            return false;
        };
        let operands: Vec<ExprId> = match &expression.kind {
            HirExprKind::Identifier { name: read } => return read == name,
            HirExprKind::Binary { left, right, .. } => vec![*left, *right],
            HirExprKind::Unary { operand, .. } => vec![*operand],
            HirExprKind::Conditional {
                condition,
                then_expr,
                else_expr,
            } => vec![*condition, *then_expr, *else_expr],
            HirExprKind::Call { args, .. } | HirExprKind::SystemFunction { args, .. } => {
                args.clone()
            }
            _ => Vec::new(),
        };
        operands
            .into_iter()
            .any(|operand| reads(mir, operand, name))
    }
    assert!(
        artifact.mir.equations.iter().any(|equation| reads(
            &artifact.mir,
            equation.expression.id,
            snapshot.name.as_str()
        )),
        "the guarded equation reads the snapshot slot the flat list defines"
    );
}

#[test]
fn indirect_equation_tolerance_metadata_is_sealed_and_validated() {
    let original = VerilogACompiler::default()
        .compile_canonical_ir(
            "module tol(p); inout p; electrical p; parameter real atol=1e-12;
        analog V(p): ddt(V(p),atol)==I(p); endmodule",
        )
        .unwrap();
    let mut artifact = original.clone();
    artifact.mir.equations[0].equation_abstol = None;
    assert!(artifact.validate().is_err());
    let mut hir = original.hir.clone();
    hir.contributions[0].equation_abstol = None;
    assert!(hir.validate().is_err());
    let mut mir = original.mir.clone();
    let id = mir.equations[0].equation_abstol.as_ref().unwrap().id;
    mir.expressions[usize::from(id)].kind = HirExprKind::SystemFunction {
        name: "$abstime".into(),
        args: vec![],
    };
    assert!(mir.validate().is_err());
}
