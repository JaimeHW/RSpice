//! Tests for Verilog-A semantic analysis.

use super::*;
use crate::lexer::Lexer;
use crate::parser::Parser;
use crate::source::SourceId;

fn analyze(source: &str) -> CompileResult<AnalyzedFile> {
    let tokens = Lexer::new(source, SourceId::new(0))
        .collect_tokens()
        .expect("lex failed");
    let file = Parser::new(&tokens).parse().expect("parse failed");
    SemanticAnalyzer::new().analyze(&file)
}

fn analyze_one(source: &str) -> AnalyzedModule {
    let analyzed = analyze(source).expect("semantic analysis failed");
    analyzed.modules.into_values().next().expect("one module")
}

const PREAMBLE: &str = r#"
        module dut(p, n);
        inout p, n;
        electrical p, n;
    "#;

fn module_src(body: &str) -> String {
    format!("{PREAMBLE}{body}\nendmodule")
}

fn constant_value(expression: &Expression) -> f64 {
    SemanticAnalyzer::eval_const_with(expression, &HashMap::new())
        .expect("expression must fold to a numeric constant")
}

#[test]
fn derived_natures_retain_tolerances_and_calculus_relationships() {
    let file = analyze(
        "nature Signal; access=S; units=\"u\"; abstol=2e-9;
         idt_nature=Integral; ddt_nature=Derivative; endnature
         nature Integral; units=\"u*s\"; access=SI; abstol=3e-10; endnature
         nature Derivative; units=\"u/s\"; access=SD; abstol=4e-8; endnature
         nature Alias : Signal; endnature
         nature Precise : Alias; abstol=1e-12; endnature
         nature FineIntegral : Integral; abstol=1e-14; endnature
         nature Related : Precise; idt_nature=FineIntegral; endnature",
    )
    .unwrap();
    for (name, tolerance) in [("Alias", 2e-9), ("Precise", 1e-12)] {
        let nature = &file.disciplines.natures[name];
        assert_eq!(nature.access, "S");
        assert_eq!(nature.units, "u");
        assert_eq!(nature.abstol, tolerance);
        assert_eq!(nature.idt_nature.as_deref(), Some("Integral"));
        assert_eq!(nature.ddt_nature.as_deref(), Some("Derivative"));
    }
    assert_eq!(file.disciplines.nature_base("Related"), Some("Signal"));
    assert_eq!(
        file.disciplines.natures["Related"].idt_nature.as_deref(),
        Some("FineIntegral")
    );
    let plain = analyze("nature Plain : Voltage; endnature").unwrap();
    assert_eq!(
        plain.disciplines.natures["Plain"].idt_nature.as_deref(),
        Some("Flux")
    );
}

#[test]
fn invalid_nature_attributes_are_diagnostics_instead_of_fallback_values() {
    for (declaration, diagnostic) in [
        ("nature Bad; access=B; abstol=1e-6; endnature", "units"),
        ("nature Bad : Voltage; units=\"V\"; endnature", "units"),
        (
            "nature Bad : Voltage; idt_nature=Charge; endnature",
            "idt_nature",
        ),
        (
            "nature Bad : Voltage; ddt_nature=Current; endnature",
            "ddt_nature",
        ),
        ("nature Voltage : Voltage; endnature", "derives from itself"),
        (
            "nature Alias : Voltage; endnature nature Voltage : Alias; endnature",
            "derives from itself",
        ),
        (
            "nature Alias : Voltage; endnature nature Alias : Current; endnature",
            "is declared twice",
        ),
        ("nature Bad; units=\"\"; access=B; endnature", "abstol"),
        (
            "nature Bad; units=\"\"; access=B; abstol=missing; endnature",
            "abstol",
        ),
        ("nature Bad : Voltage; abstol=missing; endnature", "abstol"),
        (
            "nature Bad; units=\"\"; access=B; abstol=-1; endnature",
            "abstol",
        ),
        (
            "nature Bad; units=\"\"; access=B; abstol=1e308*1e308; endnature",
            "abstol",
        ),
        ("nature Bad : Voltage; access=Other; endnature", "access"),
        (
            "nature Bad; units=\"\"; access=B; abstol=1e-6; idt_nature=Missing; endnature",
            "idt_nature",
        ),
        (
            "nature Bad; units=\"\"; access=B; abstol=1e-6; ddt_nature=Missing; endnature",
            "ddt_nature",
        ),
    ] {
        let error = analyze(declaration).expect_err(declaration).to_string();
        assert!(error.contains(diagnostic), "{declaration}: {error}");
    }
    let zero = analyze("nature Exact; units=\"\"; access=E; abstol=0; endnature").unwrap();
    assert_eq!(zero.disciplines.natures["Exact"].abstol, 0.0);
}

#[test]
fn transition_materializes_default_times_and_omitted_fall_from_rise() {
    for (call, expected_rise, expected_fall) in [
        ("transition(1.0)", 1.0e-9, 1.0e-9),
        ("transition(1.0, 0.0, 2.0)", 2.0, 2.0),
        ("transition(1.0, 0.0, 0.0, 3.0)", 1.0e-9, 3.0),
    ] {
        let module = analyze_one(&module_src(&format!("analog I(p, n) <+ {call};")));
        let Expression::Call(transition) = &module.contributions[0].expression else {
            panic!("expected lowered transition call for {call}");
        };
        assert_eq!(transition.args.len(), 4, "{call}");
        assert_eq!(constant_value(&transition.args[1]), 0.0, "{call}");
        assert_eq!(constant_value(&transition.args[2]), expected_rise, "{call}");
        assert_eq!(constant_value(&transition.args[3]), expected_fall, "{call}");
    }
}

#[test]
fn transition_time_tolerance_must_be_constant_nonnegative_and_finite() {
    for argument in ["-1p", "1e300 * 1e300", "V(p,n)", "$abstime"] {
        let error = analyze(&module_src(&format!(
            "analog I(p, n) <+ transition(1.0, 0.0, 1.0, 1.0, {argument});",
        )))
        .expect_err(argument);
        let diagnostic = error.to_string();
        assert!(
            diagnostic.contains("transition time_tol must be a finite nonnegative constant"),
            "{argument}: {diagnostic}"
        );
    }
}

/// Flatten the statement tree into the assignments it contains
/// (loop bodies included), preserving order
fn flat_assignments(m: &AnalyzedModule) -> Vec<&AnalyzedAssignment> {
    fn walk<'a>(stmts: &'a [AnalyzedStatement], out: &mut Vec<&'a AnalyzedAssignment>) {
        for stmt in stmts {
            match stmt {
                AnalyzedStatement::Assignment(a) => out.push(a),
                AnalyzedStatement::Loop(l) => walk(&l.body, out),
                AnalyzedStatement::Initialization { body, .. } => walk(body, out),
                AnalyzedStatement::Task(_) => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(&m.statements, &mut out);
    out
}

#[test]
fn stateful_analog_operator_guards_are_checked_as_one_complete_family() {
    let operators = [
        ("ddt", "ddt(V(p, n))"),
        ("idt", "idt(V(p, n))"),
        ("idtmod", "idtmod(V(p, n), 0.0, 1.0)"),
        ("absdelay", "absdelay(V(p, n), 1.0e-9)"),
        ("transition", "transition(V(p, n))"),
        ("slew", "slew(V(p, n))"),
        ("last_crossing", "last_crossing(V(p, n))"),
        ("laplace_zp", "laplace_zp(V(p, n), '{0.0}, '{1.0})"),
        ("laplace_zd", "laplace_zd(V(p, n), '{0.0}, '{1.0})"),
        ("laplace_np", "laplace_np(V(p, n), '{1.0}, '{1.0})"),
        ("laplace_nd", "laplace_nd(V(p, n), '{1.0}, '{1.0})"),
        ("zi_zp", "zi_zp(V(p, n), '{0.0}, '{1.0}, 1.0e-6)"),
        ("zi_zd", "zi_zd(V(p, n), '{0.0}, '{1.0}, 1.0e-6)"),
        ("zi_np", "zi_np(V(p, n), '{1.0}, '{1.0}, 1.0e-6)"),
        ("zi_nd", "zi_nd(V(p, n), '{1.0}, '{1.0}, 1.0e-6)"),
    ];

    for (operator, expression) in operators {
        let dynamic = module_src(&format!(
            r#"
                real y;
                analog begin
                    if (V(p, n) > 0.0)
                        y = {expression};
                    I(p, n) <+ y;
                end
            "#
        ));
        let error = match analyze(&dynamic) {
            Ok(_) => panic!("dynamic {operator} placement unexpectedly succeeded"),
            Err(error) => error,
        };
        let diagnostic = error.to_string();
        assert!(
            diagnostic.contains(&format!("'{operator}' analog operator")),
            "operator-specific diagnostic missing for {operator}: {diagnostic}"
        );
        assert!(
            diagnostic.contains("every Newton iteration")
                && diagnostic.contains("4.5.15")
                && diagnostic.contains("under runtime control flow"),
            "incomplete placement diagnostic for {operator}: {diagnostic}"
        );

        let static_guard = module_src(&format!(
            r#"
                parameter integer enabled = 1;
                real y;
                analog begin
                    if (enabled)
                        y = {expression};
                    I(p, n) <+ y;
                end
            "#
        ));
        analyze(&static_guard).unwrap_or_else(|error| {
            panic!("instance-static guard must remain legal for {operator}: {error}")
        });
    }
}

/// `cross`, `above` and `timer` are analog event functions (Verilog-AMS LRM
/// 2.4 section 5.10.3): the grammar admits them only in an event expression,
/// so a value use is refused wherever it stands rather than read as zero.
#[test]
fn event_functions_are_refused_as_values() {
    for (name, body) in [
        ("cross", "analog I(p, n) <+ cross(V(p, n), 1);"),
        ("cross", "analog I(p, n) <+ cross(V(p, n), , 1.0e-9);"),
        (
            "above",
            "real y; analog begin y = above(V(p, n) - 0.5); I(p, n) <+ y; end",
        ),
        (
            "timer",
            "integer k; analog begin k = timer(1.0e-9, 1.0e-9); I(p, n) <+ k; end",
        ),
        (
            "cross",
            "analog begin if (cross(V(p, n))) I(p, n) <+ 1.0; end",
        ),
        (
            "above",
            "real y; analog begin @(cross(above(V(p, n)) - 0.5)) y = 1.0; I(p, n) <+ y; end",
        ),
        (
            "timer",
            "analog function real tick; input t; real t; tick = timer(t); endfunction\n\
             analog I(p, n) <+ tick(1.0e-9);",
        ),
        (
            "cross",
            "reg q; initial q = 0; always @(cross(V(p, n), 1)) q = cross(V(p, n), 1);",
        ),
    ] {
        let diagnostic = analyze(&module_src(body))
            .expect_err("an event function used as a value must not compile")
            .to_string();
        assert!(
            diagnostic.contains(&format!("{name}() used as a value"))
                && diagnostic.contains("5.10.3")
                && diagnostic.contains("@(...)"),
            "{body}: {diagnostic}"
        );
    }
    analyze(&module_src(
        "real y; analog begin y = 0.0; @(cross(V(p, n), 1) or above(V(p, n) - 0.5) or timer(1.0e-9)) y = 1.0; I(p, n) <+ y; end",
    ))
    .expect("the same functions in an event expression compile");
}

#[test]
fn stateful_operator_under_model_and_connectivity_guards_is_analysis_invariant() {
    let source = module_src(
        r#"
            parameter integer TNOIMOD = 0 from [0:3];
            parameter integer TNODEOUT = 1;
            parameter real minr = $simparam("minr", 1.0e-3);
            parameter real rbi0 = 0.0;
            analog begin
                case (TNOIMOD)
                    0: I(p, n) <+ 0.0;
                    3: begin
                        if (TNODEOUT && !$port_connected(n)) begin
                            if ($port_connected(p))
                                I(p, n) <+ ddt(V(p, n));
                            else
                                I(n, p) <+ ddt(0.5 * V(p, n));
                        end
                    end
                endcase
                if (rbi0 >= minr && rbi0 > 0.0)
                    I(p, n) <+ ddt(V(p, n));
            end
        "#,
    );
    analyze(&source)
        .expect("model and elaborated-connectivity guards are fixed during an analysis");

    let runtime = module_src(
        r#"
            analog begin
                case (V(p, n) > 0.0)
                    1: I(p, n) <+ ddt(V(p, n));
                    default: I(p, n) <+ 0.0;
                endcase
            end
        "#,
    );
    let operator_offset = runtime
        .find("ddt(V(p, n))")
        .expect("operator source offset") as u32;
    let error = analyze(&runtime).expect_err("solution-dependent case must remain rejected");
    let CompileError::Semantic(error) = error else {
        panic!("expected semantic placement error, got {error}");
    };
    // The refusal names the operator's own span, not the enclosing statement's.
    assert_eq!(error.span.start, operator_offset);
    let diagnostic = error.kind.to_string();
    assert!(diagnostic.contains("'ddt' analog operator"), "{diagnostic}");
    assert!(
        diagnostic.contains("under runtime control flow"),
        "{diagnostic}"
    );
}

#[test]
fn stateful_operator_operands_receive_normal_semantic_lowering() {
    let module = analyze_one(&module_src(
        r#"
            real y, local_value;
            analog begin : scoped
                real local_value;
                local_value = V(p, n);
                y = ddt(local_value);
                I(p, n) <+ y;
            end
        "#,
    ));
    let assignment = flat_assignments(&module)
        .into_iter()
        .find(|assignment| assignment.target == "y")
        .expect("lowered y assignment");
    let Expression::Call(call) = &assignment.expression else {
        panic!(
            "ddt was not retained as a call, got {:?}",
            assignment.expression
        );
    };
    assert_eq!(call.name, "ddt");
    let Some(Expression::Identifier(identifier)) = call.args.first() else {
        panic!(
            "expected a lowered block-local identifier, got {:?}",
            call.args
        );
    };
    assert_ne!(identifier.name, "local_value");
    assert!(identifier.name.starts_with("local_value__blk"));
}

#[test]
fn pure_operators_noise_and_accesses_are_not_misclassified_as_stateful() {
    for expression in [
        "ddx(V(p, n), V(p, n))",
        "limexp(V(p, n))",
        "sin(V(p, n))",
        "white_noise(1.0)",
        "V(p, n)",
    ] {
        analyze(&module_src(&format!(
            r#"
                real y;
                analog begin
                    if (V(p, n) > 0.0)
                        y = {expression};
                    I(p, n) <+ y;
                end
            "#
        )))
        .unwrap_or_else(|error| {
            panic!("non-stateful expression '{expression}' was rejected: {error}")
        });
    }
}

#[test]
fn event_operators_remain_legal_in_event_expressions_but_not_in_event_bodies() {
    analyze(&module_src(
        r#"
            real y;
            analog begin
                @(cross(V(p, n), +1)) y = 1.0;
                @(above(V(p, n))) y = 2.0;
                @(timer(0.0, 1.0e-9)) y = 3.0;
                I(p, n) <+ y;
            end
        "#,
    ))
    .expect("cross/above/timer are mandated event expressions and run every evaluation");

    let error = analyze(&module_src(
        r#"
            real y;
            analog begin
                @(cross(V(p, n), +1)) y = ddt(V(p, n));
                I(p, n) <+ y;
            end
        "#,
    ))
    .expect_err("an event-controlled body must not conditionally execute ddt");
    let diagnostic = error.to_string();
    assert!(diagnostic.contains("'ddt' analog operator"), "{diagnostic}");
    assert!(
        diagnostic.contains("under runtime control flow"),
        "{diagnostic}"
    );
}

#[test]
fn absdelta_outside_a_digital_event_control_is_refused_by_its_rule() {
    for (body, site) in [
        (
            "@(absdelta(V(p, n), 0.05)) y = 1.0;",
            "absdelta in an analog block's event control",
        ),
        (
            "@(cross(V(p, n), 1) or absdelta(V(p, n), 0.05, 1n, 1m, 1)) y = 1.0;",
            "absdelta in an analog block's event control",
        ),
        (
            "y = absdelta(V(p, n), 0.05);",
            "absdelta in an analog expression",
        ),
    ] {
        let source = module_src(&format!(
            "real y;\nanalog begin\n{body}\nI(p, n) <+ y;\nend"
        ));
        let Err(CompileError::Semantic(error)) = analyze(&source) else {
            panic!("{body}: absdelta in an analog block passed semantic analysis");
        };
        assert_eq!(
            error.kind.code(),
            "VA-SEM-INVALID-ANALOG-OPERATOR",
            "{body}"
        );
        let message = error.to_string();
        assert!(message.contains(site), "{body}: {message}");
        assert!(
            message.contains(
                "VAMS-2023 5.10.3.4 allows absdelta only as the event of an initial or always block"
            ),
            "{body}: {message}"
        );
        let at = source.find("absdelta").expect("source names absdelta");
        assert_eq!(error.span.start as usize, at, "{body}: {message}");
    }

    // The legal form, a digital process's event, still analyzes.
    analyze(&module_src(
        "real s;\nalways @(absdelta(V(p, n), 0.05)) s = V(p, n);\nanalog I(p, n) <+ 0;",
    ))
    .expect("absdelta is the event of an always block");
}

#[test]
fn event_control_records_only_body_writes_and_covers_dynamic_arrays() {
    let module = analyze_one(&module_src(
        r#"
            integer selector;
            real values[0:2];
            real scalar, ordinary;
            analog begin
                ordinary = V(p, n);
                @(cross(V(p, n), +1)) begin
                    scalar = scalar + 1.0;
                    values[1] = scalar;
                    values[selector] = scalar;
                end
                I(p, n) <+ ordinary + scalar + values[0];
            end
        "#,
    ));

    let scalar = module
        .variables
        .iter()
        .position(|variable| variable.name == "scalar")
        .expect("scalar slot");
    let ordinary = module
        .variables
        .iter()
        .position(|variable| variable.name == "ordinary")
        .expect("ordinary slot");
    let selector = module
        .variables
        .iter()
        .position(|variable| variable.name == "selector")
        .expect("selector slot");
    let array = module.arrays.get("values").expect("array layout");
    let mut expected = vec![scalar];
    expected.extend(array.base..array.base + array.len);
    expected.sort_unstable();
    expected.dedup();

    assert_eq!(module.event_state_variables, expected);
    assert!(
        module
            .event_state_variables
            .iter()
            .all(|slot| module.variables[*slot].is_state),
        "every accepted/candidate event slot must carry canonical state metadata"
    );
    assert!(!module.variables[ordinary].is_state);
    assert!(!module.variables[selector].is_state);
    assert!(!module.event_state_variables.contains(&ordinary));
    assert!(!module.event_state_variables.contains(&selector));
    assert!(
        module
            .variables
            .iter()
            .enumerate()
            .filter(|(_, variable)| variable.name.starts_with("__guard"))
            .all(|(slot, _)| !module.event_state_variables.contains(&slot))
    );
}

#[test]
fn event_control_collects_runtime_loop_body_and_control_writes() {
    let module = analyze_one(&module_src(
        r#"
            parameter integer limit = 2;
            integer i;
            real count;
            analog begin
                @(timer(0.0, 1.0e-9))
                    for (i = 0; i < limit; i = i + 1)
                        count = count + 1.0;
                I(p, n) <+ count;
            end
        "#,
    ));

    let i = module
        .variables
        .iter()
        .position(|variable| variable.name == "i")
        .expect("loop variable slot");
    let count = module
        .variables
        .iter()
        .position(|variable| variable.name == "count")
        .expect("count slot");
    let mut expected = vec![i, count];
    expected.sort_unstable();
    assert_eq!(module.event_state_variables, expected);
    assert!(module.variables[i].is_state);
    assert!(module.variables[count].is_state);
}

#[test]
fn nested_user_functions_cannot_hide_stateful_analog_operators() {
    let source = module_src(
        r#"
            analog function real inner;
                input x;
                real x;
                begin
                    inner = ddt(x);
                end
            endfunction
            analog function real outer;
                input x;
                real x;
                begin
                    outer = inner(x);
                end
            endfunction
            real y;
            analog begin
                y = outer(V(p, n));
                I(p, n) <+ y;
            end
        "#,
    );
    let operator_offset = source.find("ddt(x)").expect("operator source offset") as u32;
    let error = analyze(&source).expect_err("nested inlining must retain operator restrictions");
    let CompileError::Semantic(error) = error else {
        panic!("expected semantic placement error, got {error}");
    };
    assert_eq!(error.span.start, operator_offset);
    let diagnostic = error.kind.to_string();
    assert!(diagnostic.contains("'ddt' analog operator"), "{diagnostic}");
    assert!(
        diagnostic.contains("inside a user-defined analog function"),
        "{diagnostic}"
    );
}

#[test]
fn constant_arithmetic_preserves_integer_and_real_literal_types() {
    let module = analyze_one(&module_src(
        r#"
            parameter real integer_division = 1 / 2;
            parameter real real_division = 1 / 2.0;
            parameter integer denominator = 2;
            parameter real dependent_integer_division = 1 / denominator;
            parameter real promoted_division = 1.0 / denominator;
            parameter real shaped[dependent_integer_division:0] = '{1.0};
            analog I(p, n) <+ V(p, n);
        "#,
    ));

    let defaults = module
        .parameters
        .iter()
        .map(|parameter| (parameter.name.as_str(), parameter.default))
        .collect::<HashMap<_, _>>();
    assert_eq!(defaults["integer_division"], Some(0.0));
    assert_eq!(defaults["real_division"], Some(0.5));
    assert_eq!(defaults["dependent_integer_division"], None);
    assert_eq!(defaults["promoted_division"], None);
}

#[test]
fn based_integer_constants_keep_signed_and_large_exact_values() {
    let module = analyze_one(&module_src(
        r#"
            parameter integer neg_one = 8'shFF;
            parameter integer truncated = 4'h1F;
            parameter real exact_large = 54'h20_0000_0000_0000;
            parameter integer width = 4'b0011;
            parameter real shaped[width:0] = '{1.0, 2.0, 3.0, 4.0};
            analog I(p, n) <+ V(p, n);
        "#,
    ));

    let defaults = module
        .parameters
        .iter()
        .map(|parameter| (parameter.name.as_str(), parameter.default))
        .collect::<HashMap<_, _>>();
    assert_eq!(defaults["neg_one"], Some(-1.0));
    assert_eq!(defaults["truncated"], Some(15.0));
    assert_eq!(defaults["exact_large"], Some(9_007_199_254_740_992.0));
    assert_eq!(defaults["width"], Some(3.0));

    let shaped = module
        .parameters
        .iter()
        .find(|parameter| parameter.name == "shaped")
        .expect("based-literal-shaped parameter array");
    assert_eq!(shaped.dimensions.len(), 1);
    assert!(matches!(
        shaped.dimensions[0].left,
        Expression::Identifier(ref identifier) if identifier.name == "width"
    ));
}

#[test]
fn numeric_literal_expression_types_match_the_lexer_token_kind() {
    let module = analyze_one(&module_src(
        r#"
            real from_integer;
            real from_real;
            analog begin
                from_integer = 1;
                from_real = 1.0;
                I(p, n) <+ V(p, n);
            end
        "#,
    ));

    let assignments = flat_assignments(&module);
    let from_integer = assignments
        .iter()
        .find(|assignment| assignment.target == "from_integer")
        .expect("integer-literal assignment");
    let from_real = assignments
        .iter()
        .find(|assignment| assignment.target == "from_real")
        .expect("real-literal assignment");
    assert_eq!(from_integer.expr_type, ValueType::Integer);
    assert_eq!(from_real.expr_type, ValueType::Real);
}

#[test]
fn bitwise_and_shift_operators_reject_real_operands() {
    for (expression, offending_text) in [
        ("~value", "value"),
        ("value & 1", "value"),
        ("1 | value", "value"),
        ("value ^ 1", "value"),
        ("value << 1", "value"),
        ("1 >> value", "value"),
        ("V(p, n) >> 1", "V(p, n)"),
        ("sin(value << 1)", "value"),
        ("$foo(value & 1)", "value"),
    ] {
        let source = module_src(&format!(
            "real value; integer result; analog begin result = {expression}; I(p, n) <+ V(p, n); end"
        ));
        let expression_offset = source.find(expression).expect("operator expression");
        let expected_offset = expression_offset
            + expression
                .find(offending_text)
                .expect("offending operand inside expression");
        let error = analyze(&source).expect_err("real bitwise operand must be rejected");
        let CompileError::Semantic(error) = error else {
            panic!("expected semantic diagnostic, got {error:?}");
        };
        assert_eq!(error.span.start, expected_offset as u32, "{expression}");
        let message = error.to_string();
        assert!(
            message.contains("expected integer"),
            "{expression}: {message}"
        );
        assert!(
            message.contains("found real") || message.contains("found nature_access"),
            "{expression}: {message}"
        );
    }
}

#[test]
fn bitwise_and_shift_operators_accept_integer_and_boolean_operands() {
    analyze(&module_src(
        r#"
            integer result;
            analog begin
                result = ~(1 << 2);
                result = (1 < 2) & (3 == 3);
                I(p, n) <+ V(p, n);
            end
        "#,
    ))
    .expect("integer and comparison-result operands are legal");
}

/// A brace list `{...}` is a filter vector, as Spectre and pre-2.3 libraries
/// write it, the same as `'{...}`.
#[test]
fn filter_vectors_read_a_brace_list_as_the_vector() {
    for operator in ["laplace_nd", "zi_nd"] {
        let suffix = if operator.starts_with("zi_") {
            ", 1.0e-6"
        } else {
            ""
        };
        analyze(&module_src(&format!(
            "analog I(p, n) <+ {operator}(V(p, n), {{1.0}}, {{1.0, 1.0e-6}}{suffix});"
        )))
        .unwrap_or_else(|error| panic!("{operator}: {error}"));
    }
}

/// A brace list given to an unpacked parameter or variable array is its
/// value, nested lists are its rows, and an instance override reads one the
/// same way.
#[test]
fn a_brace_list_is_the_value_of_an_unpacked_array() {
    analyze(&module_src(
        "parameter real a[0:2] = {1.0, 2.0, 3.0};
         parameter real grid[0:1][0:1] = {{1.0, 2.0}, {3.0, 4.0}};
         parameter real zeros[0:3] = {4{0.0}};
         real v[0:1] = {0.5, 0.25};
         analog I(p, n) <+ (a[2] + grid[1][0] + zeros[3] + v[0]) * V(p, n);",
    ))
    .expect("brace lists are array values in declarations");
}

/// A coefficient may read a variable that holds an expression of parameters,
/// as `fp = gbw / gain` before the filter, and folds to its number. A
/// variable assigned under a condition, or from a probe, is not fixed for the
/// instance and is left for the converter to refuse.
#[test]
fn a_laplace_coefficient_may_read_a_variable_computed_from_parameters() {
    fn denominator(body: &str) -> Vec<Expression> {
        let module = analyze_one(&module_src(&format!(
            "parameter real gain = 1e5, gbw = 1e6;
             real fp, tau;
             analog begin
                 {body}
                 V(p, n) <+ laplace_nd(V(p), '{{1.0}}, {{1.0, tau}});
             end"
        )));
        let Expression::Call(call) = &module.contributions[0].expression else {
            panic!(
                "expected the filter call: {:?}",
                module.contributions[0].expression
            );
        };
        let Expression::ArrayLiteral(vector) = &call.args[2] else {
            panic!("expected the denominator vector: {:?}", call.args[2]);
        };
        vector
            .elements
            .iter()
            .map(|element| match element {
                ArrayLiteralElement::Value(value) => value.clone(),
                other => panic!("unexpected element {other:?}"),
            })
            .collect()
    }
    let folded = denominator("fp = gbw / gain; tau = 1.0 / (6.283185307179586 * fp);");
    let Expression::Number(tau) = &folded[1] else {
        panic!("tau folds to its number: {folded:?}");
    };
    assert!((tau.value - 1.0 / (std::f64::consts::TAU * 10.0)).abs() < 1e-15);
    for body in [
        "tau = 1e-6; if (V(p) > 0.5) tau = 2e-6;",
        "tau = 1e-6 + V(p) * 1e-9;",
        "tau = 1e-6; begin : inner real gbw; gbw = V(p); tau = gbw; end",
    ] {
        assert!(
            !matches!(denominator(body)[1], Expression::Number(_)),
            "{body}: tau is not fixed for the instance"
        );
    }
}

#[test]
fn filter_vectors_reject_bare_scalars_without_losing_authorized_null_zeros() {
    let scalar_source = module_src("analog I(p, n) <+ laplace_nd(V(p, n), 1.0, '{1.0, 1.0});");
    let expected_offset = scalar_source.find("1.0").expect("scalar operand");
    let error = analyze(&scalar_source).expect_err("scalar is not a coefficient vector");
    let CompileError::Semantic(error) = error else {
        panic!("expected semantic diagnostic, got {error:?}");
    };
    assert_eq!(error.span.start, expected_offset as u32);
    assert!(error.to_string().contains("scalar expression"));

    analyze(&module_src(
        "analog I(p, n) <+ laplace_zp(V(p, n),, '{-1.0, 0.0});",
    ))
    .expect("the zero-vector null is authorized for laplace_zp");
    analyze(&module_src(
        "analog I(p, n) <+ zi_zd(V(p, n),, '{1.0}, 1.0e-6);",
    ))
    .expect("the zero-vector null is authorized for zi_zd");
}

#[test]
fn assigned_filters_preserve_authorized_null_zeros() {
    for operator in ["laplace_zp", "laplace_zd", "zi_zp", "zi_zd"] {
        let denominator = if operator.ends_with("zp") {
            "'{-1.0, 0.0}"
        } else {
            "'{1.0, 1.0}"
        };
        let timing = if operator.starts_with("zi_") {
            ", 1.0e-6"
        } else {
            ""
        };
        analyze(&module_src(&format!(
            "real y; analog begin
             y = 2.0 * {operator}(V(p,n),, {denominator}{timing});
             I(p,n) <+ y; end"
        )))
        .unwrap_or_else(|error| panic!("{operator}: {error}"));
    }
    for expression in [
        "sin()",
        "sin(,)",
        "laplace_zp(, '{-1.0,0.0}, '{-1.0,0.0})",
        "laplace_zp(V(p,n),,)",
        "zi_zp(V(p,n),, '{-1.0,0.0},)",
    ] {
        analyze(&module_src(&format!(
            "real y; analog begin y = {expression}; I(p,n) <+ y; end"
        )))
        .expect_err("invalid omissions remain errors in assignments");
    }
}

#[test]
fn filter_assignment_pattern_replication_materializes_nested_and_zero_counts() {
    analyze(&module_src(
        "analog I(p, n) <+ laplace_nd(V(p, n), '{2{2{1.0}}}, '{1.0, 1.0, 1.0, 1.0});",
    ))
    .expect("nested Laplace replication materializes at the semantic boundary");
    analyze(&module_src(
        "analog I(p, n) <+ zi_nd(V(p, n), '{0{9.0}, 0.5}, '{1.0}, 1.0e-6);",
    ))
    .expect("zero-count Zi replication contributes no vector elements");
}

#[test]
fn filter_replication_counts_and_operand_budgets_fail_before_allocation() {
    for (count, expected) in [
        ("2.0", "must be an integer constant"),
        ("-1", "cannot be negative"),
        ("4611686018427387904", "this computer can count"),
        ("1021", "holds at most 1020"),
    ] {
        let source = module_src(&format!(
            "analog I(p, n) <+ laplace_nd(V(p, n), '{{{count}{{1.0, 1.0, 1.0, 1.0, 1.0}}}}, '{{1.0, 1.0, 1.0, 1.0, 1.0}});"
        ));
        let error = analyze(&source)
            .expect_err("invalid or unsafe replication count must fail")
            .to_string();
        assert!(error.contains(expected), "unexpected diagnostic: {error}");
    }

    analyze(&module_src(
        "analog I(p, n) <+ laplace_nd(V(p, n), '{1020{1.0}}, '{1020{1.0}});",
    ))
    .expect("the per-vector materialization boundary is accepted");
    analyze(&module_src(
        "analog I(p, n) <+ zi_nd(V(p, n), '{1019{1.0}}, '{1.0}, 1.0e-6);",
    ))
    .expect("the complete Zi runtime operand boundary is accepted");

    let error = analyze(&module_src(
        r#"
            parameter integer repeats = 2;
            analog I(p, n) <+ laplace_nd(V(p, n), '{repeats{1.0}}, '{1.0, 1.0});
        "#,
    ))
    .expect_err("an overridable parameter cannot change executable operand shape")
    .to_string();
    assert!(error.contains("instance-invariant"), "{error}");
}

/// A condition nested in a block is snapshotted under that block's guard, so
/// it is evaluated exactly where the source evaluates it. Hoisted out of the
/// block, `abs(1.0 / den)` divided by a local the untaken block never wrote.
#[test]
fn a_nested_condition_snapshot_is_gated_by_its_enclosing_block() {
    let m = analyze_one(&module_src(
        r#"
            real g, den;
            analog begin
                g = 1.0;
                if (V(p, n) > 10.0) begin
                    den = V(p, n);
                    if (abs(1.0 / den) < 10.0) g = 2.0;
                end
                I(p, n) <+ g * V(p, n);
            end
            "#,
    ));
    let snapshots = flat_assignments(&m)
        .into_iter()
        .filter(|assignment| assignment.target.starts_with("__guard"))
        .collect::<Vec<_>>();
    let [outer, inner] = snapshots.as_slice() else {
        panic!("two condition snapshots, got {snapshots:?}");
    };
    // The outer condition sits at the top level and is evaluated on every
    // path, as written.
    assert_eq!(outer.expression_guard, AnalogSiteGuard::None);
    assert!(matches!(outer.expression, Expression::Binary(_)));
    // The inner one is `outer ? condition : 0`.
    assert_eq!(inner.expression_guard, AnalogSiteGuard::Select);
    let Expression::Conditional(gate) = &inner.expression else {
        panic!("the nested snapshot is gated: {:?}", inner.expression);
    };
    assert!(
        matches!(&*gate.condition, Expression::Identifier(guard) if guard.name == outer.target),
        "gated by the enclosing block's own snapshot: {:?}",
        gate.condition
    );
    assert!(matches!(&*gate.then_expr, Expression::Binary(_)));
    assert!(matches!(&*gate.else_expr, Expression::Number(zero) if zero.value == 0.0));
}

/// The equation `idt` appends after the analog body is guarded by the
/// conditions around the call, spelled out in the parameters they read: no
/// condition snapshot of the body is readable there. A `case` nested in an
/// `if` snapshots its selector as `outer ? enabled : 0`, so the outer
/// snapshot sits inside a conditional and is expanded there too.
#[test]
fn a_nested_integrator_guard_reads_no_condition_snapshot() {
    let m = analyze_one(&module_src(
        r#"
            parameter integer enabled = 1;
            real result;
            analog begin
                if (enabled > 0) begin
                    case (enabled)
                        1: result = idt(V(p, n));
                        default: result = 0.25;
                    endcase
                end else result = 0.25;
                I(p, n) <+ result;
            end
            "#,
    ));
    let equation = m
        .contributions
        .iter()
        .find(|contribution| contribution.branch.starts_with("__idt_out"))
        .expect("the integrator's equation");
    let Expression::Conditional(guarded) = &equation.expression else {
        panic!("the equation is guarded: {:?}", equation.expression);
    };
    let mut snapshots = Vec::new();
    visit_expression(&guarded.condition, &mut |expression| {
        if let Expression::Identifier(identifier) = expression
            && identifier.name.starts_with("__guard")
        {
            snapshots.push(identifier.name.clone());
        }
    });
    assert!(snapshots.is_empty(), "the guard reads {snapshots:?}");
}

#[test]
fn conditional_assignment_lowered_to_guarded_expression() {
    let m = analyze_one(&module_src(
        r#"
            parameter integer mode = 0;
            real x;
            analog begin
                if (mode > 0)
                    x = 1.0;
                else
                    x = 2.0;
                I(p, n) <+ x * V(p, n);
            end
            "#,
    ));
    // Guard snapshot + the two guarded branch assignments
    assert_eq!(flat_assignments(&m).len(), 3);
    // The condition is snapshotted once so branch bodies cannot
    // perturb it
    assert!(flat_assignments(&m)[0].target.starts_with("__guard"));
    // Both branch assignments must be guarded conditionals, not raw values
    assert!(matches!(
        flat_assignments(&m)[1].expression,
        Expression::Conditional(_)
    ));
    assert!(matches!(
        flat_assignments(&m)[2].expression,
        Expression::Conditional(_)
    ));
    // The else-branch guard preserves the previous value via the variable
    let Expression::Conditional(c) = &flat_assignments(&m)[2].expression else {
        unreachable!()
    };
    assert!(matches!(*c.else_expr, Expression::Identifier(_)));
}

#[test]
fn branch_body_cannot_perturb_its_own_guard() {
    // The classic NOT_GIVEN defaulting idiom: only ONE arm may run.
    // Without condition snapshotting the then-branch assignment makes
    // the re-evaluated else-guard true as well.
    let m = analyze_one(&module_src(
        r#"
            real t;
            analog begin
                t = -1.0;
                if (t < 0.0)
                    t = 25.0;
                else
                    t = t + 273.15;
                I(p, n) <+ t * 1e-6 * V(p, n);
            end
            "#,
    ));

    // Emulate the VM: execute assignments in order over a variable map
    let mut vars: std::collections::HashMap<&str, f64> = std::collections::HashMap::new();
    fn eval(expr: &Expression, vars: &std::collections::HashMap<&str, f64>) -> f64 {
        match expr {
            Expression::Number(n) => n.value,
            Expression::Identifier(id) => vars.get(id.name.as_str()).copied().unwrap_or(0.0),
            Expression::Unary(u) => {
                let v = eval(&u.operand, vars);
                match u.op {
                    UnaryOp::ToInteger => {
                        f64::from(crate::integer_runtime::real_to_integer(v).unwrap())
                    }
                    UnaryOp::Neg => -v,
                    UnaryOp::Pos | UnaryOp::ToReal => v,
                    UnaryOp::ArrayIndex { lower, len } => {
                        crate::array_index::checked_array_slot(v, 0, len as usize, lower).unwrap()
                            as f64
                    }
                    UnaryOp::Not => f64::from(v == 0.0),
                    UnaryOp::BitNot => !(v as i64) as f64,
                }
            }
            Expression::Binary(b) => {
                let l = eval(&b.left, vars);
                let r = eval(&b.right, vars);
                match b.op {
                    BinaryOp::Add => l + r,
                    BinaryOp::Lt => f64::from(l < r),
                    BinaryOp::And => f64::from(l != 0.0 && r != 0.0),
                    _ => f64::NAN,
                }
            }
            Expression::Conditional(c) => {
                if eval(&c.condition, vars) != 0.0 {
                    eval(&c.then_expr, vars)
                } else {
                    eval(&c.else_expr, vars)
                }
            }
            _ => f64::NAN,
        }
    }
    for assign in flat_assignments(&m) {
        let value = eval(&assign.expression, &vars);
        // Keys live as long as the module borrow
        let key: &str = Box::leak(assign.target.to_string().into_boxed_str());
        vars.insert(key, value);
    }
    assert_eq!(
        vars.get("t").copied(),
        Some(25.0),
        "only the then-arm may execute; got {vars:?}"
    );
}

#[test]
fn conditional_contribution_contributes_zero_when_inactive() {
    let m = analyze_one(&module_src(
        r#"
            parameter integer on = 1;
            analog begin
                if (on)
                    I(p, n) <+ V(p, n);
            end
            "#,
    ));
    assert_eq!(m.contributions.len(), 1);
    let Expression::Conditional(c) = &m.contributions[0].expression else {
        panic!("expected guarded contribution");
    };
    let Expression::Number(zero) = &*c.else_expr else {
        panic!("expected zero fallback");
    };
    assert_eq!(zero.value, 0.0);
}

#[test]
fn for_loop_unrolls_statically() {
    let m = analyze_one(&module_src(
        r#"
            integer i;
            real x;
            analog begin
                for (i = 0; i < 3; i = i + 1)
                    x = x + 1.0;
            end
            "#,
    ));
    let assignments = flat_assignments(&m);
    assert_eq!(
        assignments
            .iter()
            .map(|assignment| assignment.target.as_str())
            .collect::<Vec<_>>(),
        ["i", "x", "i", "x", "i", "x", "i"]
    );
    assert_eq!(
        assignments
            .iter()
            .filter(|assignment| assignment.target == "i")
            .map(|assignment| constant_value(&assignment.expression))
            .collect::<Vec<_>>(),
        [0.0, 1.0, 2.0, 3.0]
    );
    assert!(
        m.statements
            .iter()
            .all(|statement| !matches!(statement, AnalyzedStatement::Loop(_)))
    );
}

#[test]
fn large_constant_for_loop_lowers_to_runtime_loop() {
    let m = analyze_one(&module_src(
        r#"
            integer i;
            real x;
            analog begin
                for (i = 0; i < 40; i = i + 1)
                    x = x + 1.0;
            end
            "#,
    ));
    assert!(
        m.statements
            .iter()
            .any(|stmt| matches!(stmt, AnalyzedStatement::Loop(_))),
        "large constant loops should stay compact instead of being unrolled"
    );
}

#[test]
fn localparam_becomes_computed_variable() {
    let m = analyze_one(&module_src(
        r#"
            parameter real w = 2.0;
            localparam real area = w * 3.0;
            analog I(p, n) <+ area * V(p, n);
            "#,
    ));
    assert!(m.variables.iter().any(|v| v.name == "area"));
    assert_eq!(flat_assignments(&m).len(), 1);
    assert_eq!(flat_assignments(&m)[0].target.as_str(), "area");
}

#[test]
fn dimensioned_localparam_becomes_element_storage_not_a_scalar() {
    // 1658bfb80 gave localparam arrays element storage, so the refusal this
    // test used to expect ("array-valued localparam storage and indexing are
    // not implemented") is gone. Either spelling of the default, `'{...}` or
    // the older brace list, becomes element storage, never a scalar.
    for default in ["'{1.0, 2.0}", "{1.0, 2.0}"] {
        let module = analyze_one(&module_src(&format!(
            "localparam real taps[0:1] = {default};
             analog I(p, n) <+ taps[0] * V(p, n);"
        )));
        assert_eq!(module.arrays["taps"].len, 2);
        assert!(
            !module
                .variables
                .iter()
                .any(|variable| variable.name == "taps")
        );
    }
}

#[test]
fn variable_initializer_recorded() {
    let m = analyze_one(&module_src(
        r#"
            real x = 4.5;
            analog I(p, n) <+ x * V(p, n);
            "#,
    ));
    assert_eq!(flat_assignments(&m).len(), 1);
    assert_eq!(flat_assignments(&m)[0].target.as_str(), "x");
}

#[test]
fn named_branch_contribution_resolves_nodes() {
    let m = analyze_one(&module_src(
        r#"
            branch (p, n) res;
            analog I(res) <+ V(res) / 2.0;
            "#,
    ));
    assert_eq!(m.contributions.len(), 1);
    assert_eq!(m.contributions[0].branch.as_str(), "p,n");
    assert!(m.contributions[0].is_current);
}

#[test]
fn parameter_default_out_of_range_is_preserved_for_instance_validation() {
    let result = analyze(&module_src(
        r#"
            parameter real r = -1.0 from (0:inf);
            analog I(p, n) <+ V(p, n) / r;
            "#,
    ));
    let analyzed = result.expect("declared defaults may be out-of-range placeholders");
    let parameter = &analyzed.modules["dut"].parameters[0];
    assert_eq!(parameter.default, Some(-1.0));
    assert!(parameter.range.as_ref().unwrap().min_exclusive);
}

#[test]
fn exclude_without_from_keeps_its_exclusions_on_an_unbounded_range() {
    let m = analyze_one(&module_src(
        r#"
            parameter real forbidden = 2.0;
            parameter real lp = 1.0e-8 exclude 0.0 exclude forbidden exclude 2 * forbidden;
            analog I(p, n) <+ lp * V(p, n);
            "#,
    ));
    let range = m.parameters[1].range.as_ref().expect("exclude-only range");
    assert_eq!((range.min, range.max), (None, None));
    assert_eq!((&range.min_parameter, &range.max_parameter), (&None, &None));
    assert!(range.min_expression.is_none() && range.max_expression.is_none());
    assert!(!range.min_exclusive && !range.max_exclusive);
    assert_eq!(range.exclude, [0.0]);
    assert_eq!(range.exclude_parameters, [SmolStr::from("forbidden")]);
    assert_eq!(range.exclude_expressions.len(), 1);
    assert!(range.contains(1.0e-8) && !range.contains(0.0));
}

#[test]
fn parameter_default_composites_may_reference_only_earlier_parameters() {
    analyze(&module_src(
        r#"
            parameter real first = 2.0;
            parameter real second = (first + 1.0) * (first > 0.0 ? first : 1.0);
            analog I(p, n) <+ second * V(p, n);
            "#,
    ))
    .expect("composite default may reference an earlier parameter");

    let error = analyze(&module_src(
        r#"
            parameter real first = (later + 1.0) * 2.0;
            parameter real later = 3.0;
            analog I(p, n) <+ first * V(p, n);
            "#,
    ))
    .expect_err("composite forward reference must be rejected")
    .to_string();
    assert!(
        error.contains("reads parameter 'later', which is declared later"),
        "{error}"
    );

    let error = analyze(&module_src(
        r#"
            parameter real recursive = recursive + 1.0;
            analog I(p, n) <+ recursive * V(p, n);
            "#,
    ))
    .expect_err("self reference must be rejected")
    .to_string();
    assert!(error.contains("references itself"), "{error}");
}

#[test]
fn parameter_array_metadata_preserves_dynamic_multidimensional_bounds() {
    let module = analyze_one(&module_src(
        r#"
            parameter integer seed = 2;
            parameter integer count = seed;
            parameter real taps[count:0][1:count] = '{
                '{1.0, 2.0}, '{3.0, 4.0}, '{5.0, 6.0}
            };
            parameter integer codes[2:0] = '{2, 1, 0};
            analog I(p, n) <+ V(p, n);
            "#,
    ));

    let taps = module
        .parameters
        .iter()
        .find(|parameter| parameter.name == "taps")
        .expect("parameter array retained");
    assert!(taps.is_public);
    assert_eq!(taps.param_type, ParamType::Real);
    assert_eq!(taps.value_type, ValueType::Real);
    assert_eq!(taps.dimensions.len(), 2);
    assert!(matches!(
        taps.dimensions[0].left,
        Expression::Identifier(ref identifier) if identifier.name == "count"
    ));
    assert!(matches!(
        taps.dimensions[0].right,
        Expression::Number(ref number) if number.value == 0.0
    ));
    assert!(matches!(
        taps.dimensions[1].left,
        Expression::Number(ref number) if number.value == 1.0
    ));
    assert!(matches!(
        taps.dimensions[1].right,
        Expression::Identifier(ref identifier) if identifier.name == "count"
    ));
    assert!(
        taps.default.is_none(),
        "arrays have no folded scalar default"
    );
    assert!(matches!(
        taps.default_expr,
        Some(Expression::ArrayLiteral(_))
    ));

    let codes = module
        .parameters
        .iter()
        .find(|parameter| parameter.name == "codes")
        .expect("integer parameter array retained");
    assert_eq!(codes.param_type, ParamType::Integer);
    assert_eq!(codes.value_type, ValueType::Integer);
    assert_eq!(codes.dimensions.len(), 1);
    assert!(matches!(
        codes.dimensions[0].left,
        Expression::Number(ref number) if number.value == 2.0
    ));
    assert!(matches!(
        codes.dimensions[0].right,
        Expression::Number(ref number) if number.value == 0.0
    ));
}

#[test]
fn parameter_arrays_require_explicit_numeric_type_and_default() {
    for (declaration, expected) in [
        (
            "parameter taps[0:1] = '{1.0, 2.0};",
            "needs an explicit element type",
        ),
        (
            "parameter real taps[0:1];",
            "Parameter array 'taps' needs a default value",
        ),
        (
            "parameter string taps[0:1] = '{\"a\", \"b\"};",
            "Parameter array 'taps' holds strings",
        ),
        (
            "parameter real taps[0:1] = 1.0;",
            "expected constant assignment pattern",
        ),
    ] {
        let error = analyze(&module_src(&format!(
            "{declaration}\nanalog I(p, n) <+ V(p, n);"
        )))
        .expect_err("invalid parameter-array declaration must fail")
        .to_string();
        assert!(error.contains(expected), "unexpected diagnostic: {error}");
    }
}

#[test]
fn parameter_array_defaults_require_exact_rectangular_shape_when_bounds_resolve() {
    for (declaration, expected) in [
        (
            "parameter real taps[0:1] = '{1.0};",
            "dimension 1 has 1 elements",
        ),
        (
            "parameter real taps[0:1][1:0] = '{'{1.0, 2.0}, 3.0};",
            "contains a scalar before the final dimension",
        ),
        (
            "parameter real taps[0:0] = '{'{1.0}};",
            "contains an unexpected nested pattern",
        ),
    ] {
        let error = analyze(&module_src(&format!(
            "{declaration}\nanalog I(p, n) <+ V(p, n);"
        )))
        .expect_err("malformed parameter-array shape must fail")
        .to_string();
        assert!(error.contains(expected), "unexpected diagnostic: {error}");
    }
}

#[test]
fn parameter_array_replication_materializes_nested_patterns_without_mutating_source_ast() {
    let analyzed = analyze(&module_src(
        r#"
            parameter integer repeats = 2;
            parameter real taps[0:1][0:2] = '{repeats{'{3{0.25}}}};
            analog I(p, n) <+ V(p, n);
            "#,
    ))
    .expect("nested parameter-array replication is valid");
    let module = analyzed
        .modules
        .values()
        .next()
        .expect("one analyzed module");
    let Expression::ArrayLiteral(outer) = module.parameters[1]
        .default_expr
        .as_ref()
        .expect("materialized array default")
    else {
        panic!("expected array default");
    };
    assert_eq!(outer.elements.len(), 2);
    assert!(outer.first_replication().is_none());
    for element in &outer.elements {
        let ArrayLiteralElement::Value(Expression::ArrayLiteral(inner)) = element else {
            panic!("expected nested assignment pattern");
        };
        assert_eq!(inner.elements.len(), 3);
        assert!(inner.first_replication().is_none());
    }

    let source_module = analyzed
        .source
        .items
        .iter()
        .find_map(|item| match item {
            Item::Module(module) => Some(module),
            _ => None,
        })
        .expect("retained source module");
    let Expression::ArrayLiteral(source_default) = source_module.parameters[1]
        .default
        .as_ref()
        .expect("source array default")
    else {
        panic!("expected retained source array default");
    };
    assert!(source_default.first_replication().is_some());
}

#[test]
fn parameter_array_zero_and_unsafe_replication_counts_are_diagnostic() {
    analyze(&module_src(
        r#"
            parameter real taps[0:1] = '{0{9.0}, 1.0, 2.0};
            analog I(p, n) <+ V(p, n);
            "#,
    ))
    .expect("zero replication contributes no initializer elements");

    for (count, expected) in [
        ("2.0", "must be an integer constant"),
        ("-1", "cannot be negative"),
        ("4611686018427387904", "this computer can count"),
        (
            (crate::semantic::max_array_elements() / 5 + 1)
                .to_string()
                .as_str(),
            "but holds at most",
        ),
    ] {
        let error = analyze(&module_src(&format!(
            "parameter real taps[0:0] = '{{{count}{{1.0, 2.0, 3.0, 4.0, 5.0}}}};\nanalog I(p, n) <+ V(p, n);"
        )))
        .expect_err("invalid or unsafe parameter replication must fail")
        .to_string();
        assert!(error.contains(expected), "unexpected diagnostic: {error}");
    }
}

#[test]
fn parameter_array_shape_uses_transitive_declared_defaults() {
    let error = analyze(&module_src(
        r#"
            parameter integer seed = 2;
            parameter integer count = seed;
            parameter real taps[count:0] = '{1.0, 2.0};
            analog I(p, n) <+ V(p, n);
            "#,
    ))
    .expect_err("declared default chain implies three elements")
    .to_string();
    assert!(error.contains("dimension 1 has 2 elements"), "{error}");
}

#[test]
fn parameter_array_bound_shifts_and_storage_limits_fail_closed() {
    for (bound, expected) in [
        ("1 << 1.0e100", "expected integer"),
        (
            format!("0:{}", crate::semantic::max_array_elements()).as_str(),
            "more than this computer's memory holds",
        ),
    ] {
        let range = if bound.contains(':') {
            bound.to_string()
        } else {
            format!("{bound}:0")
        };
        let error = analyze(&module_src(&format!(
            "parameter real taps[{range}] = '{{1.0}};\nanalog I(p, n) <+ V(p, n);"
        )))
        .expect_err("unsafe parameter-array shape must fail")
        .to_string();
        assert!(error.contains(expected), "unexpected diagnostic: {error}");
    }

    analyze(&module_src(
        r#"
            parameter real negative_count[1 << -1:0] = '{1.0};
            parameter real wide_count[1 << 64:0] = '{1.0};
            analog I(p, n) <+ V(p, n);
        "#,
    ))
    .expect("unsigned out-of-width shift counts have the defined zero result");

    let dimensions = "[0:0]".repeat(MAX_PARAMETER_ARRAY_RANK + 1);
    let error = analyze(&module_src(&format!(
        "parameter real taps{dimensions} = '{{1.0}};\nanalog I(p, n) <+ V(p, n);"
    )))
    .expect_err("excessive rank must fail")
    .to_string();
    assert!(error.contains("at most 16 dimensions"), "{error}");
}

#[test]
fn integer_parameter_array_elements_obey_scalar_integer_contract() {
    for (declarations, expected) in [
        (
            "parameter integer codes[0:0] = '{2147483647.5};",
            "expected 32-bit integer array element",
        ),
        (
            "parameter integer codes[0:0] = '{2147483648};",
            "expected 32-bit integer array element",
        ),
        (
            "parameter real half = -2147483648.5; parameter integer codes[0:0] = '{half};",
            "expected 32-bit integer array element",
        ),
    ] {
        let error = analyze(&module_src(&format!(
            "{declarations}\nanalog I(p, n) <+ V(p, n);"
        )))
        .expect_err("invalid integer array element must fail")
        .to_string();
        assert!(error.contains(expected), "unexpected diagnostic: {error}");
    }
}

#[test]
fn parameter_array_uses_do_not_acquire_scalar_semantics() {
    let error = analyze(&module_src(
        "parameter real taps[0:0] = '{1.0};\nanalog I(p, n) <+ taps * V(p, n);",
    ))
    .expect_err("a whole parameter array is not a scalar operand")
    .to_string();
    assert!(
        error.contains("Parameter array 'taps' cannot be used as a single value"),
        "unexpected diagnostic: {error}"
    );

    // c4803e791 gave numeric parameter arrays executable element storage, so
    // the indexed-access refusal this test used to expect is gone. An indexed
    // read must reach the element cell, never a scalar named after the array.
    let module = analyze_one(&module_src(
        "parameter real taps[0:0] = '{1.0};\nanalog I(p, n) <+ taps[0] * V(p, n);",
    ));
    assert!(module.arrays.contains_key("taps"));
    assert!(
        !module
            .variables
            .iter()
            .any(|variable| variable.name == "taps")
    );
    assert!(matches!(
        &module.contributions[0].expression,
        Expression::Binary(binary)
            if matches!(&*binary.left, Expression::Identifier(read) if read.name == "taps[0]")
    ));
}

#[test]
fn model_parameter_array_shape_cannot_read_instance_only_storage() {
    let error = analyze(&module_src(
        r#"
            (* type = "instance" *) parameter integer width = 1;
            parameter real taps[0:width-1] = '{1.0};
            analog I(p, n) <+ V(p, n);
            "#,
    ))
    .expect_err("shared model shape cannot depend on instance-only storage")
    .to_string();
    assert!(
        error.contains("cannot depend on an instance parameter that has no model storage"),
        "{error}"
    );
}

#[test]
fn every_element_of_a_parameter_array_meets_its_range() {
    analyze(&module_src(
        r#"
            parameter real taps[0:1] = '{1.0, 2.0} from [0:2] exclude 1.5;
            analog I(p, n) <+ V(p, n);
            "#,
    ))
    .expect("elements inside the range are accepted");
    let error = analyze(&module_src(
        r#"
            parameter real taps[0:2] = '{1.0, 1.5, 3.0} from [0:2] exclude 1.5;
            analog I(p, n) <+ V(p, n);
            "#,
    ))
    .expect_err("elements outside the range are refused")
    .to_string();
    assert!(
        error.contains("Element 'taps[1]' is 1.5"),
        "unexpected diagnostic: {error}"
    );
}

#[test]
fn parameter_array_bounds_reject_invalid_parameter_dependencies() {
    for (declarations, expected) in [
        (
            "parameter real taps[taps:1] = '{1.0};",
            "references parameter 'taps' itself",
        ),
        (
            "parameter real taps[later:1] = '{1.0}; parameter integer later = 1;",
            "reads parameter 'later', which is declared later",
        ),
        (
            "parameter real first[0:1] = '{1.0, 2.0}; parameter real second[first:1] = '{1.0};",
            "reads parameter array 'first'",
        ),
        (
            "parameter real taps[missing:1] = '{1.0};",
            "reads 'missing', which is not declared",
        ),
        (
            "parameter string label = \"x\"; parameter real taps[label:1] = '{1.0};",
            "string parameter 'label'",
        ),
    ] {
        let error = analyze(&module_src(&format!(
            "{declarations}\nanalog I(p, n) <+ V(p, n);"
        )))
        .expect_err("invalid parameter-array dependency must fail")
        .to_string();
        assert!(error.contains(expected), "unexpected diagnostic: {error}");
    }
}

#[test]
fn parameter_array_bounds_reject_nonnumeric_nonfinite_and_nonintegral_values() {
    for (bound, expected) in [
        ("\"x\"", "expected numeric constant expression"),
        ("V(p, n)", "reads a branch, which has no constant value"),
        ("1.0 / 0.0", "which is not a finite number"),
        ("0.25 + 0.5", "which is not a whole number"),
    ] {
        let error = analyze(&module_src(&format!(
            "parameter real taps[{bound}:1] = '{{1.0}};\nanalog I(p, n) <+ V(p, n);"
        )))
        .expect_err("invalid parameter-array bound must fail")
        .to_string();
        assert!(error.contains(expected), "unexpected diagnostic: {error}");
    }
}

#[test]
fn parameter_default_forward_reference_through_param_given_alias_is_rejected() {
    let error = analyze(&module_src(
        r#"
            parameter real first = $param_given(LATE_ALIAS) ? 1.0 : 0.0;
            parameter real later = 3.0;
            aliasparam late_alias = later;
            analog I(p, n) <+ first * V(p, n);
            "#,
    ))
    .expect_err("$param_given alias must not hide a forward dependency")
    .to_string();
    assert!(
        error.contains("reads parameter 'later', which is declared later"),
        "{error}"
    );
}

#[test]
fn case_insensitive_external_parameter_names_must_be_unambiguous() {
    let canonical_collision = analyze(&module_src(
        r#"
            parameter real Gain = 1.0;
            parameter real gain = 2.0;
            analog I(p, n) <+ Gain * V(p, n);
            "#,
    ))
    .expect_err("SPICE-facing canonical names must be unambiguous")
    .to_string();
    assert!(canonical_collision.contains("only in letter case"));

    let alias_collision = analyze(&module_src(
        r#"
            parameter real gain = 1.0;
            parameter real width = 2.0;
            aliasparam GAIN = width;
            analog I(p, n) <+ gain * V(p, n);
            "#,
    ))
    .expect_err("SPICE-facing aliases must not collide with canonical names")
    .to_string();
    assert!(alias_collision.contains("only in letter case"));
}

#[test]
fn model_defaults_may_read_dual_scope_parameter_model_storage() {
    analyze(&module_src(
        r#"
            (* type = "instance", xyceAlsoModel = "yes" *) parameter real dual = 2.0;
            parameter real model_value = dual + ($param_given(DUAL) ? 1.0 : 0.0);
            analog I(p, n) <+ model_value * V(p, n);
            "#,
    ))
    .expect("dual-scope parameters have model storage available to model defaults");
}

/// In the LRM every parameter belongs to the instance, so a model default may
/// read instance geometry (BSIM-CMG: `LSP = 0.2 * (L + XL)`), directly, through
/// an alias in `$param_given`, or as a dual-scope fallback; each instance
/// evaluates it when the card leaves it unset.
#[test]
fn scalar_model_defaults_may_read_instance_only_parameters() {
    for body in [
        r#"
            (* type = "instance" *) parameter real geometry = 2.0;
            parameter real model_value = $param_given(GEOMETRY_ALIAS) ? 1.0 : 0.0;
            aliasparam geometry_alias = geometry;
            analog I(p, n) <+ model_value * V(p, n);
            "#,
        r#"
            (* type = "instance" *) parameter real geometry = 2.0;
            (* type = "instance", xyceAlsoModel = "yes" *) parameter real dual = geometry * 2.0;
            analog I(p, n) <+ dual * V(p, n);
            "#,
        r#"
            (* type = "instance" *) parameter real l = 1e-6;
            parameter real lsp = 0.2 * l;
            parameter real twice = 2.0 * lsp;
            analog I(p, n) <+ twice * V(p, n);
            "#,
    ] {
        analyze(&module_src(body)).expect("a scalar model default may read instance geometry");
    }
}

/// An array default or shape is materialized once per model card, so neither
/// may read instance-only storage, directly or through a scalar model default
/// that itself reads instance geometry.
#[test]
fn model_parameter_arrays_reject_instance_dependencies() {
    for (body, expected) in [
        (
            r#"
            (* type = "instance" *) parameter real geometry = 2.0;
            parameter real table[0:1] = '{geometry, 1.0};
            analog I(p, n) <+ table[0] * V(p, n);
            "#,
            "Model parameter array 'table' cannot depend on an instance parameter that has no model storage",
        ),
        (
            r#"
            (* type = "instance" *) parameter integer count = 2;
            parameter integer width = count;
            parameter real table[0:width] = '{1.0, 1.0, 1.0};
            analog I(p, n) <+ table[0] * V(p, n);
            "#,
            "The dimensions of model parameter array 'table' cannot depend on an instance parameter that has no model storage",
        ),
    ] {
        let error = analyze(&module_src(body))
            .expect_err("a model parameter array cannot vary per instance")
            .to_string();
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn xyce_also_model_is_presence_gated_and_ignores_its_value() {
    let analyzed = analyze_one(&module_src(
        r#"
            (* type = "instance", xyceAlsoModel *) parameter real bare = 1.0;
            (* type = "instance", xyceAlsoModel = "no" *) parameter real value_ignored = 2.0;
            analog I(p, n) <+ (bare + value_ignored) * V(p, n);
            "#,
    ));
    assert!(
        analyzed
            .parameters
            .iter()
            .find(|parameter| parameter.name == "bare")
            .expect("bare parameter")
            .also_model
    );
    assert!(
        analyzed
            .parameters
            .iter()
            .find(|parameter| parameter.name == "value_ignored")
            .expect("value-ignored parameter")
            .also_model
    );

    let error = analyze(&module_src(
        r#"
            (* xyceAlsoModel = "no" *) parameter real model_value = 1.0;
            analog I(p, n) <+ model_value * V(p, n);
            "#,
    ))
    .expect_err("attribute presence is invalid on an already model-scope parameter")
    .to_string();
    assert!(
        error.contains("only together with type=\"instance\""),
        "{error}"
    );
}

#[test]
fn undeclared_node_in_contribution_is_an_error() {
    let result = analyze(&module_src(
        r#"
            analog I(p, ghost) <+ V(p, n);
            "#,
    ));
    assert!(result.is_err());
}

#[test]
fn block_local_variable_shadowing_is_hoisted() {
    let m = analyze_one(&module_src(
        r#"
            real tmp;
            analog begin : outer
                real tmp;
                tmp = V(p, n);
                I(p, n) <+ tmp;
            end
            "#,
    ));
    // Module-level tmp plus a hoisted (renamed) block-local tmp
    assert_eq!(
        m.variables
            .iter()
            .filter(|v| v.name.starts_with("tmp"))
            .count(),
        2
    );
    // The block assignment targets the hoisted name, not the outer tmp
    assert_ne!(flat_assignments(&m)[0].target.as_str(), "tmp");
}

#[test]
fn block_local_parameter_shadowing_gets_a_distinct_canonical_name() {
    let m = analyze_one(&module_src(
        r#"
            parameter real grade = 0.5;
            real captured;
            analog begin
                captured = grade;
                begin : load
                    real grade;
                    grade = V(p, n);
                    I(p, n) <+ captured + grade;
                end
            end
            "#,
    ));

    let parameter = m
        .parameters
        .iter()
        .find(|parameter| parameter.name == "grade")
        .expect("module parameter");
    assert_eq!(parameter.default, Some(0.5));
    let hoisted = m
        .variables
        .iter()
        .find(|variable| variable.name.starts_with("grade__blk"))
        .expect("renamed block local");
    assert_ne!(hoisted.name, parameter.name);

    let assignments = flat_assignments(&m);
    assert!(matches!(
        &assignments[0].expression,
        Expression::Identifier(identifier) if identifier.name == parameter.name
    ));
    assert_eq!(assignments[1].target, hoisted.name);
}

#[test]
fn user_function_is_inlined() {
    let m = analyze_one(&module_src(
        r#"
            parameter real gain = 2.0;
            analog function real double_it;
                input v;
                real scratch;
                begin
                    scratch = 2.0 * v;
                    double_it = scratch;
                end
            endfunction
            analog I(p, n) <+ double_it(V(p, n)) * gain;
            "#,
    ));
    assert_eq!(m.contributions.len(), 1);
    // No residual user-function calls may remain after inlining
    fn has_user_call(expr: &Expression) -> bool {
        match expr {
            Expression::Call(c) => c.name == "double_it" || c.args.iter().any(has_user_call),
            Expression::Binary(b) => has_user_call(&b.left) || has_user_call(&b.right),
            Expression::Unary(u) => has_user_call(&u.operand),
            Expression::Conditional(c) => {
                has_user_call(&c.condition)
                    || has_user_call(&c.then_expr)
                    || has_user_call(&c.else_expr)
            }
            _ => false,
        }
    }
    assert!(!has_user_call(&m.contributions[0].expression));
}

#[test]
fn a_user_function_named_lexp_keeps_its_own_control_flow_and_type() {
    let m = analyze_one(&module_src(
        r#"
            real y;
            analog function real lexp;
                input x;
                real x;
                begin
                    if (x > 1.0)
                        lexp = 5.540622384e34 * (1.0 + x - 1.0);
                    else if (x < -1.0)
                        lexp = 1.804851387e-35;
                    else
                        lexp = exp(x);
                end
            endfunction
            analog begin
                y = lexp(V(p, n));
                I(p, n) <+ y;
            end
            "#,
    ));

    let y_assignment = flat_assignments(&m)
        .into_iter()
        .find(|assignment| assignment.target == "y")
        .expect("limited-exp assignment");
    assert_eq!(y_assignment.expr_type, ValueType::Real);
    assert!(matches!(y_assignment.expression, Expression::Identifier(_)));
    assert!(
        m.body
            .iter()
            .any(|region| matches!(region, AnalyzedRegion::Conditional { .. }))
    );
}

/// A function whose body branches is inlined as statements, not folded into a
/// ternary.
///
/// Folding is what the inliner used to do, and it duplicates the tree built so
/// far at every assignment — which is how a 686-line model reached 186,444
/// expressions. The contribution now just reads the function's return
/// temporary, and the branch is a region the CFG can turn into one diamond.
#[test]
fn a_function_that_branches_is_inlined_as_statements() {
    let m = analyze_one(&module_src(
        r#"
            analog function real clip;
                input v;
                begin
                    if (v > 1.0)
                        clip = 1.0;
                    else
                        clip = v;
                end
            endfunction
            analog I(p, n) <+ clip(V(p, n));
            "#,
    ));
    assert!(
        matches!(&m.contributions[0].expression, Expression::Identifier(_)),
        "the contribution reads the call's result, it does not contain the body"
    );
    assert_eq!(
        conditional_regions(&m.body),
        1,
        "the function's one `if` is one region"
    );
}

/// Conditionals anywhere in a structured body, counted recursively.
fn conditional_regions(regions: &[AnalyzedRegion]) -> usize {
    regions
        .iter()
        .map(|region| match region {
            AnalyzedRegion::Conditional {
                then_body,
                else_body,
                ..
            } => 1 + conditional_regions(then_body) + conditional_regions(else_body),
            AnalyzedRegion::Loop { body, .. } | AnalyzedRegion::Initialization { body, .. } => {
                conditional_regions(body)
            }
            AnalyzedRegion::Assignment(_)
            | AnalyzedRegion::Contribution(_)
            | AnalyzedRegion::Task(_) => 0,
        })
        .sum()
}

#[test]
fn function_formal_redeclaration_keeps_bound_input_value() {
    let m = analyze_one(&module_src(
        r#"
            real y;
            analog function real add_one;
                input v;
                real v;
                begin
                    add_one = v + 1.0;
                end
            endfunction
            analog y = add_one(4.0);
            "#,
    ));

    fn eval(expr: &Expression) -> f64 {
        match expr {
            Expression::Number(n) => n.value,
            Expression::Binary(b) => {
                let l = eval(&b.left);
                let r = eval(&b.right);
                match b.op {
                    BinaryOp::Add => l + r,
                    _ => f64::NAN,
                }
            }
            _ => f64::NAN,
        }
    }

    assert_eq!(eval(&flat_assignments(&m)[0].expression), 5.0);
}

#[test]
fn function_output_argument_updates_caller_variable_before_assignment_result() {
    let m = analyze_one(&module_src(
        r#"
            real y, z;
            analog function real set_pair;
                output yout;
                input xin;
                real yout, xin;
                begin
                    yout = xin + 2.0;
                    set_pair = yout + 1.0;
                end
            endfunction
            analog z = set_pair(y, 3.0);
            "#,
    ));

    let assignments = flat_assignments(&m);
    let y_pos = assignments
        .iter()
        .position(|assignment| assignment.target == "y")
        .expect("output argument must update caller variable");
    let z_pos = assignments
        .iter()
        .position(|assignment| assignment.target == "z")
        .expect("function return must assign caller target");
    assert!(
        y_pos < z_pos,
        "output argument must update before return target"
    );
    assert!(matches!(
        assignments[z_pos].expression,
        Expression::Identifier(_)
    ));
}

#[test]
fn nested_function_output_argument_materializes_before_outer_assignment() {
    let m = analyze_one(&module_src(
        r#"
            real y, z;
            analog function real set_pair;
                output yout;
                input xin;
                real yout, xin;
                begin
                    yout = xin + 2.0;
                    set_pair = yout + 1.0;
                end
            endfunction
            analog z = 1.0 + set_pair(y, 3.0);
            "#,
    ));

    let assignments = flat_assignments(&m);
    let y_pos = assignments
        .iter()
        .position(|assignment| assignment.target == "y")
        .expect("nested output argument must update caller variable");
    let z_pos = assignments
        .iter()
        .position(|assignment| assignment.target == "z")
        .expect("outer assignment must still be emitted");
    assert!(y_pos < z_pos);
    assert!(matches!(
        assignments[z_pos].expression,
        Expression::Binary(_)
    ));
}

#[test]
fn function_output_argument_in_conditional_expression_preserves_control_flow() {
    let module = analyze_one(&module_src(
        r#"
            real y, z;
            analog function real set_pair;
                output yout;
                input xin;
                real yout, xin;
                begin
                    yout = xin + 2.0;
                    set_pair = yout + 1.0;
                end
            endfunction
            analog z = V(p, n) > 0.0 ? set_pair(y, 3.0) : 0.0;
            "#,
    ));
    assert_eq!(conditional_regions(&module.body), 1);
}

#[test]
fn thermal_contribution_is_flow() {
    let m = analyze_one(
        r#"
            module heater(p, n, t);
            inout p, n, t;
            electrical p, n;
            thermal t;
            analog Pwr(t) <+ V(p, n) * V(p, n) / 10.0;
            endmodule
            "#,
    );
    assert_eq!(m.contributions.len(), 1);
    assert!(
        m.contributions[0].is_current,
        "power into a thermal node is a flow contribution"
    );
}

#[test]
fn ground_declarations_resolve_before_internal_node_allocation() {
    for declarations in [
        "electrical mid,gnd,tail; ground gnd;",
        "ground gnd; electrical mid,gnd,tail;",
        "electrical mid,tail; ground electrical gnd;",
        "electrical mid,gnd,tail; ground electrical gnd; ground gnd;",
    ] {
        let m = analyze_one(&module_src(&format!(
            "{declarations} analog I(p,gnd)<+V(p,gnd);"
        )));
        assert_eq!(m.ground_nodes, vec![SmolStr::from("gnd")]);
        assert_eq!(m.internal_nodes.len(), 2, "{declarations}");
        for (index, name) in ["mid", "tail"].iter().enumerate() {
            assert_eq!(m.internal_nodes[index].name, *name);
            assert_eq!(m.internal_nodes[index].index, index);
        }
    }
}

#[test]
fn ground_inherits_thermal_discipline_and_is_compatible_with_electrical() {
    for declarations in [
        "thermal g; ground g;",
        "ground g; thermal g;",
        "ground thermal g;",
    ] {
        let m = analyze_one(&format!(
            "module dut(t,p); inout t,p; thermal t; electrical p;
             {declarations} branch(g,t) heat;
             analog begin Pwr(heat)<+Temp(heat)+Temp(g); I(p,g)<+V(p,g); end endmodule"
        ));
        assert!(m.internal_nodes.is_empty(), "{declarations}");
        assert_eq!(m.branches[0].discipline, "thermal");
        assert!(
            m.contributions
                .iter()
                .all(|contribution| contribution.is_current)
        );
    }
}

#[test]
fn ground_declarations_reject_discrete_nets_conflicts_and_unimplemented_port_binding() {
    for (source, message) in [
        (
            "discipline logic; domain discrete; enddiscipline module dut; logic g; ground g; endmodule",
            "continuous discipline",
        ),
        (
            "discipline logic; domain discrete; enddiscipline module dut; ground logic g; endmodule",
            "continuous discipline",
        ),
        (
            "module dut; thermal g; ground electrical g; endmodule",
            "Incompatible disciplines",
        ),
        ("module dut; ground missing g; endmodule", "missing"),
        (
            "module dut(p); inout p; electrical p; ground p; endmodule",
            "is declared ground, which a module port cannot be",
        ),
    ] {
        let error = analyze(source).unwrap_err().to_string();
        assert!(error.contains(message), "{source}: {error}");
    }
}

#[test]
fn ground_net_does_not_allocate_internal_node() {
    let m = analyze_one(&module_src(
        r#"
            ground gnd;
            electrical mid;
            analog begin
                I(p, mid) <+ V(p, mid);
                I(mid, gnd) <+ V(mid, gnd);
            end
            "#,
    ));
    assert_eq!(m.internal_nodes.len(), 1);
    assert_eq!(m.internal_nodes[0].name.as_str(), "mid");
    assert_eq!(m.ground_nodes, vec![SmolStr::from("gnd")]);
}

#[test]
fn numeric_zero_branch_endpoint_references_global_ground() {
    let m = analyze_one(&module_src(
        r#"
            analog begin
                I(p, 0) <+ V(p, 0);
                I(0, p) <+ V(0, p);
            end
            "#,
    ));

    assert_eq!(m.contributions.len(), 2);
    assert_eq!(m.contributions[0].branch.as_str(), "p,0");
    assert!(m.contributions[0].is_current);
    assert_eq!(m.contributions[1].branch.as_str(), "0,p");
    assert!(m.contributions[1].is_current);
}

#[test]
fn initial_step_lowered_to_static_analysis_guard() {
    let m = analyze_one(&module_src(
        r#"
            real seed;
            analog begin
                @(initial_step) seed = 1.0;
                I(p, n) <+ seed * V(p, n);
            end
            "#,
    ));
    // [0] is the snapshotted analysis() guard, [1] the guarded seed
    let snapshot = flat_assignments(&m)[0];
    assert!(snapshot.target.starts_with("__guard"));
    let Expression::Call(call) = &snapshot.expression else {
        panic!(
            "expected analysis() snapshot, got {:?}",
            snapshot.expression
        );
    };
    assert_eq!(call.name.as_str(), "analysis");
    let Expression::Conditional(c) = &flat_assignments(&m)[1].expression else {
        panic!("expected guarded assignment");
    };
    assert!(matches!(*c.condition, Expression::Identifier(_)));
}

#[test]
fn while_loop_with_runtime_condition_lowers_to_runtime_loop() {
    let m = analyze_one(&module_src(
        r#"
            real x;
            analog begin
                while (x < 10.0) x = x + 1.0;
            end
            "#,
    ));
    assert!(
        m.statements
            .iter()
            .any(|s| matches!(s, AnalyzedStatement::Loop(_))),
        "runtime while must lower to a loop statement"
    );
}

#[test]
fn parameter_bounded_for_loop_lowers_to_runtime_loop() {
    let m = analyze_one(&module_src(
        r#"
            parameter integer nf = 4;
            integer i;
            real acc;
            analog begin
                acc = 0.0;
                for (i = 0; i < nf; i = i + 1)
                    acc = acc + 2.0;
                I(p, n) <+ acc * V(p, n);
            end
            "#,
    ));
    let loops: Vec<_> = m
        .statements
        .iter()
        .filter(|s| matches!(s, AnalyzedStatement::Loop(_)))
        .collect();
    assert_eq!(loops.len(), 1, "parameter-bounded loop stays a loop");
    let AnalyzedStatement::Loop(l) = loops[0] else {
        unreachable!()
    };
    // Body: accumulator update + loop variable update
    assert_eq!(l.body.len(), 2);
}

#[test]
fn guarded_runtime_loop_condition_includes_guard() {
    let m = analyze_one(&module_src(
        r#"
            parameter integer nf = 4;
            parameter integer en = 1;
            integer i;
            real acc;
            analog begin
                if (en > 0)
                    for (i = 0; i < nf; i = i + 1)
                        acc = acc + 1.0;
                I(p, n) <+ acc * V(p, n);
            end
            "#,
    ));
    let AnalyzedStatement::Loop(l) = m
        .statements
        .iter()
        .find(|s| matches!(s, AnalyzedStatement::Loop(_)))
        .expect("loop present")
    else {
        unreachable!()
    };
    // The enclosing guard is ANDed into the loop condition
    assert!(
        matches!(&l.condition, Expression::Binary(b) if b.op == BinaryOp::And),
        "guard must be folded into the loop condition, got {:?}",
        l.condition
    );
}

#[test]
fn runtime_repeat_synthesizes_counter() {
    let m = analyze_one(&module_src(
        r#"
            parameter integer nf = 3;
            real acc;
            analog begin
                repeat (nf) acc = acc + 1.0;
                I(p, n) <+ acc * V(p, n);
            end
            "#,
    ));
    assert!(
        m.statements
            .iter()
            .any(|s| matches!(s, AnalyzedStatement::Loop(_))),
        "runtime repeat lowers to a loop"
    );
    assert!(
        m.variables.iter().any(|v| v.name.starts_with("__repeat")),
        "synthesized counter variables registered"
    );
}

#[test]
fn limit_accepts_numeric_and_supported_named_forms() {
    analyze(&module_src(
        r#"
            real x, step;
            analog begin
                x = $limit(V(p, n));
                x = $limit(V(p, n), step);
                x = $limit(V(p, n), "pnjlim", 0.026, 0.8);
                x = $limit(V(p, n), "typedpnjlim", 0.026, 0.8, -1.0);
                x = $limit(V(p, n), "pnjlim_new", 0.026, 0.8);
                x = $limit(V(p, n), "typedpnjlim_new", 0.026, 0.8, 1.0);
                x = $limit(V(p, n), "dummy", 0.026, 0.8);
                x = $limit(V(p, n), "typeddummy", 0.026, 0.8, 1.0);
                x = $limit(V(p, n), "fetlim", 0.7);
                x = $limit(V(p, n), "limvds");
                I(p, n) <+ x;
            end
            "#,
    ))
    .expect("supported numeric and named $limit forms must pass semantic analysis");
}

#[test]
fn limit_accepts_source_defined_all_input_limiter() {
    analyze(&module_src(
        r#"
            analog function real bounded_step;
                input proposed, previous, bound;
                real proposed, previous, bound;
                begin
                    bounded_step = proposed;
                end
            endfunction

            real x;
            analog begin
                x = $limit(V(p, n), "bounded_step", 5.0);
                I(p, n) <+ x;
            end
            "#,
    ))
    .expect("a source-defined limiter with proposed, previous, and explicit inputs is valid");
}

#[test]
fn named_limit_rejects_runtime_selector_values() {
    let error = analyze(&module_src(
        r#"
            real x, selector;
            analog begin
                x = $limit(V(p, n), selector, 0.026, 0.8);
                I(p, n) <+ x;
            end
            "#,
    ))
    .expect_err("a named limiter selector must not be computed at runtime");
    assert!(
        error.to_string().contains("literal string selector"),
        "unexpected diagnostic: {error}"
    );
}

#[test]
fn named_limit_builtin_arities_are_exact() {
    for (selector, args, expected) in [
        ("pnjlim", "0.026", "expects 4 argument(s), got 3"),
        ("typedpnjlim", "0.026, 0.8", "expects 5 argument(s), got 4"),
        (
            "pnjlim_new",
            "0.026, 0.8, 1.0",
            "expects 4 argument(s), got 5",
        ),
        (
            "typedpnjlim_new",
            "0.026, 0.8",
            "expects 5 argument(s), got 4",
        ),
        ("dummy", "0.026", "expects 4 argument(s), got 3"),
        ("typeddummy", "0.026, 0.8", "expects 5 argument(s), got 4"),
    ] {
        let source = module_src(&format!(
            r#"
                real x;
                analog begin
                    x = $limit(V(p, n), "{selector}", {args});
                    I(p, n) <+ x;
                end
                "#
        ));
        let error = analyze(&source).expect_err("invalid built-in limiter arity must fail");
        assert!(
            error.to_string().contains(expected),
            "unexpected diagnostic for {selector}: {error}"
        );
    }
}

#[test]
fn source_defined_typed_limit_excludes_both_metadata_arguments() {
    analyze(&module_src(
        r#"
            analog function real typed_step;
                input proposed, previous, lower, upper;
                real proposed, previous, lower, upper;
                begin
                    typed_step = proposed;
                end
            endfunction

            real x;
            analog begin
                x = $limit(V(p, n), "typed_step", "typed", -1.0, -0.5, 0.5);
                I(p, n) <+ x;
            end
            "#,
    ))
    .expect("typed custom limiter metadata must not be forwarded as analog-function formals");
}

#[test]
fn source_defined_typed_limit_lowers_to_explicit_stateful_operator() {
    let module = analyze_one(&module_src(
        r#"
            analog function real trunc_ev;
                input proposed, previous, lower, upper;
                real proposed, previous, lower, upper;
                begin
                    if (proposed > previous + upper)
                        trunc_ev = previous + upper;
                    else if (proposed < previous + lower)
                        trunc_ev = previous + lower;
                    else
                        trunc_ev = proposed;
                end
            endfunction

            real x;
            analog begin
                x = $limit(V(p, n), "trunc_ev", "typed", -1.0, -0.7, 0.7);
                I(p, n) <+ x;
            end
            "#,
    ));
    let assignment = flat_assignments(&module)
        .into_iter()
        .find(|assignment| assignment.target == "x")
        .expect("x assignment");
    let Expression::AnalogOperator(AnalogOperator::Limit {
        proposed,
        candidate,
        type_metadata,
        selector,
        ..
    }) = &assignment.expression
    else {
        panic!("custom named $limit was not retained as a stateful operator");
    };
    assert_eq!(selector, "trunc_ev");
    assert!(matches!(proposed.as_ref(), Expression::BranchAccess(_)));
    assert!(matches!(
        type_metadata.as_deref(),
        Some(Expression::Unary(UnaryExpr {
            op: UnaryOp::Neg,
            operand,
            ..
        })) if matches!(operand.as_ref(), Expression::Number(number) if number.value == 1.0)
    ));

    let lowered = format!("{candidate:#?}");
    assert!(lowered.contains("argument: Proposed"), "{lowered}");
    assert!(lowered.contains("argument: Previous"), "{lowered}");
    assert!(
        !lowered.contains("value: \"typed\""),
        "typed ABI marker leaked into limiter body: {lowered}"
    );
}

#[test]
fn source_defined_typed_limit_requires_type_metadata_and_forwarded_signature() {
    let missing_metadata = analyze(&module_src(
        r#"
            analog function real typed_step;
                input proposed, previous;
                real proposed, previous;
                begin
                    typed_step = proposed;
                end
            endfunction
            real x;
            analog begin
                x = $limit(V(p, n), "typed_step", "typed");
                I(p, n) <+ x;
            end
            "#,
    ))
    .expect_err("typed custom limiter requires its type/polarity metadata expression");
    assert!(
        missing_metadata
            .to_string()
            .contains("requires a type/polarity metadata argument"),
        "unexpected diagnostic: {missing_metadata}"
    );

    let wrong_forwarded_count = analyze(&module_src(
        r#"
            analog function real typed_step;
                input proposed, previous, extra;
                real proposed, previous, extra;
                begin
                    typed_step = proposed;
                end
            endfunction
            real x;
            analog begin
                x = $limit(V(p, n), "typed_step", "typed", -1.0);
                I(p, n) <+ x;
            end
            "#,
    ))
    .expect_err("only arguments after typed metadata are forwarded to the limiter");
    assert!(
        wrong_forwarded_count
            .to_string()
            .contains("Function 'typed_step' expects 2 argument(s), got 3"),
        "unexpected diagnostic: {wrong_forwarded_count}"
    );
}

#[test]
fn named_limit_unknown_string_selectors_are_refused_by_name() {
    for call in [
        "$limit(V(p,n), \"missing_limiter\")",
        "$limit(V(p,n), \"missing_limiter\", 0.5)",
        "$limit(V(p,n), \"unknownlim\", 0.026, 0.8)",
    ] {
        let error = analyze(&module_src(&format!("real x; analog x = {call};")))
            .expect_err("an unknown $limit selector is a mistake, not a default")
            .to_string();
        let selector = call.split('"').nth(1).unwrap();
        assert!(
            error.contains(&format!(
                "$limit selector \"{selector}\" names no built-in limiter"
            )) && error.contains("pnjlim"),
            "{call}: {error}"
        );
    }
}

#[test]
fn builtin_limiters_lower_to_the_named_limiter_operator() {
    let module = analyze_one(&module_src(
        r#"
            real a, b, c, d;
            analog begin
                a = $limit(V(p, n), "pnjlim", 0.026, 0.8);
                b = $limit(V(p, n), "fetlim", 0.7);
                c = $limit(V(p, n), "limvds");
                d = $limit(V(p, n), "typedpnjlim", 0.026, 0.8, -1);
                I(p, n) <+ a + b + c + d;
            end
            "#,
    ));
    for (target, selector, typed) in [
        ("a", "pnjlim", false),
        ("b", "fetlim", false),
        ("c", "limvds", false),
        ("d", "typedpnjlim", true),
    ] {
        let assignment = flat_assignments(&module)
            .into_iter()
            .find(|assignment| assignment.target == target)
            .unwrap();
        let Expression::AnalogOperator(AnalogOperator::Limit {
            selector: lowered,
            type_metadata,
            ..
        }) = &assignment.expression
        else {
            panic!(
                "{selector} must lower to the named limiter: {:?}",
                assignment.expression
            );
        };
        assert_eq!(
            (lowered.as_str(), type_metadata.is_some()),
            (selector, typed)
        );
    }
}

#[test]
fn source_defined_limit_requires_matching_all_input_signature() {
    let wrong_count = analyze(&module_src(
        r#"
            analog function real wrong_count;
                input proposed, previous;
                real proposed, previous;
                begin
                    wrong_count = proposed;
                end
            endfunction
            real x;
            analog begin
                x = $limit(V(p, n), "wrong_count", 5.0);
                I(p, n) <+ x;
            end
            "#,
    ))
    .expect_err("explicit limiter arguments require matching source formals");
    assert!(
        wrong_count
            .to_string()
            .contains("Function 'wrong_count' expects 3 argument(s), got 2"),
        "unexpected diagnostic: {wrong_count}"
    );

    let output_formal = analyze(&module_src(
        r#"
            analog function real wrong_direction;
                input proposed;
                output previous;
                real proposed, previous;
                begin
                    wrong_direction = proposed;
                end
            endfunction
            real x;
            analog begin
                x = $limit(V(p, n), "wrong_direction");
                I(p, n) <+ x;
            end
            "#,
    ))
    .expect_err("implicit limiter values require input formals");
    assert!(
        output_formal
            .to_string()
            .contains("requires input formal 'previous', found output"),
        "unexpected diagnostic: {output_formal}"
    );
}

#[test]
fn source_defined_limit_accepts_numeric_return_and_input_types() {
    for selector in ["numeric", "\"numeric\""] {
        analyze(&module_src(&format!(
            r#"
            analog function integer numeric;
                input real proposed;
                input integer previous;
                numeric = proposed + previous;
            endfunction
            analog I(p,n) <+ $limit(V(p,n), {selector});
        "#
        )))
        .expect("numeric analog-function coercions also apply to limiter callbacks");
    }
}

// ---------------------------------------------------------------------------
// Structured body
//
// `AnalyzedModule::body` records the analog block with its control flow intact,
// alongside the flat `statements` list that folds the same conditionals into
// per-assignment guards. These pin the property the CFG level depends on: that
// the shape survives, and that the expressions in it are the ones the source
// wrote rather than the guarded rewrites.

fn assignment_targets(regions: &[AnalyzedRegion]) -> Vec<String> {
    regions
        .iter()
        .filter_map(|region| match region {
            AnalyzedRegion::Assignment(assignment) => Some(assignment.target.to_string()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_conditional_survives_as_a_region_rather_than_a_guard() {
    let module = analyze_one(&module_src(
        r#"
        real x;
        analog begin
            if (V(p, n) > 0.5)
                x = 1.0;
            else
                x = 2.0;
            I(p, n) <+ x;
        end
        "#,
    ));

    let [
        AnalyzedRegion::Conditional {
            then_body,
            else_body,
            ..
        },
        AnalyzedRegion::Contribution(_),
    ] = module.body.as_slice()
    else {
        panic!(
            "expected a conditional then a contribution, got {:?}",
            module.body
        );
    };
    assert_eq!(assignment_targets(then_body), vec!["x"]);
    assert_eq!(assignment_targets(else_body), vec!["x"]);
}

#[test]
fn a_region_assignment_carries_the_expression_as_written() {
    let module = analyze_one(&module_src(
        r#"
        real x;
        analog begin
            x = 0.0;
            if (V(p, n) > 0.5)
                x = 1.0;
            I(p, n) <+ x;
        end
        "#,
    ));

    let Some(AnalyzedRegion::Conditional { then_body, .. }) = module.body.get(1) else {
        panic!("expected a conditional, got {:?}", module.body);
    };
    let [AnalyzedRegion::Assignment(assignment)] = then_body.as_slice() else {
        panic!("expected one guarded assignment");
    };
    // The flat list rewrites this to `cond ? 1.0 : x`. The structured form must
    // not: recovering "x" is exactly the search the CFG level removes.
    assert!(
        matches!(&assignment.expression, Expression::Number(number) if number.value == 1.0),
        "structured assignment should hold the literal, got {:?}",
        assignment.expression
    );

    let flat_guarded = module.statements.iter().any(|statement| match statement {
        AnalyzedStatement::Assignment(assignment) => {
            matches!(assignment.expression, Expression::Conditional(_))
        }
        AnalyzedStatement::Loop(_)
        | AnalyzedStatement::Task(_)
        | AnalyzedStatement::Initialization { .. } => false,
    });
    assert!(
        flat_guarded,
        "the flat list must still carry the guarded rewrite; both forms describe one module"
    );
}

#[test]
fn nested_conditionals_nest_rather_than_flatten() {
    let module = analyze_one(&module_src(
        r#"
        real x;
        analog begin
            if (V(p, n) > 0.5) begin
                if (V(p, n) > 1.0)
                    x = 1.0;
                else
                    x = 2.0;
            end else
                x = 3.0;
            I(p, n) <+ x;
        end
        "#,
    ));

    let Some(AnalyzedRegion::Conditional {
        then_body,
        else_body,
        ..
    }) = module.body.first()
    else {
        panic!("expected an outer conditional");
    };
    assert!(
        matches!(then_body.as_slice(), [AnalyzedRegion::Conditional { .. }]),
        "the inner conditional must remain nested, got {then_body:?}"
    );
    assert_eq!(assignment_targets(else_body), vec!["x"]);
}

#[test]
fn an_unconditional_module_records_a_flat_region_list() {
    let module = analyze_one(&module_src(
        r#"
        real x;
        analog begin
            x = 2.0;
            I(p, n) <+ x * V(p, n);
        end
        "#,
    ));
    assert!(
        module
            .body
            .iter()
            .all(|region| !matches!(region, AnalyzedRegion::Conditional { .. })),
        "straight-line source must not grow a conditional"
    );
    assert_eq!(assignment_targets(&module.body), vec!["x"]);
}

#[test]
fn a_case_statement_nests_its_arms_by_priority() {
    let module = analyze_one(&module_src(
        r#"
        parameter integer sel = 0;
        real x;
        analog begin
            case (sel)
                0: x = 1.0;
                1: x = 2.0;
                default: x = 3.0;
            endcase
            I(p, n) <+ x;
        end
        "#,
    ));

    // Case priority becomes else-nesting depth: the first arm is the outer
    // conditional, so the CFG emits one branch per arm rather than an
    // accumulating `match AND NOT prior` conjunction per arm.
    let Some(AnalyzedRegion::Conditional {
        then_body: first_arm,
        else_body: rest,
        ..
    }) = module.body.first()
    else {
        panic!(
            "expected the first case arm as a conditional, got {:?}",
            module.body
        );
    };
    assert_eq!(assignment_targets(first_arm), vec!["x"]);

    let [
        AnalyzedRegion::Conditional {
            then_body: second_arm,
            else_body: default_arm,
            ..
        },
    ] = rest.as_slice()
    else {
        panic!("expected the second arm nested in the first's else, got {rest:?}");
    };
    assert_eq!(assignment_targets(second_arm), vec!["x"]);
    assert_eq!(assignment_targets(default_arm), vec!["x"]);
}

#[test]
fn a_runtime_loop_keeps_its_body_as_a_region() {
    let module = analyze_one(&module_src(
        r#"
        parameter real fingers = 4.0;
        real x;
        integer i;
        analog begin
            x = 0.0;
            for (i = 0; i < fingers; i = i + 1)
                x = x + 1.0;
            I(p, n) <+ x;
        end
        "#,
    ));

    let loop_region = module
        .body
        .iter()
        .find(|region| matches!(region, AnalyzedRegion::Loop { .. }))
        .unwrap_or_else(|| panic!("expected a runtime loop region, got {:?}", module.body));
    let AnalyzedRegion::Loop { body, .. } = loop_region else {
        unreachable!("matched above");
    };
    // Body plus the loop's own update assignment; a body that lost the update
    // would describe a loop that never advances.
    assert!(
        assignment_targets(body).contains(&"x".to_string()),
        "loop body must retain its assignment, got {body:?}"
    );
    assert!(
        assignment_targets(body).contains(&"i".to_string()),
        "loop body must retain the update that advances it, got {body:?}"
    );
}

/// Verilog-AMS LRM 2.4 section 7.3.4: an analog `@(posedge d)` on a discrete
/// signal is a digital edge event. Every control on one edge of one signal
/// shares one integer flag, a discrete input bound to that signal; the other
/// edge of the same signal is a second flag.
#[test]
fn an_analog_edge_on_a_discrete_signal_lowers_to_a_digital_edge_flag() {
    let file = analyze(&module_src(
        r#"
        reg clk;
        real hits, falls;
        initial clk = 0;
        always #5 clk = ~clk;
        analog begin
            @(posedge clk) hits = hits + 1;
            @(posedge clk or negedge clk) falls = falls + 1;
            I(p, n) <+ (hits + falls) * V(p, n);
        end
    "#,
    ))
    .expect("an edge on a discrete reg is a digital edge event");
    assert!(
        file.warnings
            .iter()
            .all(|warning| warning.code != EDGE_EVENT_AS_CROSS_CODE),
        "a digital edge is not compiled as `cross`: {:?}",
        file.warnings
    );
    let module = file.modules.into_values().next().unwrap();
    let edges: Vec<_> = module
        .discrete_edges
        .iter()
        .map(|edge| (edge.signal.as_str(), edge.edge))
        .collect();
    assert_eq!(
        edges,
        [
            ("clk", AnalogDigitalEvent::Posedge),
            ("clk", AnalogDigitalEvent::Negedge)
        ]
    );
    for edge in &module.discrete_edges {
        let flag = &module.variables[edge.value];
        assert!(flag.is_state && flag.is_event_controlled, "{flag:?}");
        assert_eq!(flag.value_type, ValueType::Integer);
        assert!(module.event_state_variables.contains(&edge.value));
        assert!(
            module
                .discrete_inputs
                .iter()
                .any(|(value, _)| *value == edge.value)
        );
        assert_eq!(module.discrete_bindings[&edge.value], "clk");
    }
}

#[test]
fn analog_edges_of_real_signals_are_refused() {
    let error = analyze(&module_src(
        "real r; initial r = 1.0; real x; analog begin @(posedge r) x = 1; I(p, n) <+ x * V(p, n); end",
    )).unwrap_err();
    assert!(error.to_string().contains("has no edges"), "{error}");
}

#[test]
fn analog_event_expressions_share_a_pure_observation_across_edges_and_cache_roundtrips() {
    let file = analyze(&module_src(
        "reg [0:3] bus; reg idx; real hits;
         initial begin bus = 0; idx = 0; end
         analog begin
           @(posedge bus[idx] or negedge bus[idx]) hits = hits + 1;
           @(bus[idx]) hits = hits + 1;
           @(posedge (bus[0] && bus[1])) hits = hits + 1;
           I(p,n) <+ hits * V(p,n);
         end",
    ))
    .unwrap();
    assert!(
        file.warnings
            .iter()
            .all(|w| w.code != EDGE_EVENT_AS_CROSS_CODE)
    );
    let module = file.modules.into_values().next().unwrap();
    let plan = crate::canonical_ir::digital_lower::lower(&module.digital).unwrap();
    assert_eq!(plan.processes.len(), 1);
    assert_eq!(plan.analog_event_expressions.len(), 2);
    let indexed = &plan.analog_event_expressions[0];
    assert_eq!(indexed.slots.len(), 3);
    assert_eq!(indexed.value.dependencies.len(), 2);
    for slot in &indexed.slots {
        assert!(plan.signal(*slot).unwrap().synthetic);
    }
    let mut copy: crate::canonical_ir::digital::CanonicalDigitalPlan =
        serde_json::from_slice(&serde_json::to_vec(&plan).unwrap()).unwrap();
    assert_eq!(copy, plan);
    copy.validate().unwrap();
    copy.analog_event_expressions[0].value.dependencies.pop();
    assert!(copy.validate().is_err());
}

/// Verilog-AMS LRM 2.4 sections 5.10.5 and 7.3.4: a bare `@(d)` in an analog
/// event control on a discrete signal is a state change event, a flag the
/// host raises on any change of the value. A vector, a real variable and a
/// named event's storage each take one, shared by every control on it, and
/// none is compiled as `cross`.
#[test]
fn an_analog_change_event_on_a_discrete_signal_lowers_to_a_change_flag() {
    let file = analyze(&module_src(
        r#"
        reg [3:0] bus;
        real level;
        event ev;
        real seen;
        initial begin bus = 0; level = 0.0; #5 bus = 4'b10xz; level = 1.5; -> ev; end
        analog begin
            @(bus) seen = seen + 1;
            @(bus or posedge bus) seen = seen + 2;
            @(level) seen = seen + 4;
            @(ev) seen = seen + 8;
            I(p, n) <+ seen * V(p, n);
        end
    "#,
    ))
    .expect("a change of a discrete signal is a digital event");
    assert!(
        file.warnings
            .iter()
            .all(|warning| warning.code != EDGE_EVENT_AS_CROSS_CODE),
        "{:?}",
        file.warnings
    );
    let module = file.modules.into_values().next().unwrap();
    let events: Vec<_> = module
        .discrete_edges
        .iter()
        .map(|edge| (edge.signal.as_str(), edge.edge))
        .collect();
    assert_eq!(
        events,
        [
            ("bus", AnalogDigitalEvent::Change),
            ("bus", AnalogDigitalEvent::Posedge),
            ("level", AnalogDigitalEvent::Change),
            ("ev", AnalogDigitalEvent::Change),
        ]
    );
    for edge in &module.discrete_edges {
        assert_eq!(module.variables[edge.value].value_type, ValueType::Integer);
        assert_eq!(module.discrete_bindings[&edge.value], edge.signal);
    }
}

#[test]
fn analog_change_events_on_continuous_operands_are_refused() {
    for (declaration, event, expected) in [
        ("", "V(p, n)", "this operand is continuous"),
        ("real r;", "r", "this operand is continuous"),
    ] {
        let error = analyze(&module_src(&format!(
            "{declaration} real x; analog begin @({event}) x = 1; I(p, n) <+ x * V(p, n); end"
        )))
        .map(|_| ())
        .expect_err(event)
        .to_string();
        assert!(error.contains(expected), "{event}: {error}");
    }
}

/// A packed grouping of 32 bits or more reads as a real (beyond Verilog-AMS
/// 2023 Table 7-1), with one note per module citing the table.
#[test]
fn an_analog_read_of_a_wide_packed_signal_is_a_real_with_one_note() {
    let file = analyze(&module_src(
        r#"
        reg [39:0] wide;
        reg signed [63:0] wider;
        reg [31:0] narrow;
        initial begin wide = 0; wider = 0; narrow = 0; end
        analog I(p, n) <+ (wide + wider + narrow[30:0]) * V(p, n);
    "#,
    ))
    .expect("a wide packed read compiles");
    let notes: Vec<_> = file
        .warnings
        .iter()
        .filter(|warning| warning.code == "VA-SEM-WIDE-DISCRETE-READ")
        .collect();
    assert_eq!(notes.len(), 1, "{:?}", file.warnings);
    assert!(
        notes[0].message.contains("Table 7-1"),
        "{}",
        notes[0].message
    );
    let module = file.modules.into_values().next().unwrap();
    for name in ["wide", "wider"] {
        let variable = module
            .variables
            .iter()
            .find(|variable| variable.name == name)
            .unwrap();
        assert_eq!(variable.value_type, ValueType::Real, "{name}");
    }
}

/// A numeric part-select of 32 bits or more reads as a real too, with a note
/// at the select, while a narrower one keeps its integer slot.
#[test]
fn an_analog_part_select_of_32_bits_or_more_is_a_real_with_a_note() {
    let file = analyze(&module_src(
        r#"
        reg [95:0] word;
        initial word = 0;
        analog I(p, n) <+ (word[71:32] + word[30:0]) * V(p, n);
    "#,
    ))
    .expect("a wide part-select compiles");
    let notes: Vec<_> = file
        .warnings
        .iter()
        .filter(|warning| warning.code == "VA-SEM-WIDE-DISCRETE-READ")
        .collect();
    assert_eq!(notes.len(), 1, "{:?}", file.warnings);
    assert!(
        notes[0].message.contains("40-bit part-select"),
        "{}",
        notes[0].message
    );
    let module = file.modules.into_values().next().unwrap();
    let mut widths: Vec<_> = module
        .discrete_selections
        .iter()
        .map(|selection| {
            (
                selection.width,
                module.variables[selection.value].value_type,
            )
        })
        .collect();
    widths.sort_by_key(|(width, _)| *width);
    assert_eq!(widths, [(31, ValueType::Integer), (40, ValueType::Real)]);
}

/// An integer output port only the analog body writes is driven by it: the
/// port stays a discrete signal, and the analog variable of the same name is
/// recorded as its driver rather than refused.
#[test]
fn an_analog_owned_integer_output_port_records_its_driver() {
    let module = analyze_one(
        r#"
        module counter(p, code);
        inout p; electrical p;
        output code; integer code;
        analog begin
            @(cross(V(p) - 0.5, +1)) code = code + 1;
        end
        endmodule
    "#,
    );
    assert!(
        module
            .digital
            .signals
            .iter()
            .any(|signal| signal.name == "code" && signal.redeclares_port)
    );
    let [(variable, signal)] = module.analog_drivers.as_slice() else {
        panic!("one analog driver, got {:?}", module.analog_drivers);
    };
    assert_eq!(signal, "code");
    assert_eq!(module.variables[*variable].name, "code");
    assert!(
        module
            .discrete_inputs
            .iter()
            .all(|(value, _)| value != variable),
        "the analog half reads its own variable, not the discrete net"
    );
}

/// An analog read of a discrete value reads its own input — the host samples
/// it at its left limit — wherever it is, `slew` operand included. A read in
/// an analog event body reads a twin bound to the same signal, which the host
/// samples at the settled value; an indexed read's twin mirrors the whole
/// array, element by element, and each twin is made once however often it is
/// read.
#[test]
fn an_event_body_reads_settled_twins_of_discrete_values() {
    let module = analyze_one(&module_src(
        r#"
        reg d;
        reg m[0:3];
        integer i;
        real x, y;
        initial begin d = 0; i = 0; m[0] = 0; end
        analog begin
            @(cross(V(p, n), +1)) begin x = d + d; y = m[i]; end
            V(p, n) <+ slew(d, 1e9) + d + x + y + m[i];
        end
    "#,
    ));
    let twins: Vec<&str> = module
        .discrete_event_reads
        .iter()
        .map(|slot| module.variables[*slot].name.as_str())
        .collect();
    assert_eq!(twins.len(), 6, "d, i and the four elements of m: {twins:?}");
    let bindings: Vec<&str> = module
        .discrete_event_reads
        .iter()
        .map(|slot| module.discrete_bindings[slot].as_str())
        .collect();
    for signal in ["d", "i", "m[0]", "m[1]", "m[2]", "m[3]"] {
        assert!(
            bindings.contains(&signal),
            "{signal} has a twin: {bindings:?}"
        );
    }
    let elements: Vec<usize> = module
        .discrete_event_reads
        .iter()
        .copied()
        .filter(|slot| module.discrete_bindings[slot].starts_with('m'))
        .collect();
    assert!(
        elements.windows(2).all(|pair| pair[1] == pair[0] + 1),
        "the array twin is contiguous: {elements:?}"
    );
    let twin_array = module.variables[elements[0]]
        .name
        .split('[')
        .next()
        .expect("element name");
    assert_eq!(module.arrays[twin_array].base, elements[0]);
    for slot in &module.discrete_event_reads {
        assert!(
            module
                .discrete_inputs
                .iter()
                .any(|(value, _)| value == slot),
            "each twin is a discrete input"
        );
    }
    assert!(
        module
            .discrete_inputs
            .iter()
            .any(|(value, _)| module.variables[*value].name == "d"),
        "the reads outside the event body keep their own input"
    );
}

#[test]
fn parameter_defaults_and_array_bounds_can_read_earlier_localparams() {
    let module = analyze_one(&module_src(
        r#"
        parameter integer base=2;
        localparam integer count=base+1;
        localparam real first=base*0.5;
        parameter real taps[0:count-1]='{first, 2.0, 3.0};
        analog I(p,n)<+V(p,n);
    "#,
    ));
    assert_eq!(
        module
            .parameters
            .iter()
            .filter(|parameter| parameter.is_public)
            .map(|parameter| parameter.name.as_str())
            .collect::<Vec<_>>(),
        ["base", "taps"]
    );
    assert_eq!(module.parameters[1].dimensions.len(), 1);
    // The expression for first depends on the overridable base. Its
    // element gets a private setup check, never a third public parameter.
    assert_eq!(module.parameters[2].name, "taps[0]");
    assert!(!module.parameters[2].is_public);
}

/// An indirect equation's left side that is not an access function reads as
/// one sentence. The message used to splice a whole sentence into
/// "cannot contribute to ...": "cannot contribute to the left side of an
/// indirect equation must be an access function, ...".
#[test]
fn an_indirect_equation_left_side_that_is_not_an_access_reads_as_one_sentence() {
    let error = analyze(&module_src("analog V(p, n): V(p, n) * V(p, n) == 1.0;"))
        .expect_err("a product is not an indirect equation's left side");
    let diagnostic = error.to_string();
    assert!(
        diagnostic.contains(
            "cannot contribute to an indirect equation whose left side \
             is not an access function, or ddt, idt or idtmod applied to one"
        ),
        "{diagnostic}"
    );
}

/// A contribution rule stated as a sentence is not spliced into "cannot
/// contribute to ...": it used to read "cannot contribute to contributions
/// inside loops require compile-time-constant bounds".
#[test]
fn a_contribution_rule_sentence_is_not_spliced_into_cannot_contribute_to() {
    let error = analyze(&module_src("analog @(cross(V(p, n), +1)) I(p, n) <+ 1.0;"))
        .expect_err("a contribution in an event statement");
    let diagnostic = error.to_string();
    assert!(
        diagnostic.contains("a contribution cannot be inside an event statement"),
        "{diagnostic}"
    );
    assert!(!diagnostic.contains("cannot contribute to"), "{diagnostic}");
}

/// Reading `Temp(p, n)` on electrical nets is a probe, not a contribution,
/// and the message says which net lacks the access function.
#[test]
fn a_probe_through_a_foreign_access_function_is_not_called_a_contribution() {
    let error = analyze(&format!(
        "nature Temperature\n  units = \"K\";\n  access = Temp;\n  abstol = 1e-4;\n\
         endnature\n{}",
        module_src("analog I(p, n) <+ Temp(p, n);")
    ))
    .expect_err("electrical has no Temp access function");
    let diagnostic = error.to_string();
    assert!(
        diagnostic.contains("'p' has discipline 'electrical', which has no access function 'Temp'"),
        "{diagnostic}"
    );
    assert!(!diagnostic.contains("contribut"), "{diagnostic}");
}

/// Assigning a parameter names the rule, not a type mismatch between
/// "variable" and "parameter".
#[test]
fn assigning_a_parameter_says_it_cannot_be_assigned() {
    let error = analyze(&module_src(
        "parameter real r = 1;\nanalog begin r = 2; I(p, n) <+ V(p, n) / r; end",
    ))
    .expect_err("a parameter is not an assignment target");
    let diagnostic = error.to_string();
    assert!(
        diagnostic.contains("cannot assign to parameter 'r'"),
        "{diagnostic}"
    );
    assert!(!diagnostic.contains("Type mismatch"), "{diagnostic}");
}

/// The semantic errors of an analysis, in recorded order.
fn semantic_errors(error: CompileError) -> Vec<SemanticError> {
    match error {
        CompileError::Semantic(error) => vec![error],
        CompileError::Multiple(errors) => errors.into_iter().flat_map(semantic_errors).collect(),
        other => panic!("expected semantic errors, got {other}"),
    }
}

fn spanned(source: &str, span: Span) -> &str {
    &source[span.start as usize..span.end as usize]
}

/// An undeclared identifier is a semantic error at the identifier, not a
/// code generation failure ("Cannot compile expression: Unknown identifier").
#[test]
fn an_undeclared_identifier_is_reported_by_semantic_analysis_at_its_span() {
    let source = module_src("analog I(p, n) <+ V(p, n) / rr;");
    let errors = semantic_errors(analyze(&source).expect_err("rr is undeclared"));
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        matches!(&errors[0].kind, SemanticErrorKind::UndeclaredSymbol { name } if name == "rr"),
        "{errors:?}"
    );
    assert_eq!(spanned(&source, errors[0].span), "rr");
}

/// Every undeclared name in a module is reported by one compile, in source
/// order (the audit's d21 used to report only `undefined_a`).
#[test]
fn every_undeclared_identifier_in_a_module_is_reported_at_once() {
    let errors = semantic_errors(
        analyze(&module_src(
            "real x, y;\nanalog begin\n  x = undefined_a;\n  y = undefined_b;\n  \
             I(p, n) <+ V(p, n) * x * y * undefined_c;\nend",
        ))
        .expect_err("three names are undeclared"),
    );
    let names: Vec<_> = errors
        .iter()
        .map(|error| match &error.kind {
            SemanticErrorKind::UndeclaredSymbol { name } => name.to_string(),
            other => panic!("unexpected {other}"),
        })
        .collect();
    assert_eq!(names, ["undefined_a", "undefined_b", "undefined_c"]);
}

/// Built-in constants and block-local variables are declarations.
#[test]
fn builtin_constants_and_block_locals_resolve() {
    analyze(&module_src(
        "analog begin : blk\n  real k;\n  k = M_PI + P_E + M_SQRT2;\n  \
         I(p, n) <+ V(p, n) * k / inf;\nend",
    ))
    .expect("built-in constants and block locals are declared names");
}

/// A call to no analog function and no built-in names the function.
#[test]
fn a_call_to_an_undeclared_function_is_an_unknown_function() {
    let source = module_src("analog I(p, n) <+ myfunc(V(p, n));");
    let errors = semantic_errors(analyze(&source).expect_err("myfunc is undeclared"));
    assert!(
        matches!(&errors[..], [error] if matches!(&error.kind,
            SemanticErrorKind::UnknownFunction(name) if name == "myfunc")),
        "{errors:?}"
    );
    assert_eq!(spanned(&source, errors[0].span), "myfunc(V(p, n))");
}

/// A standard system task or function the analog code cannot run is
/// unsupported; a name no standard defines is unknown. Both used to be the
/// other way round ("Unknown function: '$debug'", "Unsupported feature:
/// System function: $foobar").
#[test]
fn system_names_are_unsupported_when_standard_and_unknown_otherwise() {
    for (body, expected) in [
        (
            "analog begin $timeformat(-9); I(p, n) <+ V(p, n); end",
            "System task '$timeformat' cannot be used in analog code",
        ),
        (
            "analog begin $foobar(1); I(p, n) <+ V(p, n); end",
            "Unknown system task: '$foobar'",
        ),
        (
            "analog I(p, n) <+ V(p, n) * $foobar(1);",
            "Unknown system function: '$foobar'",
        ),
        (
            "integer c;\nanalog begin c = $fgetc(1); I(p, n) <+ V(p, n); end",
            "System function '$fgetc' cannot be used in analog code",
        ),
    ] {
        let diagnostic = analyze(&module_src(body)).expect_err(body).to_string();
        assert!(diagnostic.contains(expected), "{body}: {diagnostic}");
    }
}

/// `g0 .. g{depth-1}`, each calling the previous one, and a contribution
/// through the last.
fn function_chain(depth: usize) -> String {
    let mut body =
        String::from("analog function real g0; input x; real x; g0 = x + 1; endfunction\n");
    for level in 1..depth {
        body.push_str(&format!(
            "analog function real g{level}; input x; real x; g{level} = g{}(x) + 1; endfunction\n",
            level - 1
        ));
    }
    body.push_str(&format!("analog I(p, n) <+ g{}(V(p, n));", depth - 1));
    module_src(&body)
}

/// A deep chain of distinct functions is not recursion: seventeen used to be
/// refused as "Circular dependency in analog function 'g0' (recursive call
/// chain?)". Analysis runs on the compiler's own stack, as every public entry
/// point runs it.
#[test]
fn a_deep_chain_of_distinct_analog_functions_is_not_recursion() {
    crate::compile_stack::run("", || analyze(&function_chain(64)))
        .expect("sixty-four distinct nested functions inline");
    let diagnostic = crate::compile_stack::run("", || analyze(&function_chain(80)))
        .expect_err("eighty nested calls exceed the inlining depth")
        .to_string();
    assert!(
        diagnostic.contains("this compiler inlines analog function calls at most 64 deep"),
        "{diagnostic}"
    );
    assert!(!diagnostic.contains("ircular"), "{diagnostic}");
}

/// True recursion is named with its cycle.
#[test]
fn a_recursive_analog_function_is_named_with_its_cycle() {
    let diagnostic = analyze(&module_src(
        "analog function real f; input x; real x; f = x > 1 ? g(x - 1) : 1; endfunction\n\
         analog function real g; input x; real x; g = f(x); endfunction\n\
         analog I(p, n) <+ f(V(p, n));",
    ))
    .expect_err("f and g call each other")
    .to_string();
    assert!(
        diagnostic.contains("Circular dependency in analog function 'f' (f -> g -> f)"),
        "{diagnostic}"
    );
}

/// An undeclared name in a parameter default is a semantic error at the
/// name (the audit's d25 reached code generation); names a default may
/// legitimately read still resolve.
#[test]
fn an_undeclared_name_in_a_parameter_default_is_reported_at_the_name() {
    let source = module_src("parameter real q = zz * 2;\nanalog I(p, n) <+ V(p, n);");
    let errors = semantic_errors(analyze(&source).expect_err("zz is undeclared"));
    assert!(
        matches!(&errors[..], [error] if matches!(&error.kind,
            SemanticErrorKind::UndeclaredSymbol { name } if name == "zz")),
        "{errors:?}"
    );
    assert_eq!(spanned(&source, errors[0].span), "zz");
    analyze(&module_src(
        "parameter real a = 2;\nparameter real b = a * M_PI + $port_connected(p);\n\
         analog I(p, n) <+ V(p, n) * b;",
    ))
    .expect("parameters, constants and ports resolve in a default");
}

/// The ports of a mixed module that declare nothing take the domain their
/// uses give them (Verilog-AMS LRM 2.4 Annex F.2.1): `a`, which only the
/// `always` block reads, is a wire, and `b`, which the analog block probes,
/// stays a continuous node. `b` used to be a wire as well, which left `V(b)`
/// naming no node at all: "Undeclared symbol: 'b'".
#[test]
fn a_mixed_modules_undeclared_ports_take_the_domain_their_uses_give_them() {
    let module = analyze_one(
        "module mix(a, b, y);\n\
         input a, b; output y; electrical y;\n\
         reg r;\n\
         always @(a) r = a;\n\
         analog V(y) <+ 2.0 * V(b);\n\
         endmodule",
    );
    let wires: Vec<&str> = module
        .digital
        .signals
        .iter()
        .filter(|signal| signal.class == DigitalSignalClass::Net(DigitalNetKind::Wire))
        .map(|signal| signal.name.as_str())
        .collect();
    assert_eq!(wires, ["a"]);
    let disciplines: Vec<(&str, &str)> = module
        .ports
        .iter()
        .map(|port| (port.name.as_str(), port.discipline.as_str()))
        .collect();
    assert!(
        disciplines.contains(&("b", "electrical")),
        "{disciplines:?}"
    );
}

/// A port both blocks use by name is continuous, the analog block's use
/// deciding it, so the process that names it is refused where it does, with
/// the access function section 7.3.3 reads a continuous net through.
#[test]
fn a_process_naming_a_port_the_analog_block_probes_is_refused_at_the_name() {
    let source = "module both(a, y);\n\
                  input a; output y; electrical y;\n\
                  reg r;\n\
                  always @(posedge r) r = a;\n\
                  analog V(y) <+ 2.0 * V(a);\n\
                  endmodule";
    let errors = semantic_errors(analyze(source).expect_err("a process cannot name a node"));
    let [error] = errors.as_slice() else {
        panic!("{errors:?}")
    };
    assert!(
        matches!(&error.kind, SemanticErrorKind::InvalidExpression(message)
            if message.contains("`a` is a continuous net") && message.contains("`V(a)`")),
        "{error:?}"
    );
    assert_eq!(spanned(source, error.span), "a");
}

/// Each bad name in a process's own sensitivity list is reported once, at the
/// name: an undeclared one, a named event waited on for an edge, and a
/// continuous net. The list was checked where it became the process's
/// sensitivity and again as the statement's event control, so each came out
/// twice.
#[test]
fn a_bad_name_in_a_sensitivity_list_is_reported_once_at_the_name() {
    for (body, name) in [
        ("always @(zz) r = 1;", "zz"),
        ("event e; always @(posedge e) r = 1;", "posedge e"),
        ("always @(a) r = 1;\nanalog V(y) <+ V(a);", "a"),
    ] {
        let source =
            format!("module m(a, y);\ninput a; output y; electrical y;\nreg r;\n{body}\nendmodule");
        let errors =
            semantic_errors(analyze(&source).expect_err("the list names nothing to wait on"));
        let [error] = errors.as_slice() else {
            panic!("{body}: {errors:?}")
        };
        assert_eq!(spanned(&source, error.span), name, "{body}: {error:?}");
    }
}

/// An analog operator in a genvar loop runs on every evaluation: the loop is
/// unrolled at elaboration, so it is not runtime control flow (LRM section
/// 4.5.15). An integer loop with the same body stays refused.
#[test]
fn an_analog_operator_in_a_genvar_loop_is_not_runtime_control_flow() {
    let module = analyze_one(&module_src(
        "genvar i;
         analog for (i = 0; i < 4; i = i + 1) I(p, n) <+ ddt(0.25e-9 * V(p, n));",
    ));
    assert_eq!(module.contributions.len(), 4);
    let error = analyze(&module_src(
        "integer i;
         analog for (i = 0; i < 3; i = i + 1) I(p, n) <+ ddt(1e-9 * V(p, n));",
    ))
    .expect_err("an integer loop is runtime control flow");
    assert!(
        error.to_string().contains("runtime control flow"),
        "{error}"
    );
}

/// A contribution in a loop bounded by a parameter adds into one total per
/// branch, contributed once after the loop.
#[test]
fn contributions_in_a_parameter_bounded_loop_add_into_one_contribution_per_branch() {
    let module = analyze_one(&module_src(
        "parameter integer count = 4 from [1:inf);
         integer k;
         analog begin
             for (k = 0; k < count; k = k + 1) begin
                 I(p, n) <+ V(p, n) / 1k;
                 if (k > 1) I(p, n) <+ 1e-3;
             end
             I(p, n) <+ 2e-3;
         end",
    ));
    let flows: Vec<_> = module
        .contributions
        .iter()
        .filter(|contribution| contribution.is_current)
        .collect();
    assert_eq!(flows.len(), 2, "{:?}", module.contributions);
    // A while and a repeat loop take the same route.
    for body in [
        "integer k; analog begin k = 0; while (k < count) begin V(p, n) <+ 1.0; k = k + 1; end end",
        "analog repeat (count) V(p, n) <+ 1.0;",
    ] {
        let module = analyze_one(&module_src(&format!(
            "parameter integer count = 2 from [1:inf); {body}"
        )));
        assert_eq!(module.contributions.len(), 1, "{body}");
        assert!(!module.contributions[0].is_current, "{body}");
    }
}

/// A branch the loop index chooses has no single total; the refusal points
/// to genvar. A loop that gives one branch both a potential and a flow is
/// refused too.
#[test]
fn a_loop_whose_index_chooses_the_branch_is_refused_toward_genvar() {
    let source = "module bus(a);
        inout [0:3] a; electrical [0:3] a;
        parameter integer count = 4 from [1:4];
        integer k;
        analog for (k = 0; k < count; k = k + 1) I(a[k]) <+ 1e-3;
    endmodule";
    let error = analyze(source).expect_err("the loop index chooses the branch");
    let message = error.to_string();
    assert!(message.contains("depends on 'k'"), "{message}");
    assert!(message.contains("genvar"), "{message}");

    let error = analyze(&module_src(
        "parameter integer count = 2 from [1:inf);
         integer k;
         analog for (k = 0; k < count; k = k + 1)
             if (k == 0) V(p, n) <+ 1.0; else I(p, n) <+ 1e-3;",
    ))
    .expect_err("a potential and a flow on one branch");
    assert!(
        error.to_string().contains("both a potential and a flow"),
        "{error}"
    );
}

/// An integer constant times a built-in operator is real arithmetic: the
/// operator's result is real, so `3*transition(...)` is not an integer
/// multiply, whose derivative the interpreter's Jacobian drops.
#[test]
fn an_integer_times_a_built_in_operator_is_a_real_multiply() {
    let module = analyze_one(&module_src(
        "analog V(p, n) <+ 3 * transition(V(p), 0, 1n) + 2 * laplace_nd(V(p), '{1.0}, '{1.0, 1e-9});",
    ));
    let mut operators = Vec::new();
    let mut expression = module.contributions[0].expression.clone();
    let mut pending = vec![&mut expression];
    while let Some(node) = pending.pop() {
        if let Expression::Binary(binary) = node {
            operators.push(binary.op);
        }
        flow_probes::for_child_mut(node, &mut |child| pending.push(child));
    }
    assert!(operators.contains(&BinaryOp::Mul), "{operators:?}");
    assert!(!operators.contains(&BinaryOp::IntMul), "{operators:?}");
}

/// An `idt` assert that changes during the run is lowered to an integral
/// that restarts from its initial condition. The value it keeps from the
/// last accepted point is the compiler's, so no warning names it; an assert
/// fixed for the instance keeps its simpler form.
#[test]
fn an_idt_assert_that_changes_is_lowered_to_a_restarting_integral() {
    let file = analyze(&module_src(
        "analog V(p, n) <+ idt(V(p), 0.25, V(p) > 0.5) + idt(V(p), 0.0, 0);",
    ))
    .expect("a changing assert resets the integral");
    assert!(
        file.warnings
            .iter()
            .all(|warning| warning.code != RETAINED_VARIABLE_CODE),
        "{:?}",
        file.warnings
    );
    let module = file.modules.into_values().next().unwrap();
    let retained: Vec<_> = module
        .variables
        .iter()
        .filter(|variable| variable.retains_input)
        .map(|variable| variable.name.as_str())
        .collect();
    assert_eq!(retained.len(), 1, "{retained:?}");
    assert!(
        retained[0].starts_with("$rspice$idt_start$"),
        "{retained:?}"
    );
}

#[test]
fn repeat_initializers_and_increments_share_sites_in_both_forms() {
    let m = analyze_one(&module_src(
        "parameter integer nrep=3; integer i;
         analog begin repeat(nrep) i=i+1; I(p,n)<+i; end",
    ));
    let [
        AnalyzedStatement::Assignment(count),
        AnalyzedStatement::Assignment(index),
        AnalyzedStatement::Loop(flat),
    ] = m.statements.as_slice()
    else {
        panic!("missing flat repeat initialization")
    };
    let [
        AnalyzedRegion::Assignment(count_region),
        AnalyzedRegion::Assignment(index_region),
        AnalyzedRegion::Loop { body, .. },
        AnalyzedRegion::Contribution(_),
    ] = m.body.as_slice()
    else {
        panic!("missing structured repeat initialization")
    };
    let Some(AnalyzedStatement::Assignment(inc)) = flat.body.last() else {
        panic!("flat increment")
    };
    let Some(AnalyzedRegion::Assignment(inc_region)) = body.last() else {
        panic!("structured increment")
    };
    for (a, b) in [
        (count, count_region),
        (index, index_region),
        (inc, inc_region),
    ] {
        assert_eq!(a.site, b.site);
        assert_eq!(a.target, b.target);
    }
    assert_ne!(count.site, index.site);
    assert_eq!(index.target, inc.target);
    assert_eq!(constant_value(&index.expression), 0.0);
}
