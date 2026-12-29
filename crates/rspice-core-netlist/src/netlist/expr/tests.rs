//! Unit tests for the expression engine.
//!
//! The statistical-function tests pin both the distribution properties
//! (moments, bounds) and the determinism contract: a given seed must
//! reproduce the identical draw sequence on every platform and run.

use super::behavioral::behavioral_expression_references_frequency;
use super::eval::evaluate_complex_with_functions;
use super::*;
use crate::abort_signal::CountingAbort;
use crate::config::ExpressionDialect;

#[test]
fn host_functions_preserve_lazy_branches_scopes_complex_values_and_random_order() {
    for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
        let mut ctx = ParamContext::new();
        ctx.set_expression_dialect(dialect);
        ctx.set_random_seed(43);
        ctx.define_function("nested", vec!["x".into()], "root(x)+2j");
        ctx.define_function("broken", vec![], "(");
        let mut reference = ParamContext::new();
        reference.set_expression_dialect(dialect);
        reference.set_random_seed(43);
        let expected = eval_expression_complex("aunif(0,1)+2*aunif(0,1)+4j", &reference).unwrap();
        let mut calls = Vec::new();
        let expression =
            parse_expression("if(1,nested(aunif(0,1)+2*aunif(0,1)),broken())").unwrap();
        let result = evaluate_complex_with_functions(
            &expression,
            &ctx,
            &mut |_| Ok(None),
            &mut |name, args| {
                if name != "ROOT" {
                    return Ok(None);
                }
                calls.push(args.to_vec());
                Ok(Some(args[0] + ComplexValue::new(0.0, 2.0)))
            },
        )
        .unwrap();
        assert_eq!(result, expected);
        assert_eq!(calls, [vec![ComplexValue::from(expected.re)]]);
        assert_eq!(
            eval_expression_complex("aunif(0,1)", &ctx).unwrap(),
            eval_expression_complex("aunif(0,1)", &reference).unwrap()
        );
        ctx.define_function("root", vec!["x".into()], "x+5j");
        assert_eq!(
            evaluate_complex_with_functions(
                &parse_expression("root(3)").unwrap(),
                &ctx,
                &mut |_| Ok(None),
                &mut |_, _| panic!("user definition wins")
            )
            .unwrap(),
            ComplexValue::new(3.0, 5.0)
        );
        assert_eq!(
            evaluate_complex_with_functions(
                &parse_expression("if(0,absent(9),2)").unwrap(),
                &ctx,
                &mut |_| Ok(None),
                &mut |_, _| panic!("dead branch called host")
            )
            .unwrap(),
            ComplexValue::from(2.0)
        );
    }
}

#[test]
fn host_function_failures_propagate_without_fallback_or_dialect_normalization() {
    let mut ctx = ParamContext::new();
    ctx.set_expression_dialect(ExpressionDialect::Xyce);
    let expression = parse_expression("root(1)").unwrap();
    let result =
        evaluate_complex_with_functions(&expression, &ctx, &mut |_| Ok(None), &mut |name, args| {
            assert_eq!(name, "ROOT");
            assert_eq!(args, [ComplexValue::from(1.0)]);
            Err(ExprError::InvalidArgument("root unavailable".into()))
        });
    assert!(
        matches!(result, Err(ExprError::InvalidArgument(message)) if message == "root unavailable")
    );
    assert!(matches!(
        evaluate_complex_with_functions(&expression, &ctx, &mut |_| Ok(None), &mut |_, _| Ok(None)),
        Err(ExprError::UnknownFunction(_))
    ));
}

#[test]
fn nested_curly_grouping_is_canonical_and_reports_its_delimiter() {
    let parenthesized = parse_expression("1+((2*3))").expect("parenthesized grouping parses");
    let braced = parse_expression("1+{{2*3}}").expect("nested curly grouping parses");
    assert_eq!(format!("{parenthesized:?}"), format!("{braced:?}"));
    assert!(matches!(
        parse_expression("{1+2").expect_err("missing brace must fail"),
        ExprError::TrailingInput(detail) if detail == "missing closing brace"
    ));
}

#[test]
fn lead_current_named_user_functions_keep_their_argument_expressions() {
    let mut ctx = ParamContext::new();
    ctx.define_function("ID", vec!["X".into()], "X+1");
    ctx.define_function("IC", vec!["X".into(), "Y".into()], "X*Y");
    ctx.set("A", 2.0);
    assert_eq!(eval_with(&ctx, "ID(2)"), 3.0);
    assert_eq!(eval_with(&ctx, "ID(A+1)"), 4.0);
    assert_eq!(eval_with(&ctx, "ID(A)"), 3.0);
    assert_eq!(eval_with(&ctx, "IC(-A, ID(.5))"), -3.0);

    // Device references keep the raw lead-current probe grammar.
    for (expression, device) in [
        ("IC(Q1)", "Q1"),
        ("IC(X1:Q1)", "X1:Q1"),
        ("ID( x1.m2 )", "X1.M2"),
        ("IS(*)", "*"),
    ] {
        match parse_expression(expression).expect("lead-current probe parses") {
            Expr::FnCall { args, .. } => {
                assert!(
                    matches!(args.as_slice(), [Expr::Param(name)] if name == device),
                    "{expression} must keep its device reference: {args:?}"
                );
            }
            other => panic!("{expression} must parse as a probe call: {other:?}"),
        }
    }
}

fn eval_with(ctx: &ParamContext, input: &str) -> Value {
    eval_expression(input, ctx).unwrap_or_else(|e| panic!("eval `{input}` failed: {e}"))
}

#[test]
fn permissive_expression_parser_polls_abort_during_token_traversal() {
    for expression in ["1".repeat(4096), format!("{}1", " ".repeat(4096))] {
        let abort = CountingAbort::new(128);
        assert!(matches!(
            parse_expression_with_abort(&expression, &abort),
            Err(ParseExpressionWithAbortError::Aborted)
        ));
        assert!(
            abort.count() > 128,
            "the abort must be observed from inside parser traversal"
        );
    }
}

#[test]
fn bare_named_constants_parse_as_numbers() {
    let ctx = ParamContext::new();
    assert!((eval_with(&ctx, "pi") - std::f64::consts::PI).abs() < 1.0e-15);
    assert!((eval_with(&ctx, "exp") - std::f64::consts::E).abs() < 1.0e-15);
    assert!((eval_with(&ctx, "2*exp") - 2.0 * std::f64::consts::E).abs() < 1.0e-15);
    assert!((eval_with(&ctx, "exp(1)") - std::f64::consts::E).abs() < 1.0e-15);
    assert_eq!(eval_with(&ctx, "true"), 1.0);
    assert_eq!(eval_with(&ctx, "FALSE"), 0.0);
}

/// A suffixed number in a parameter expression is the double nearest the
/// decimal it writes, as it is in a value position: `10u` was the double
/// nearest 10 times the double nearest 1e-6, and `(10u-10e-6)*1e21` read
/// -1.694 instead of 0.
#[test]
fn suffixed_numbers_are_the_double_nearest_their_decimal() {
    let ctx = ParamContext::new();
    assert_eq!(eval_with(&ctx, "(10u-10e-6)*1e21"), 0.0);
    assert_eq!(eval_with(&ctx, "(1.1f-1.1e-15)*1e45"), 0.0);
    assert_eq!(eval_with(&ctx, "(4.1meg-4.1e6)*1e21"), 0.0);
    assert_eq!(eval_with(&ctx, "(3mil-762e-7)*1e21"), 0.0);
    assert_eq!(eval_with(&ctx, "(10uF-10e-6)*1e21"), 0.0);
}

#[test]
fn ngspice_min_max_reduce_one_or_many_arguments() {
    let ctx = ParamContext::new();
    assert_eq!(eval_with(&ctx, "min(7)"), 7.0);
    assert_eq!(eval_with(&ctx, "max(7)"), 7.0);
    assert_eq!(eval_with(&ctx, "min(7, -2, 4, 1)"), -2.0);
    assert_eq!(eval_with(&ctx, "max(7, -2, 14, 1)"), 14.0);
}

#[test]
fn circuit_probe_arguments_preserve_digit_leading_node_names() {
    let expression = parse_expression("v(1b)+v(2a,0)").expect("probe expression parses");
    let Expr::BinOp { left, right, .. } = expression else {
        panic!("expected binary probe expression");
    };
    let Expr::FnCall { name, args } = *left else {
        panic!("expected left voltage probe");
    };
    assert_eq!(name, "V");
    assert!(matches!(args.as_slice(), [Expr::Param(node)] if node == "1B"));

    let Expr::FnCall { name, args } = *right else {
        panic!("expected right voltage probe");
    };
    assert_eq!(name, "V");
    assert!(matches!(
        args.as_slice(),
        [Expr::Param(pos), Expr::Param(neg)] if pos == "2A" && neg == "0"
    ));
}

#[test]
fn derived_probe_accessors_preserve_hierarchical_raw_arguments() {
    for accessor in [
        "V", "VM", "VR", "VI", "VP", "VDB", "I", "IM", "IR", "II", "IP", "IDB", "P", "W",
    ] {
        let expression = parse_expression(&format!("{accessor}( X1 : A )"))
            .unwrap_or_else(|error| panic!("{accessor} hierarchical probe failed: {error}"));
        assert!(matches!(
            expression,
            Expr::FnCall { ref name, ref args }
                if name == accessor
                    && matches!(args.as_slice(), [Expr::Param(symbol)] if symbol == "X1 : A")
        ));
    }

    for name in ["P", "W"] {
        let call = parse_expression(&format!("{name}(x + 1)")).unwrap();
        assert!(
            matches!(call, Expr::FnCall { args, .. } if matches!(args.as_slice(), [Expr::BinOp { .. }]))
        );
    }

    for accessor in ["DNO", "DNI"] {
        let expression = parse_expression(&format!("{accessor}(X2:R1, thermal)"))
            .unwrap_or_else(|error| panic!("{accessor} hierarchical probe failed: {error}"));
        assert!(matches!(
            expression,
            Expr::FnCall { ref name, ref args }
                if name == accessor
                    && matches!(args.as_slice(), [Expr::Param(device), Expr::Param(mechanism)] if device == "X2:R1" && mechanism == "THERMAL")
        ));
    }
}

#[test]
fn modulo_operator_matches_xyce_precedence() {
    let ctx = ParamContext::new();
    assert_eq!(eval_with(&ctx, "2 + 6*5/2%4 - 1"), 4.0);
    assert_eq!(eval_with(&ctx, "8%3*2"), 2.0);
}

#[test]
fn fmod_and_mod_functions_use_truncating_quotient_sign_rules() {
    let ctx = ParamContext::new();
    for name in ["fmod", "mod"] {
        assert_eq!(eval_with(&ctx, &format!("{name}(5.5, 2)")), 1.5);
        assert_eq!(eval_with(&ctx, &format!("{name}(-5.5, 2)")), -1.5);
        assert_eq!(eval_with(&ctx, &format!("{name}(5.5, -2)")), 1.5);
        assert_eq!(eval_with(&ctx, &format!("{name}(-5.5, -2)")), -1.5);
        assert_eq!(eval_with(&ctx, &format!("{name}(99.5, 3)")), 0.5);
        assert_eq!(
            eval_with(&ctx, &format!("{name}(-4, 2)")).to_bits(),
            (-0.0_f64).to_bits(),
            "an exact remainder retains the dividend's negative sign"
        );
    }
}

#[test]
fn fmod_and_mod_functions_reject_invalid_arity_and_divisors() {
    let ctx = ParamContext::new();
    for name in ["fmod", "mod"] {
        assert!(matches!(
            eval_expression(&format!("{name}(1)"), &ctx),
            Err(ExprError::WrongArgCount(_))
        ));
        assert!(matches!(
            eval_expression(&format!("{name}(1, 2, 3)"), &ctx),
            Err(ExprError::WrongArgCount(_))
        ));
        assert!(matches!(
            eval_expression(&format!("{name}(1, 0)"), &ctx),
            Err(ExprError::DivisionByZero)
        ));
        assert!(matches!(
            eval_expression(&format!("{name}(1, -0.0)"), &ctx),
            Err(ExprError::DivisionByZero)
        ));
        assert!(matches!(
            eval_expression(&format!("{name}(log(0), 2)"), &ctx),
            Err(ExprError::InvalidArgument(_))
        ));
        assert!(matches!(
            eval_expression(&format!("{name}(1, log(0))"), &ctx),
            Err(ExprError::InvalidArgument(_))
        ));
    }
}

#[test]
fn table_function_clamps_outside_defined_range() {
    let ctx = ParamContext::new();
    assert_eq!(eval_with(&ctx, "table(110n%120n,0,0,60n,3.3,100n,0)"), 0.0);
    assert!((eval_with(&ctx, "table(200n%120n,0,0,60n,3.3,100n,0)") - 1.65).abs() < 1.0e-12);
}

#[test]
fn function_arguments_accept_comparison_and_ternary_expressions() {
    let mut ctx = ParamContext::new();
    ctx.set("A", 1.0);
    ctx.set("B", 2.0);
    ctx.set("C", 3.0);
    ctx.set("D", 4.0);

    assert_eq!(eval_with(&ctx, "if(A==B,C,D)"), 4.0);
    assert_eq!(eval_with(&ctx, "if(A<=B,C,D)"), 3.0);
    assert_eq!(eval_with(&ctx, "if(A!=B,(A>B)?C:D,D)"), 4.0);
}

#[test]
fn xyce_single_character_logical_ops_match_double_character_forms() {
    let mut ctx = ParamContext::new();
    ctx.set("BEDROCK", 0.033e-6);
    ctx.set("SLAGHEAP", 0.035e-6);

    assert_eq!(
        eval_with(
            &ctx,
            "0.034u <= slagheap & slagheap < 0.036u & 0.032u <= bedrock & bedrock < 0.034u ? 0.001u : 0",
        ),
        0.001e-6
    );
    assert_eq!(eval_with(&ctx, "0 | 0"), 0.0);
    assert_eq!(eval_with(&ctx, "0 | 5"), 1.0);
    assert_eq!(eval_with(&ctx, "1 && 0 || 2"), 1.0);
}

/// The shape of Xyce's bug_1222_son_1 deck: `dino` calls `great_gazoo` in an
/// argument of a call that reaches `great_gazoo` again. Its value is 7 worked
/// out by hand; Xyce itself answers 0 there, and 0 for `sq(inc(sq(2)))`, where
/// QSPICE and ngspice give 25.
#[test]
fn a_function_reached_again_through_an_argument_keeps_each_call_s_arguments() {
    let mut ctx = ParamContext::new();
    ctx.set("MRSLATE", 1.0);
    ctx.set("BEDROCK", 1.0);
    ctx.set("PEBBLES", 2.0);
    ctx.define_function(
        "betty",
        vec!["bedrock".to_string(), "slagheap".to_string()],
        "bedrock == 0 ? 0 : 7",
    );
    ctx.define_function(
        "great_gazoo",
        vec![
            "bedrock".to_string(),
            "pebbles".to_string(),
            "bammbamm".to_string(),
            "hatrock".to_string(),
        ],
        "mrSlate ? betty(bedrock, pebbles) : 0",
    );
    ctx.define_function(
        "wilma",
        vec![
            "bedrock".to_string(),
            "pebbles".to_string(),
            "bammbamm".to_string(),
            "slaghoople".to_string(),
            "hatrock".to_string(),
        ],
        "great_gazoo(bedrock, pebbles, bammbamm, hatrock)",
    );
    ctx.define_function(
        "dino",
        vec![
            "bedrock".to_string(),
            "pebbles".to_string(),
            "bammbamm".to_string(),
            "slaghoople".to_string(),
            "hatrock".to_string(),
        ],
        "wilma(bedrock + great_gazoo(bedrock, pebbles, bammbamm, hatrock), pebbles, bammbamm, slaghoople, hatrock)",
    );

    assert_eq!(eval_with(&ctx, "betty(bedrock, pebbles)"), 7.0);
    assert_eq!(eval_with(&ctx, "great_gazoo(bedrock, pebbles, 0, 0)"), 7.0);
    assert_eq!(eval_with(&ctx, "dino(bedrock, pebbles, 0, 0, 0)"), 7.0);
    assert_eq!(eval_with(&ctx, "great_gazoo(bedrock, pebbles, 0, 0)"), 7.0);
}

#[test]
fn prepared_expressions_match_repeated_standard_evaluation() {
    let mut ctx = ParamContext::new();
    ctx.set_expression_dialect(ExpressionDialect::Xyce);
    ctx.set("X", 2.0);
    ctx.set("Y", 5.0);
    ctx.set("SELECT", 1.0);
    ctx.define_function("SCALE", vec!["A".to_string()], "A*3+Y");
    let expression = parse_expression("SCALE(IF(SELECT,X,Y))+SIN(X)").unwrap();
    let mut prepared = PreparedExpression::compile(&expression, &ctx).unwrap();

    for select in [1.0, 0.0, 1.0, 0.0] {
        ctx.set("SELECT", select);
        let expected = evaluate_complex_raw(&expression, &ctx).unwrap();
        let actual = prepared.evaluate_with(&ctx, &mut |_| Ok(None)).unwrap();
        assert_eq!(actual, expected);
    }
}

#[test]
fn prepared_if_and_ternary_read_only_the_selected_arm() {
    let ctx = ParamContext::new();
    for source in [
        "IF(CONDITION,THEN_VALUE,ELSE_VALUE)",
        "CONDITION ? THEN_VALUE : ELSE_VALUE",
    ] {
        let expression = parse_expression(source).unwrap();
        let mut prepared = PreparedExpression::compile(&expression, &ctx).unwrap();

        for (condition, expected_name, expected_value) in
            [(1.0, "THEN_VALUE", 11.0), (0.0, "ELSE_VALUE", 29.0)]
        {
            let mut reads = Vec::new();
            let value = prepared
                .evaluate_with(&ctx, &mut |name| {
                    reads.push(name.to_string());
                    Ok(Some(ComplexValue::from(match name {
                        "CONDITION" => condition,
                        "THEN_VALUE" => 11.0,
                        "ELSE_VALUE" => 29.0,
                        _ => unreachable!("unexpected prepared parameter {name}"),
                    })))
                })
                .unwrap();
            assert_eq!(value, ComplexValue::from(expected_value));
            assert_eq!(reads, ["CONDITION", expected_name]);
        }
    }
}

#[test]
fn prepared_external_nodes_are_disjoint_from_authored_parameters() {
    let mut ctx = ParamContext::new();
    let authored = "__RSPICE_LIVE_PROBE_0";
    let internal = "\0RSPICE_LIVE_PROBE_0";
    ctx.set(authored, 7.0);
    let expression = Expr::BinOp {
        op: BinOpKind::Add,
        left: Box::new(Expr::Param(authored.to_string())),
        right: Box::new(Expr::Param(internal.to_string())),
    };
    let externals = std::collections::HashSet::from([internal.to_string()]);
    let mut prepared = PreparedExpression::compile_with_external_parameters(
        &expression,
        &ctx,
        &externals,
        &crate::NoAbort,
    )
    .unwrap();
    let mut runtime_parameters = Vec::new();
    prepared.visit_runtime_parameters(|name| runtime_parameters.push(name.to_string()));
    assert_eq!(runtime_parameters, [authored]);

    let mut external_reads = Vec::new();
    let value = prepared
        .evaluate_with(&ctx, &mut |name| {
            external_reads.push(name.to_string());
            Ok((name == internal).then_some(ComplexValue::from(3.0)))
        })
        .unwrap();
    assert_eq!(value, ComplexValue::from(10.0));
    assert_eq!(external_reads, [authored, internal]);
}

#[test]
fn parameter_directions_preserve_complex_values_and_small_effects() {
    let mut failures = Vec::new();
    for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
        let mut ctx = ParamContext::new();
        ctx.set_expression_dialect(dialect);
        ctx.set_complex("J", ComplexValue::new(0.0, 1.0));
        ctx.set("NEGATIVE", -2.0);
        let small_exp = ((-400.0_f64).exp() * 1e150).powi(2);
        let cases: &[(&str, Value, ComplexValue)] = &[
            ("1+1e-8*p", 0.0, 1e-8.into()),
            ("1+(1e200*p)*1e200*1e-200", 0.0, 1e200.into()),
            ("1+1e300*exp(p-800)", 0.0, small_exp.into()),
            ("ln(1e-200+1e-200*p)", 0.0, 1.0.into()),
            ("j*p", 2.0, ComplexValue::new(0.0, 1.0)),
            ("ln(p+j)", 2.0, ComplexValue::new(0.4, -0.2)),
            ("sqrt(-4+p)", 0.0, ComplexValue::new(0.0, -0.25)),
            // Unary minus also negates the literal's zero imaginary part.
            ("img(sqrt(-1)*p)", 2.0, (-1.0).into()),
            ("real((1+2*j)*p)", 2.0, 1.0.into()),
            ("img((1+2*j)*p)", 2.0, 2.0.into()),
            ("abs(p+3*j)", 4.0, 0.8.into()),
            ("db(p+3*j)", 4.0, (3.2 / std::f64::consts::LN_10).into()),
            (
                "phase(p+3*j)",
                4.0,
                (-0.12 * 180.0 / std::f64::consts::PI).into(),
            ),
            ("sin(p)", 0.4, 0.4_f64.cos().into()),
            ("cos(p)", 0.4, (-0.4_f64.sin()).into()),
            ("tan(p)", 0.4, (1.0 / 0.4_f64.cos().powi(2)).into()),
            ("asin(p)", 0.4, (1.0 / 0.84_f64.sqrt()).into()),
            ("acos(p)", 0.4, (-1.0 / 0.84_f64.sqrt()).into()),
            ("atan(p)", 2.0, 0.2.into()),
            ("sinh(p)", 2.0, 2.0_f64.cosh().into()),
            ("cosh(p)", 2.0, 2.0_f64.sinh().into()),
            ("tanh(p)", 2.0, (1.0 / 2.0_f64.cosh().powi(2)).into()),
            ("asinh(p)", 2.0, (1.0 / 5.0_f64.sqrt()).into()),
            ("acosh(p)", 2.0, (1.0 / 3.0_f64.sqrt()).into()),
            ("atanh(p)", 0.4, (1.0 / 0.84).into()),
            ("pow(p,3)", -2.0, 12.0.into()),
            (
                "pow(NEGATIVE,p)",
                2.0,
                ComplexValue::new(
                    4.0 * 2.0_f64.ln(),
                    if dialect == ExpressionDialect::Xyce {
                        4.0
                    } else {
                        -4.0
                    } * std::f64::consts::PI,
                ),
            ),
            ("limit(0,p,10)", 2.0, 1.0.into()),
            ("table(3,p,0,4,8)", 2.0, (-2.0).into()),
            ("table(3,0,p,4,8)", 2.0, 0.25.into()),
            ("min(p,0,-1)", 0.0, 0.0.into()),
            ("min(p,p)", 2.0, 1.0.into()),
            ("if(0,sqrt(p),sin(0)+p)", 2.0, 1.0.into()),
        ];
        for &(source, point, expected) in cases {
            ctx.set("P", point);
            ctx.seed_parameter_direction("P", false);
            let ordinary = eval_expression_complex(source, &ctx).unwrap();
            let (value, direction) = ctx
                .evaluate_parameter_binding(source)
                .unwrap_or_else(|error| panic!("{dialect:?} {source}: {error}"));
            if value != ordinary {
                failures.push(format!(
                    "nominal {dialect:?} {source}: {value:?} != {ordinary:?}"
                ));
            }
            let actual = direction.unwrap().unwrap().binary64();
            let scale = if expected == ComplexValue::from(0.0) {
                1.0
            } else {
                expected.norm()
            };
            let relative = (actual - expected).norm() / scale;
            if !relative.is_finite() || relative >= 2e-13 {
                failures.push(format!(
                    "{dialect:?} {source}: {actual:?}, expected {expected:?}"
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn parameter_directions_use_the_authored_random_draws_once() {
    let source = "AGAUSS(1+1e-8*p,1e-8*p,2)+UNIF(1,p)+LIMIT(1,p)+GAUSS(p,2,3)+AGAUSS(1,3,2+p)";
    for mode in [StatisticalParamMode::Sample, StatisticalParamMode::Nominal] {
        let mut ctx = ParamContext::new();
        ctx.set_random_seed(7523);
        ctx.set_statistical_mode(mode);
        ctx.set("P", 0.0);
        let ordinary = ctx.isolated_random_clone();
        ctx.seed_parameter_direction("P", false);
        let expected_value = eval_expression_complex(source, &ordinary).unwrap();
        let (value, direction) = ctx.evaluate_parameter_binding(source).unwrap();
        assert_eq!(value, expected_value);
        assert_eq!(
            ctx.random().next_uniform(),
            ordinary.random().next_uniform(),
            "derivative evaluation changed the authored draw count"
        );
        let expected = if mode == StatisticalParamMode::Nominal {
            1.0 + 1e-8
        } else {
            let oracle = RandomState::new(7523);
            let first = oracle.next_standard_normal();
            let uniform = oracle.next_symmetric();
            let limit = if oracle.next_symmetric() > 0.0 {
                1.0
            } else {
                -1.0
            };
            let relative = oracle.next_standard_normal();
            let sigma = oracle.next_standard_normal();
            1e-8 + 1e-8 * first / 2.0 + uniform + limit + 1.0 + 2.0 * relative / 3.0
                - 3.0 * sigma / 4.0
        };
        assert!((direction.unwrap().unwrap().binary64().re - expected).abs() < 2e-14);
    }
}

#[test]
fn parameter_direction_bindings_refuse_only_the_values_that_consume_a_kink() {
    let mut ctx = ParamContext::new();
    ctx.set("P", 0.0);
    ctx.seed_parameter_direction("P", false);
    let (value, direction) = ctx.evaluate_parameter_binding("abs(p)").unwrap();
    let direction = direction.expect("a seeded coordinate reports a direction");
    assert_eq!(value, ComplexValue::from(0.0));
    assert!(direction.is_err(), "|p| has no derivative at zero");
    ctx.set_complex("CUSP", value);
    ctx.retain_parameter_direction("CUSP", false, Some(direction));
    for (source, expected) in [
        // A comparison away from its switching point, and a select-by-value
        // that takes the other argument, both absorb the dependency's tangent;
        // an unrelated dependency in the same expression keeps its own.
        ("(cusp>1)?2:3", Some(0.0)),
        ("max(cusp,5)+p", Some(1.0)),
        // The kink reaches the value, and the condition switches here.
        ("1+cusp", None),
        ("(cusp>0)?2:3", None),
    ] {
        let (_, direction) = ctx
            .evaluate_parameter_binding(source)
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        let direction = direction.expect("a seeded coordinate reports a direction");
        match expected {
            Some(expected) => assert_eq!(
                direction
                    .unwrap_or_else(|error| panic!("{source}: {error}"))
                    .binary64(),
                ComplexValue::from(expected),
                "{source}"
            ),
            None => assert!(direction.is_err(), "{source}"),
        }
    }
}

#[test]
fn parsed_parameter_directions_preserve_definition_order_and_namespaces() {
    use crate::netlist::NetlistParseOptions;
    use crate::netlist::parser::{
        ParameterOverride, parse_netlist_with_parameter_overrides_and_abort,
    };
    let source = "parameter directions\n.param p=0 q=2\n.func scale(x) {q*x}\n.param a={scale(p)}\n.param q=9 b={a+p}\n.param a=17 c={b+a*p}\n.end\n";
    for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
        let parsed = parse_netlist_with_parameter_overrides_and_abort(
            source,
            NetlistParseOptions {
                expression_dialect: dialect,
                ..Default::default()
            },
            &[ParameterOverride {
                name: "P".to_owned(),
                value: 0.0,
                global: false,
                direction: true,
                reach: false,
            }],
            &crate::abort_signal::NoAbort,
        )
        .unwrap();
        // Every reader of a redefined name sees its last definition, as in
        // ngspice-46 (a=b=c=17): b={a+p} reads a=17, c={b+a*p} reads b.
        for (name, value, direction) in [("A", 17.0, 0.0), ("B", 17.0, 1.0), ("C", 17.0, 18.0)] {
            assert_eq!(parsed.params.get(name), Some(value));
            assert_eq!(
                parsed.params.parameter_direction(name).unwrap().binary64(),
                direction.into(),
                "{dialect:?} {name}"
            );
        }
    }
    let source = "namespace directions\n.global_param p=0\n.param before={p+1}\n.param p=2\n.param after={p*3}\n.end\n";
    let parsed = parse_netlist_with_parameter_overrides_and_abort(
        source,
        NetlistParseOptions {
            expression_dialect: ExpressionDialect::Xyce,
            ..Default::default()
        },
        &[ParameterOverride {
            name: "P".to_owned(),
            value: 0.0,
            global: true,
            direction: true,
            reach: false,
        }],
        &crate::abort_signal::NoAbort,
    )
    .unwrap();
    assert_eq!(
        parsed
            .params
            .parameter_direction("BEFORE")
            .unwrap()
            .binary64(),
        1.0.into()
    );
    assert_eq!(parsed.params.get("AFTER"), Some(6.0));
    assert!(
        parsed
            .params
            .parameter_direction("AFTER")
            .unwrap()
            .is_zero()
    );
}

#[test]
fn prepared_scalar_directions_retain_weights_and_definition_time_functions() {
    use crate::expr::Derivative;
    for dialect in [ExpressionDialect::Ngspice, ExpressionDialect::Xyce] {
        let mut ctx = ParamContext::new();
        ctx.set_expression_dialect(dialect);
        ctx.define_function("SCALE", vec!["P".to_owned()], "1e200*P");
        let expression = parse_expression("IF(CHOOSE,1+1e-200*SCALE(SCALE(P)),Q)").unwrap();
        let mut prepared = PreparedExpression::compile(&expression, &ctx).unwrap();
        // Compiled functions must keep their definition-site version.
        ctx.define_function("SCALE", vec!["P".to_owned()], "0");
        for (choose, expected, direction) in
            [(1.0, 1.0, 2e200), (0.0, 7.0, -3.0), (1.0, 1.0, 2e200)]
        {
            let mut reads = Vec::new();
            let (value, actual) = prepared
                .evaluate_scalar_direction_with(&ctx, &mut |name| {
                    reads.push(name.to_owned());
                    Ok(Some(match name {
                        "CHOOSE" => (choose.into(), Derivative::from(9.0)),
                        "P" => (0.0.into(), 2.0.into()),
                        "Q" => (7.0.into(), (-3.0).into()),
                        _ => panic!("unexpected leaf {name}"),
                    }))
                })
                .unwrap();
            assert_eq!(value, expected);
            assert!((actual.binary64() / direction - 1.0).abs() < 2e-15);
            assert_eq!(reads, ["CHOOSE", if choose != 0.0 { "P" } else { "Q" }]);
        }
        // Reusing scratch for ordinary complex evaluation remains independent
        // of directional evaluation, including the frozen function program.
        let value = prepared
            .evaluate_with(&ctx, &mut |name| {
                Ok(Some(match name {
                    "CHOOSE" => 0.0.into(),
                    "Q" => ComplexValue::new(2.0, 3.0),
                    _ => panic!("unselected leaf {name}"),
                }))
            })
            .unwrap();
        assert_eq!(value, ComplexValue::new(2.0, 3.0));
    }
}

#[test]
fn prepared_nested_user_function_scopes_are_reusable() {
    let mut ctx = ParamContext::new();
    ctx.set("BASE", 4.0);
    ctx.define_function(
        "INNER",
        vec!["TAKE".to_string(), "VALUE".to_string()],
        "IF(TAKE,VALUE+BASE,0)",
    );
    ctx.define_function(
        "OUTER",
        vec!["ARG".to_string()],
        "INNER(ARG>0,ARG*2)+INNER(ARG<0,-ARG)",
    );
    let expression = parse_expression("OUTER(INPUT)").unwrap();
    let mut prepared = PreparedExpression::compile(&expression, &ctx).unwrap();

    for input in [3.0, -5.0, 0.0, 8.0, -2.0] {
        ctx.set("INPUT", input);
        let expected = evaluate_complex_raw(&expression, &ctx).unwrap();
        let actual = prepared.evaluate_with(&ctx, &mut |_| Ok(None)).unwrap();
        assert_eq!(actual, expected);
    }
}

#[test]
fn xyce_special_character_function_names_evaluate() {
    let mut ctx = ParamContext::new();
    for name in ["#func", "@func", "`func", "$func"] {
        ctx.define_function(name, vec!["X".to_string()], "X+4");
        assert_eq!(eval_with(&ctx, &format!("{name}(1)")), 5.0);
    }

    ctx.set("A", 0.0);
    ctx.set("B", 2.0);
    ctx.define_function("C", vec!["X".to_string()], "X+3");
    assert_eq!(eval_with(&ctx, "A ? 1 : 2"), 2.0);
    assert_eq!(eval_with(&ctx, "A?B:C(1)"), 4.0);
}

#[test]
fn parameter_expression_pow_pwr_and_pwrs_keep_distinct_spice_sign_semantics() {
    let ctx = ParamContext::new();
    assert_eq!(eval_with(&ctx, "pow(-2,2)"), 4.0);
    assert_eq!(eval_with(&ctx, "pow(-2,3)"), -8.0);
    assert_eq!(eval_with(&ctx, "pwr(-2,3)"), 8.0);
    assert_eq!(eval_with(&ctx, "pwrs(-2,3)"), -8.0);

    let mut xyce = ParamContext::new();
    xyce.set_expression_dialect(ExpressionDialect::Xyce);
    xyce.set("BASE", -2.0);
    xyce.set("EXPONENT", 3.0);
    for expression in ["pwr(-2,3)", "pwr(BASE,EXPONENT)", "pow(BASE,EXPONENT)"] {
        assert!((eval_with(&xyce, expression) + 8.0).abs() < 1.0e-12);
    }

    let base = num_complex::Complex64::new(-2.0, 0.5);
    let exponent = num_complex::Complex64::new(1.5, -0.25);
    xyce.set_complex("COMPLEX_BASE", ComplexValue::new(base.re, base.im));
    xyce.set_complex(
        "COMPLEX_EXPONENT",
        ComplexValue::new(exponent.re, exponent.im),
    );
    let actual = eval_expression_complex("pwrs(COMPLEX_BASE,COMPLEX_EXPONENT)", &xyce)
        .expect("Xyce runtime complex PWRS evaluates");
    let expected = -(-base).powc(exponent);
    assert!((actual.re - expected.re).abs() < 1.0e-12);
    assert!((actual.im - expected.im).abs() < 1.0e-12);
}

#[test]
fn xyce_literal_aliases_and_sign_functions_follow_parser_semantics() {
    let mut ctx = ParamContext::new();
    ctx.set_expression_dialect(ExpressionDialect::Xyce);
    assert_eq!(eval_with(&ctx, "arctan(1)"), eval_with(&ctx, "atan(1)"));
    assert_eq!(eval_with(&ctx, "sgn(0)"), 0.0);
    assert_eq!(eval_with(&ctx, "sgn(-0.0)"), 0.0);
    assert_eq!(eval_with(&ctx, "sign(3,-2)"), -3.0);
    assert_eq!(eval_with(&ctx, "sign(3,0)"), 0.0);

    ctx.set("ARG", 1.0);
    ctx.set("MAGNITUDE", 3.0);
    ctx.set("POLARITY", -2.0);
    assert_eq!(eval_with(&ctx, "arctan(ARG)"), eval_with(&ctx, "atan(ARG)"));
    assert_eq!(eval_with(&ctx, "sign(MAGNITUDE,POLARITY)"), -3.0);

    for (name, value, expected) in [
        ("POSITIVE_COMPLEX", ComplexValue::new(1.0, 4.0), 1.0),
        ("NEGATIVE_COMPLEX", ComplexValue::new(-1.0, 4.0), -1.0),
        ("ZERO_REAL_COMPLEX", ComplexValue::new(0.0, 4.0), 0.0),
    ] {
        ctx.set_complex(name, value);
        assert_eq!(eval_with(&ctx, &format!("sgn({name})")), expected);
    }
}

#[test]
fn behavioral_preparation_expands_functions_without_substituting_probe_names() {
    let mut ctx = ParamContext::new();
    ctx.set("scale", 2.0);
    ctx.set("node", 9.0);
    ctx.set("vsense", 7.0);
    ctx.define_function("gain", vec!["x".to_string(), "y".to_string()], "scale*x*y");

    let prepared = prepare_behavioral_expression("gain(V(node), I(vsense))", &ctx)
        .expect("behavioral expression prepares");

    assert_eq!(prepared, "(2*V(node)*I(vsense))");
}

#[test]
fn a_function_formal_read_as_a_probe_operand_binds_to_the_node_the_call_names() {
    let mut ctx = ParamContext::new();
    ctx.set("p", 3.0);
    ctx.define_function("fv", vec!["x".to_string()], "v(x)*2");
    ctx.define_function("fd", vec!["x".to_string(), "y".to_string()], "v(x,y)*3");
    ctx.define_function("fi", vec!["d".to_string()], "i(d)*1000");
    ctx.define_function("fn", vec!["x".to_string()], "fv(x)+1");
    ctx.define_function("fk", vec!["x".to_string(), "k".to_string()], "v(x)*k");

    for (call, expected) in [
        ("fv(n1)", "(V(n1)*2)"),
        ("fd(n1,n2)", "(V(n1,n2)*3)"),
        ("fi(V2)", "(I(V2)*1000)"),
        ("fn(n1)", "((V(n1)*2)+1)"),
        ("fk(n1,4)", "(V(n1)*4)"),
        // A numeric node name, and a parameter's value naming one, as LTspice.
        ("fv(3)", "(V(3)*2)"),
        ("fv(p)", "(V(3)*2)"),
        // A node that shares the formal's spelling is not read in its place.
        ("fv(x2)", "(V(x2)*2)"),
    ] {
        let prepared = prepare_behavioral_expression(call, &ctx)
            .unwrap_or_else(|error| panic!("{call} prepares: {error}"));
        assert_eq!(
            prepared.to_ascii_uppercase(),
            expected.to_ascii_uppercase(),
            "{call}"
        );
    }

    for call in ["fv(1+2)", "fv(2.5)", "fv(v(n1))"] {
        let error = prepare_behavioral_expression(call, &ctx).expect_err(call);
        assert!(
            error.contains("reads its argument 'x' as a node or device name")
                && error.contains("which names neither"),
            "{call}: {error}"
        );
    }
}

/// ngspice and Xyce read a formal inside `v()` or `i()` as the node or
/// device literally named after it; the formal is still substituted
/// everywhere else in the body, and an argument that names no node is no
/// longer read as one.
#[test]
fn a_function_formal_read_as_a_probe_operand_is_literal_where_the_deck_says_so() {
    let mut ctx = ParamContext::new();
    ctx.set_function_probe_operands(FunctionProbeOperands::Literal);
    ctx.define_function("fv", vec!["x".to_string()], "v(x)*2");
    ctx.define_function("fd", vec!["x".to_string(), "y".to_string()], "v(x,y)*3");
    ctx.define_function("fi", vec!["d".to_string()], "i(d)*1000");
    ctx.define_function("fp", vec!["p".to_string()], "v(p)+p");

    for (call, expected) in [
        ("fv(n1)", "(V(x)*2)"),
        ("fd(n1,n2)", "(V(x,y)*3)"),
        ("fi(V2)", "(I(d)*1000)"),
        ("fp(17)", "(V(p)+17)"),
        ("fv(1+2)", "(V(x)*2)"),
    ] {
        let prepared = prepare_behavioral_expression(call, &ctx)
            .unwrap_or_else(|error| panic!("{call} prepares: {error}"));
        assert_eq!(
            prepared.to_ascii_uppercase(),
            expected.to_ascii_uppercase(),
            "{call}"
        );
    }
}

#[test]
fn a_deck_s_simulator_decides_how_a_function_s_probe_operands_read() {
    use crate::config::SpiceDialect;
    use crate::netlist::SourceSimulator;
    use FunctionProbeOperands::{Bound, Literal};
    for (dialect, expression, source, reading) in [
        (
            SpiceDialect::BestAvailable,
            ExpressionDialect::Ngspice,
            None,
            Bound,
        ),
        (
            SpiceDialect::Ngspice,
            ExpressionDialect::Ngspice,
            None,
            Literal,
        ),
        (
            SpiceDialect::Xyce,
            ExpressionDialect::Ngspice,
            None,
            Literal,
        ),
        (SpiceDialect::Xyce, ExpressionDialect::Xyce, None, Literal),
        (
            SpiceDialect::BestAvailable,
            ExpressionDialect::Xyce,
            None,
            Literal,
        ),
        // The program a deck came from outranks the dialect.
        (
            SpiceDialect::Ngspice,
            ExpressionDialect::Ngspice,
            Some(SourceSimulator::Ltspice),
            Bound,
        ),
        // QSPICE's reading is not established; its decks read as the default.
        (
            SpiceDialect::BestAvailable,
            ExpressionDialect::Ngspice,
            Some(SourceSimulator::Qspice),
            Bound,
        ),
    ] {
        assert_eq!(
            FunctionProbeOperands::for_deck(dialect, expression, source),
            reading,
            "{dialect:?} {expression:?} {source:?}"
        );
    }
}

#[test]
fn operator_grammar_is_part_of_the_parse_memo_and_matches_xyce_710() {
    let _memo = ParseMemo::enter();
    let plain = ParamContext::new();
    let mut xyce = ParamContext::new();
    xyce.set_expression_dialect(ExpressionDialect::Xyce);
    assert_eq!(eval_with(&plain, "3^2"), 9.0);
    // XyceNF 7.10, .PARAM p={...} and B out 0 V={...} agree on all cases.
    for (input, expected) in [
        ("3^2", 0.0),
        ("-1^1", 1.0),
        ("-1^0", 0.0),
        ("1e-25^0", 1.0),
        ("0^0", 0.0),
        ("1+2^1", 0.0),
        ("1^2+1", 0.0),
        ("1^0==0", 0.0),
        ("1|0^1", 1.0),
        ("1|1&0", 0.0),
        ("2**3**2", 512.0),
        ("-3**2", -9.0),
        ("2**-3**2", 1.0 / 512.0),
    ] {
        let value = eval_expression_complex_with_abort(input, &xyce, &crate::abort_signal::NoAbort)
            .unwrap();
        assert_eq!(value, ComplexValue::from(expected), "{input}");
        assert_eq!(eval_with(&xyce, input), expected, "{input}");
    }
    assert_eq!(eval_with(&plain, "3^2"), 9.0);
    assert_eq!(eval_with(&plain, "2**3**2"), 64.0);
    assert_eq!(eval_with(&plain, "1|1&0"), 1.0);
}

fn check_behavioral_value_and_slope(
    input: &str,
    params: &ParamContext,
    cases: &[(Value, Value, Value)],
) {
    use crate::expr::behavioral_derivative::{
        BehavioralDerivativeContext, DerivativeTarget, eval_behavioral_expr_with_derivative,
    };
    let flattened = prepare_behavioral_expression_preserving_spelling_with_abort(
        input,
        params,
        &crate::abort_signal::NoAbort,
    )
    .unwrap();
    // Flattening and circuit construction may both process a source.
    let prepared = prepare_behavioral_expression(&flattened, params).unwrap();
    assert!(!prepared.contains('^'), "{prepared}");
    let ast = crate::expr::parse_expression_strict(&prepared).unwrap();
    let program = crate::expr::compile(&ast);
    assert_eq!(program.node_map.len(), 1, "{prepared}");
    let mut vm = crate::expr::Vm::new();
    for &(v, expected, slope) in cases {
        let values = [v];
        let mut point = crate::expr::Context::dc(&values, &[]);
        point.expression_dialect = params.expression_dialect();
        let actual = vm.execute(&program, &point);
        assert_eq!(actual, expected, "V(in)={v}, {prepared}");
        let (value, derivative) = eval_behavioral_expr_with_derivative(
            &ast,
            &BehavioralDerivativeContext {
                program: &program,
                node_values: &values,
                branch_values: &[],
                time: 0.0,
                frequency: 0.0,
                temperature: 27.0,
                gmin: 0.0,
                expression_dialect: params.expression_dialect(),
                logarithm_domain: point.logarithm_domain(),
                target: DerivativeTarget::Node(0),
            },
        )
        .unwrap();
        assert_eq!(
            (value, derivative.binary64()),
            (expected, slope),
            "{prepared}"
        );
    }
}

#[test]
fn ngspice_46_keeps_different_pwr_signs_in_parameters_and_b_sources() {
    let deck = crate::netlist::Netlist::parse_with_options(
        "ngspice PWR\n.param p={pwr(-2,2)}\nVin in 0 -2\n\
         B1 out 0 V={pwr(-2,2)}\n.op\n.end\n",
        crate::netlist::NetlistParseOptions {
            spice_dialect: Some(crate::config::SpiceDialect::Ngspice),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(deck.params.get("p"), Some(4.0));
    let crate::netlist::ElementKind::BehavioralVoltage { expression, .. } = &deck.elements[1].kind
    else {
        panic!("expected a B source");
    };
    let prepared = prepare_behavioral_expression(expression, &deck.params).unwrap();
    let ast = crate::expr::parse_expression_strict(&prepared).unwrap();
    let program = crate::expr::compile(&ast);
    let mut point = crate::expr::Context::dc(&[], &[]);
    point.expression_dialect = deck.params.expression_dialect();
    assert_eq!(crate::expr::Vm::new().execute(&program, &point), -4.0);
    check_behavioral_value_and_slope("pwr(V(in),2)", &deck.params, &[(-2.0, -4.0, 4.0)]);
}

#[test]
fn xyce_caret_and_power_agree_in_parameter_function_and_behavioral_programs() {
    let deck = crate::netlist::Netlist::parse_with_options(
        "Xyce operators\n.func f(x) {x^1}\n.param p={f(3)} k={2**3**2}\n\
         Vin in 0 3\nB1 out 0 V={f(V(in))+V(in)**2}\n.op\n.end\n",
        crate::netlist::NetlistParseOptions {
            expression_dialect: ExpressionDialect::Xyce,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(deck.params.get("p"), Some(0.0));
    assert_eq!(deck.params.get("k"), Some(512.0));
    let crate::netlist::ElementKind::BehavioralVoltage { expression, .. } = &deck.elements[1].kind
    else {
        panic!("expected a B source");
    };
    check_behavioral_value_and_slope(
        expression,
        &deck.params,
        &[(-3.0, 10.0, -6.0), (0.25, 0.0625, 0.5), (3.0, 9.0, 6.0)],
    );
    check_behavioral_value_and_slope(
        "V(in)^0",
        &deck.params,
        &[(-3.0, 0.0, 0.0), (0.0, 0.0, 0.0), (0.25, 1.0, 0.0)],
    );
}

#[test]
fn unary_boolean_operators_follow_the_source_threshold_and_precedence() {
    // XyceNF 7.10 and LTspice 26.1.1 agree between .PARAM and B
    // in each simulator, including the mixed-operator cases below.
    let mut xyce = ParamContext::new();
    xyce.set_expression_dialect(ExpressionDialect::Xyce);
    for (text, expected) in [
        ("~0", 1.0),
        ("~-1", 0.0),
        ("~1e-25", 0.0),
        ("~0+1", 0.0),
        ("~(-1)^0", 1.0),
        ("~0&0", 0.0),
        ("~~1", 1.0),
    ] {
        assert_eq!(eval_with(&xyce, text), expected, "{text}");
    }
    check_behavioral_value_and_slope("~V(in)", &xyce, &[(0.0, 1.0, 0.0), (1e-25, 0.0, 0.0)]);
    let mut lt = ParamContext::new();
    lt.set_ltspice_operators(true);
    for spelling in ["!", "~"] {
        for (body, expected) in [("0.25", 1.0), ("0.5", 0.0), ("0+1", 2.0), ("0.25**0", 1.0)] {
            let text = format!("{spelling}{body}");
            assert_eq!(eval_with(&lt, &text), expected, "{text}");
        }
        check_behavioral_value_and_slope(
            &format!("{spelling}V(in)"),
            &lt,
            &[(0.25, 1.0, 0.0), (0.5, 0.0, 0.0)],
        );
    }
}

#[test]
fn qspice64_power_precedence_and_magnitude_match_parameters_and_b_sources() {
    use crate::netlist::{Netlist, NetlistParseOptions, SpiceInputProfile};

    let _memo = ParseMemo::enter();
    let deck = "QSPICE64 Oct 27 2026\n\
        .param ev={pwr(-2,2)} od={pwr(-2,3)} fr={pwr(-2,0.5)}\n\
        .param np={-3**2} nc={-3^2} za={2**3**2} zc={2^3^2}\n\
        .param nn={2**-3**2} mm={2^-3^2} aa={(-3)**3} bb={(-3)^3}\n\
        Vx in 0 3\nB1 out 0 V={-V(in)**2}\n\
        .options rspice_dialect=qspice\n.op\n.end\n";
    for parsed in [
        Netlist::parse(deck).unwrap(),
        Netlist::parse_with_options(
            &deck.replace(".options rspice_dialect=qspice", ""),
            NetlistParseOptions {
                spice_profile: Some(SpiceInputProfile::Qspice),
                ..Default::default()
            },
        )
        .unwrap(),
    ] {
        let params = &parsed.params;
        for (name, expected) in [
            ("ev", 4.0),
            ("od", 8.0),
            ("fr", 2f64.sqrt()),
            ("np", 9.0),
            ("nc", 9.0),
            ("za", 512.0),
            ("zc", 512.0),
            ("nn", 512.0),
            ("mm", 512.0),
            ("aa", -27.0),
            ("bb", -27.0),
        ] {
            assert_eq!(params.get(name), Some(expected), "{name}");
        }
        for operator in ["**", "^"] {
            check_behavioral_value_and_slope(
                &format!("-V(in){operator}2"),
                params,
                &[(3.0, 9.0, 6.0), (-3.0, 9.0, -6.0)],
            );
            check_behavioral_value_and_slope(
                &format!("V(in){operator}3{operator}2"),
                params,
                &[(2.0, 512.0, 2304.0)],
            );
        }
        check_behavioral_value_and_slope("pwr(V(in),2)", params, &[(-2.0, 4.0, -4.0)]);
        check_behavioral_value_and_slope("pwr(V(in),3)", params, &[(-3.0, 27.0, -27.0)]);
        check_behavioral_value_and_slope("pwr(V(in),0.5)", params, &[(-4.0, 2.0, -0.25)]);
        check_behavioral_value_and_slope("pwr(-V(in),3)", params, &[(3.0, 27.0, 27.0)]);
    }
    // Sharing the expression memo must never leak this reading into another
    // profile or into a deck that only supplied omitted source defaults.
    for profile in ["rspice", "ngspice", "xyce"] {
        let source = format!(
            "title\n.options rspice_dialect={profile} rspice_source=qspice\n.param np={{-3**2}}\n.end\n"
        );
        let parsed = Netlist::parse(&source).unwrap();
        assert_eq!(parsed.params.get("np"), Some(-9.0), "{profile}");
    }
}

#[test]
fn ltspice_2611_pwr_uses_magnitude_in_parameters_and_b_sources() {
    let mut params = ParamContext::new();
    params.set_ltspice_operators(true);
    assert_eq!(eval_with(&params, "pwr(-2,2)"), 4.0);
    assert_eq!(eval_with(&params, "pwr(-2,3)"), 8.0);
    check_behavioral_value_and_slope("pwr(V(in),2)", &params, &[(-2.0, 4.0, -4.0)]);
    check_behavioral_value_and_slope("pwr(V(in),3)", &params, &[(-2.0, 8.0, -12.0)]);
    check_behavioral_value_and_slope("pwr(V(in),0.5)", &params, &[(-4.0, 2.0, -0.25)]);
    params.define_function("pwr", vec!["x".into(), "y".into()], "x+y");
    check_behavioral_value_and_slope("pwr(V(in),2)", &params, &[(-2.0, 0.0, 1.0)]);
}

#[test]
fn ltspice_2611_parameters_and_b_sources_share_boolean_and_power_precedence() {
    let _memo = ParseMemo::enter();
    let mut ctx = ParamContext::new();
    ctx.set_ltspice_operators(true);
    for (text, expected) in [
        ("3^2", 0.0),
        ("0.5^0", 1.0),
        ("0.4999^0", 0.0),
        ("1|0^1", 0.0),
        ("0&1^1", 1.0),
        ("0.25&1", 0.0),
        ("0.5|0", 1.0),
        ("2**3**2", 512.0),
        ("-3**2", 9.0),
        ("2**-3**2", 512.0),
    ] {
        assert_eq!(eval_with(&ctx, text), expected, "{text}");
    }
    check_behavioral_value_and_slope(
        "V(in)^0",
        &ctx,
        &[(-3.0, 0.0, 0.0), (0.4999, 0.0, 0.0), (0.5, 1.0, 0.0)],
    );
    check_behavioral_value_and_slope("-V(in)**2", &ctx, &[(3.0, 9.0, 6.0)]);
    ctx.set_ltspice_operators(false);
    assert_eq!(eval_with(&ctx, "3^2"), 9.0);
    ctx.set_expression_dialect(ExpressionDialect::Xyce);
    assert_eq!(eval_with(&ctx, "0.4999^0"), 1.0);
}

#[test]
fn qspice_soft_limits_bind_to_the_defining_profile_and_keep_their_slopes() {
    use crate::netlist::Netlist;
    let mut q = Netlist::parse("Q limits\n.options rspice_dialect=qspice\n.end")
        .unwrap()
        .params;
    let mut native = ParamContext::new();
    // QSPICE64 operating points and small-signal gains, including the knee.
    let up = [
        (-1., -1., 1.),
        (-0.5, -0.5, 1.),
        (0.5, 0., 0.25),
        (2.5, 0.25, 0.0625),
    ];
    check_behavioral_value_and_slope("uplim(V(in),0.5,1)", &q, &up);
    check_behavioral_value_and_slope(
        "dnlim(V(in),0.5,1)",
        &q,
        &up.map(|(x, y, d)| (1. - x, 1. - y, d)),
    );
    check_behavioral_value_and_slope(
        "uplim(1,0.5,V(in))",
        &q,
        &[(0., 0.5, 0.), (0.25, 0.4375, -0.375)],
    );
    q.define_function("bend", vec!["x".into()], "uplim(x,0.5,1)");
    native.import_function(q.get_function("bend").unwrap().clone());
    check_behavioral_value_and_slope("bend(V(in))", &native, &up);
    native.define_function("other", vec!["x".into()], "dnlim(x,0.5,1)");
    q.import_function(native.get_function("other").unwrap().clone());
    let at_limit = (-1_f64).exp();
    check_behavioral_value_and_slope("other(V(in))", &q, &[(0.5, 0.5 + at_limit, at_limit)]);
    q.define_function("uplim", vec!["x".into(), "p".into(), "z".into()], "2*x");
    check_behavioral_value_and_slope("uplim(V(in),0.5,1)", &q, &[(2., 4., 2.)]);
}

#[test]
fn function_operators_and_logarithm_belong_to_the_definition_source() {
    let mut library = ParamContext::new();
    library.set_expression_dialect(ExpressionDialect::Xyce);
    library.define_function("from_xyce", vec!["x".into()], "log(x)+(x^1)");
    library.define_function("imaginary", vec!["x".into()], "log(x)+2j");
    let mut root = ParamContext::new();
    root.define_function("from_native", vec!["x".into()], "log(x)+x^2");
    library.import_function(root.get_function("from_native").unwrap().clone());
    for function in library.all_functions() {
        root.import_function(function);
    }
    assert_eq!(eval_with(&root, "from_xyce(10^2)"), 2.0);
    assert_eq!(eval_with(&library, "from_native(1^0)"), 1.0);
    assert_eq!(
        eval_expression_complex("imaginary(100)", &root).unwrap(),
        ComplexValue::new(2.0, 2.0)
    );
    check_behavioral_value_and_slope(
        "from_xyce(V(in))",
        &root,
        &[(100.0, 2.0, 1.0 / (100.0 * std::f64::consts::LN_10))],
    );
}

#[test]
fn xyce_i0_user_function_is_not_a_current_probe_accessor() {
    let options = crate::netlist::NetlistParseOptions {
        expression_dialect: ExpressionDialect::Xyce,
        ..crate::netlist::NetlistParseOptions::default()
    };
    let netlist = crate::netlist::Netlist::parse_with_options(
        "Xyce I0 user function\n\
         .FUNC I0(x,y) {y}\n\
         .FUNC diff(x,y) {x-y}\n\
         .FUNC f(x,y,z) {diff(y,z)-4+I0(z,x)**2}\n\
         VX x 0 1\n\
         VY y 0 2\n\
         VZ z 0 3\n\
         BF f 0 V={f(V(x),V(y),V(z))}\n\
         .OP\n\
         .END\n",
        options,
    )
    .expect("Xyce I0 function deck parses");

    let i0 = netlist
        .params
        .get_function("I0")
        .expect("I0 remains a user-defined function");
    assert_eq!(i0.args, ["X", "Y"]);
    assert_eq!(i0.body, "y");

    let expression = netlist
        .elements
        .iter()
        .find_map(|element| match &element.kind {
            crate::netlist::ElementKind::BehavioralVoltage { expression, .. }
                if element.name.eq_ignore_ascii_case("BF") =>
            {
                Some(expression.as_str())
            }
            _ => None,
        })
        .expect("behavioral voltage source parsed");
    let prepared = prepare_behavioral_expression(expression, &netlist.params)
        .expect("I0 user-function call expands");
    let ast = crate::expr::parse_expression_strict(&prepared)
        .unwrap_or_else(|error| panic!("prepared expression `{prepared}` parses: {error}"));
    let program = crate::expr::compile(&ast);
    assert!(
        program.branch_map.is_empty(),
        "I0 must not compile as an I(...) current-probe accessor: {prepared}"
    );

    let mut voltages = vec![0.0; program.node_map.len()];
    for (node, value) in [("x", 1.0), ("y", 2.0), ("z", 3.0)] {
        let index = *program
            .node_map
            .get(node)
            .unwrap_or_else(|| panic!("prepared expression lost V({node}): {prepared}"));
        voltages[index] = value;
    }
    let mut vm = crate::expr::Vm::new();
    assert_eq!(
        vm.execute(&program, &crate::expr::Context::dc(&voltages, &[])),
        -4.0
    );
}

#[test]
fn behavioral_preparation_handles_deep_acyclic_function_graphs_without_recursion() {
    let mut ctx = ParamContext::new();
    ctx.set("B", 1.0);
    ctx.define_function("F0", vec!["X".to_string()], "X+B");
    for index in 1..1000 {
        ctx.define_function(
            &format!("F{index}"),
            vec!["X".to_string()],
            &format!("F{}(X)+B", index - 1),
        );
    }

    let prepared = prepare_behavioral_expression("F999(0.5)", &ctx)
        .expect("one thousand acyclic function layers expand");

    assert_eq!(
        prepared.parse::<Value>().expect("constant folded result"),
        1000.5
    );
}

#[test]
fn behavioral_preparation_still_rejects_recursive_functions() {
    let mut ctx = ParamContext::new();
    ctx.define_function("LOOP", vec!["X".to_string()], "LOOP(X)");

    let error = prepare_behavioral_expression("LOOP(1)", &ctx)
        .expect_err("recursive function must be rejected");

    assert!(error.contains("recursive .FUNC expansion"), "{error}");
}

#[test]
fn behavioral_preparation_treats_xyce_function_names_as_identifiers() {
    let mut ctx = ParamContext::new();
    ctx.define_function("#V", vec!["X".to_string()], "X+2");
    ctx.define_function("@I", vec!["X".to_string()], "X+3");

    let prepared = prepare_behavioral_expression("#V(1)+@I(2)", &ctx)
        .expect("special-character function expression prepares");

    assert_eq!(prepared, "(1+2+(2+3))");
}

#[test]
fn behavioral_preparation_expands_unknown_function_arguments() {
    let mut ctx = ParamContext::new();
    ctx.set("V1", 1.1);
    ctx.set("V2", 2.0);
    ctx.set("TD", 0.5e-12);
    ctx.set("TR", 0.3e-12);
    ctx.set("TF", 0.4e-12);
    ctx.set("PW", 10.0e-12);

    let prepared = prepare_behavioral_expression("spice_pulse(v1,v2,td,tr,tf,pw)", &ctx)
        .expect("behavioral expression prepares");

    assert_eq!(
        prepared,
        "SPICE_PULSE(1.1,2,0.0000000000005,0.0000000000003,0.0000000000004,0.00000000001)"
    );
}

#[test]
fn behavioral_preparation_preserves_file_literals_and_expands_numeric_arguments() {
    let mut ctx = ParamContext::new();
    ctx.set("NUMSAMPLES", 100.0);
    ctx.set("LOGSCALE", 1.0);

    let prepared = prepare_behavioral_expression(
        r#"spline("big Pulse.dat", numSamples, logScale)+table("other.dat", numSamples)"#,
        &ctx,
    )
    .expect("file-backed lookup expression prepares");

    assert_eq!(
        prepared,
        r#"(SPLINE("big Pulse.dat",100,1)+TABLE("other.dat",100))"#
    );
}

#[test]
fn behavioral_preparation_preserves_digit_leading_probe_nodes() {
    let ctx = ParamContext::new();

    let prepared =
        prepare_behavioral_expression("V(2a)+V(1)", &ctx).expect("behavioral expression prepares");

    assert_eq!(prepared, "(V(2a)+V(1))");
    assert!(!prepared.contains("0.000000000000000002"));
}

#[test]
fn behavioral_preparation_expands_xyce_ordered_poly_expression() {
    let ctx = ParamContext::new();

    let prepared = prepare_behavioral_expression("POLY(1) V(2) 3 2 1", &ctx)
        .expect("POLY expression prepares");

    assert!(!prepared.to_ascii_uppercase().contains("POLY"));
    assert!(prepared.contains("V(2)"));
    assert!(prepared.contains("3"));
    assert!(prepared.contains("2"));
}

#[test]
fn behavioral_preparation_evaluates_xyce_ordered_poly1_coefficients_by_degree() {
    let mut ctx = ParamContext::new();
    for (name, value) in [
        ("C0", 3.0),
        ("C1", 2.0),
        ("C2", 1.0),
        ("C3", 3.0),
        ("C4", 4.0),
    ] {
        ctx.set(name, value);
    }
    ctx.define_function(
        "polyVersion",
        vec!["X1".to_string()],
        "POLY(1) X1 C0 C1 C2 C3 C4",
    );

    for (input, expected) in [(-2.0, 43.0), (-1.5, 12.375), (-1.0, 3.0), (2.0, 99.0)] {
        let expression = format!("polyVersion({input})");
        let prepared =
            prepare_behavioral_expression(&expression, &ctx).expect("POLY function prepares");
        let actual = eval_expression(&prepared, &ParamContext::new())
            .unwrap_or_else(|err| panic!("prepared POLY expression `{prepared}` evaluates: {err}"));
        assert!(
            (actual - expected).abs() < 1.0e-12,
            "POLY(1) at {input} prepared as `{prepared}` produced {actual}, expected {expected}"
        );
    }
}

#[test]
fn behavioral_preparation_compiles_xyce_ordered_poly1_with_voltage_probe_argument() {
    let mut ctx = ParamContext::new();
    for (name, value) in [
        ("C0", 3.0),
        ("C1", 2.0),
        ("C2", 1.0),
        ("C3", 3.0),
        ("C4", 4.0),
    ] {
        ctx.set(name, value);
    }
    ctx.define_function(
        "polyVersion",
        vec!["X1".to_string()],
        "POLY(1) X1 C0 C1 C2 C3 C4",
    );

    let prepared = prepare_behavioral_expression("3.0*(polyVersion(V(2)))", &ctx)
        .expect("POLY function with voltage probe prepares");
    let ast = crate::expr::parse_expression_strict(&prepared)
        .unwrap_or_else(|err| panic!("prepared expression `{prepared}` parses: {err}"));
    let program = crate::expr::compile(&ast);
    let node_index = *program
        .node_map
        .get("2")
        .expect("compiled expression references V(2)");
    let mut vm = crate::expr::Vm::new();

    for (input, expected) in [(-2.0, 129.0), (-1.5, 37.125), (-1.0, 9.0), (2.0, 297.0)] {
        let mut voltages = vec![0.0; program.node_map.len()];
        voltages[node_index] = input;
        let actual = vm.execute(&program, &crate::expr::Context::dc(&voltages, &[]));
        assert!(
            (actual - expected).abs() < 1.0e-12,
            "prepared expression `{prepared}` at V(2)={input} produced {actual}, expected {expected}"
        );
    }
}

#[test]
fn parsed_xyce_poly1_function_body_prepares_with_voltage_probe_argument() {
    let deck = r#"
.param C0=3.0
.param C1=2.0
.param C2=1.0
.param C3=3.0
.param C4=4.0
.func polyVersion(x1) {POLY(1) x1 C0 C1 C2 C3 C4}
B 3 0 V ={3.0*(polyVersion(V(2)))}
.op
.end
"#;
    let netlist = crate::netlist::Netlist::parse(deck).expect("deck parses");
    let expression = netlist
        .elements
        .iter()
        .find_map(|element| match &element.kind {
            crate::netlist::ElementKind::BehavioralVoltage { expression, .. } => {
                Some(expression.as_str())
            }
            _ => None,
        })
        .expect("behavioral voltage source parsed");
    let prepared = prepare_behavioral_expression(expression, &netlist.params)
        .expect("parsed POLY function with voltage probe prepares");
    let ast = crate::expr::parse_expression_strict(&prepared)
        .unwrap_or_else(|err| panic!("prepared expression `{prepared}` parses: {err}"));
    let program = crate::expr::compile(&ast);
    let node_index = *program
        .node_map
        .get("2")
        .expect("compiled expression references V(2)");
    let mut voltages = vec![0.0; program.node_map.len()];
    voltages[node_index] = -2.0;
    let mut vm = crate::expr::Vm::new();
    let actual = vm.execute(&program, &crate::expr::Context::dc(&voltages, &[]));

    assert!(
        (actual - 129.0).abs() < 1.0e-12,
        "parsed expression `{expression}` prepared as `{prepared}` produced {actual}"
    );
}

#[test]
fn behavioral_preparation_expands_xyce_ordered_poly_function_body() {
    let mut ctx = ParamContext::new();
    for (name, value) in [
        ("C0", 0.1),
        ("C1", 0.2),
        ("C2", 0.3),
        ("C11", 0.4),
        ("C12", 0.5),
        ("C21", 0.6),
        ("C22", 0.7),
        ("C111", 0.8),
        ("C112", 0.9),
        ("C121", 0.10),
        ("C122", 0.11),
        ("C211", 0.12),
        ("C212", 0.13),
        ("C221", 0.14),
        ("C222", 0.15),
    ] {
        ctx.set(name, value);
    }
    ctx.define_function(
        "polyVersion",
        vec!["X1".to_string(), "X2".to_string()],
        "POLY(2) X1 X2 C0 C1 C2 C11 C12 C21 C22 C111 C112 C121 C122 C211 C212 C221 C222",
    );

    let prepared = prepare_behavioral_expression("polyVersion(V(2), V(1))", &ctx)
        .expect("POLY function prepares");

    assert!(!prepared.to_ascii_uppercase().contains("POLY"));
    assert!(prepared.contains("V(2)"));
    assert!(prepared.contains("V(1)"));
    assert!(prepared.contains("0.8"));
    assert!(prepared.contains("0.15"));
}

#[test]
fn behavioral_preparation_preserves_digit_leading_probe_nodes_through_function_args() {
    let mut ctx = ParamContext::new();
    ctx.set("C0", 0.1);
    ctx.set("C1", 0.2);
    ctx.set("C2", 0.3);
    ctx.define_function(
        "exprVersion",
        vec!["X1".to_string(), "X2".to_string()],
        "C0 + C1*X1 + C2*X2",
    );

    let prepared = prepare_behavioral_expression("exprVersion(V(2a),V(1))", &ctx)
        .expect("function call expression prepares");

    assert!(prepared.contains("V(2a)"));
    assert!(prepared.contains("V(1)"));
    assert!(!prepared.contains("0.000000000000000002"));
}

//=============================================================================
// RandomState: determinism and distribution
//=============================================================================

#[test]
fn random_stream_is_deterministic_per_seed() {
    let a = RandomState::new(42);
    let b = RandomState::new(42);
    let first: Vec<Value> = (0..64).map(|_| a.next_uniform()).collect();
    let second: Vec<Value> = (0..64).map(|_| b.next_uniform()).collect();
    assert_eq!(first, second, "same seed must reproduce the same sequence");

    let c = RandomState::new(43);
    let third: Vec<Value> = (0..64).map(|_| c.next_uniform()).collect();
    assert_ne!(
        first, third,
        "different seeds must give different sequences"
    );
}

#[test]
fn a_cloned_stream_is_the_same_stream_and_an_equal_seed_is_not() {
    let stream = RandomState::new(42);
    let handle = stream.clone();
    assert!(handle.shares_stream_with(&stream));
    handle.next_uniform();
    let fresh = RandomState::new(42);
    assert_ne!(
        stream.next_uniform(),
        fresh.next_uniform(),
        "a draw through the clone advances the shared stream"
    );
    assert!(!fresh.shares_stream_with(&stream));
    assert!(!RandomState::new(43).shares_stream_with(&stream));
}

#[test]
fn random_uniform_is_in_unit_interval_with_sane_moments() {
    let r = RandomState::new(7);
    let n = 20_000;
    let mut sum = 0.0;
    for _ in 0..n {
        let u = r.next_uniform();
        assert!((0.0..1.0).contains(&u), "uniform draw {u} outside [0,1)");
        sum += u;
    }
    let mean = sum / n as Value;
    assert!(
        (mean - 0.5).abs() < 0.01,
        "uniform mean {mean} too far from 0.5"
    );
}

#[test]
fn random_standard_normal_has_unit_moments_and_stays_finite() {
    let r = RandomState::new(1234);
    let n = 50_000;
    let mut sum = 0.0;
    let mut sum_sq = 0.0;
    for _ in 0..n {
        let z = r.next_standard_normal();
        assert!(z.is_finite(), "normal draw must be finite");
        sum += z;
        sum_sq += z * z;
    }
    let mean = sum / n as Value;
    let var = sum_sq / n as Value - mean * mean;
    assert!((mean).abs() < 0.02, "normal mean {mean} too far from 0");
    assert!(
        (var - 1.0).abs() < 0.05,
        "normal variance {var} too far from 1"
    );
}

#[test]
fn reseeding_restarts_the_stream() {
    let mut ctx = ParamContext::new();
    ctx.set_random_seed(99);
    let first = eval_with(&ctx, "agauss(0, 1, 1)");
    let second = eval_with(&ctx, "agauss(0, 1, 1)");
    assert_ne!(first, second, "consecutive draws must differ");

    ctx.set_random_seed(99);
    let replay = eval_with(&ctx, "agauss(0, 1, 1)");
    assert_eq!(first, replay, "reseeding must restart the stream");
}

#[test]
fn restarting_rewinds_the_stream_without_changing_the_seed() {
    let ctx = ParamContext::new();
    let first = eval_with(&ctx, "agauss(0, 1, 1)");
    let second = eval_with(&ctx, "agauss(0, 1, 1)");
    assert_ne!(first, second, "consecutive draws must differ");

    // Unlike reseeding, this keeps the seed and only rewinds the counter, so
    // the identical sequence replays. It is what scopes the draws to a single
    // elaboration: a netlist built twice must produce the same circuit.
    ctx.restart_statistical_stream();
    assert_eq!(eval_with(&ctx, "agauss(0, 1, 1)"), first);
    assert_eq!(eval_with(&ctx, "agauss(0, 1, 1)"), second);
}

#[test]
fn restarting_reaches_every_context_sharing_the_stream() {
    let ctx = ParamContext::new();
    let shared = ctx.clone();
    let first = eval_with(&ctx, "agauss(0, 1, 1)");
    let _ = eval_with(&shared, "agauss(0, 1, 1)");

    // The rewind has to be visible through the shared counter, otherwise a
    // derived scope keeps drawing from where the previous build left off.
    shared.restart_statistical_stream();
    assert_eq!(eval_with(&ctx, "agauss(0, 1, 1)"), first);
}

#[test]
fn cloned_contexts_share_one_netlist_wide_stream() {
    // Clones pull from a single shared sequence: interleaved draws across
    // the original and a clone must replay exactly as sequential draws on a
    // fresh context with the same seed.
    let mut ctx = ParamContext::new();
    ctx.set_random_seed(11);
    let cloned = ctx.clone();
    let interleaved = [
        eval_with(&ctx, "aunif(0, 1)"),
        eval_with(&cloned, "aunif(0, 1)"),
        eval_with(&ctx, "aunif(0, 1)"),
    ];

    let mut replay_ctx = ParamContext::new();
    replay_ctx.set_random_seed(11);
    let sequential = [
        eval_with(&replay_ctx, "aunif(0, 1)"),
        eval_with(&replay_ctx, "aunif(0, 1)"),
        eval_with(&replay_ctx, "aunif(0, 1)"),
    ];
    assert_eq!(interleaved, sequential);
    // And the draws are genuinely distinct values, not a stuck stream.
    assert_ne!(interleaved[0], interleaved[1]);
    assert_ne!(interleaved[1], interleaved[2]);
}

#[test]
fn adopt_random_joins_the_source_stream() {
    let mut parent = ParamContext::new();
    parent.set_random_seed(21);
    let mut child = ParamContext::new();
    child.adopt_random(parent.random());

    let interleaved = [
        eval_with(&parent, "aunif(0, 1)"),
        eval_with(&child, "aunif(0, 1)"),
    ];

    let mut replay = ParamContext::new();
    replay.set_random_seed(21);
    let sequential = [
        eval_with(&replay, "aunif(0, 1)"),
        eval_with(&replay, "aunif(0, 1)"),
    ];
    assert_eq!(interleaved, sequential);
}

//=============================================================================
// Statistical functions: semantics
//=============================================================================

#[test]
fn gauss_matches_relative_deviation_semantics() {
    // gauss(nom, rvar, sigma): std dev = nom * rvar / sigma.
    let ctx = ParamContext::new();
    let nom = 100.0;
    let rvar = 0.05;
    let sigma = 2.0;
    let n = 50_000;
    let mut sum = 0.0;
    let mut sum_sq = 0.0;
    for _ in 0..n {
        let v = eval_with(&ctx, "gauss(100, 0.05, 2)");
        sum += v;
        sum_sq += v * v;
    }
    let mean = sum / n as Value;
    let std = (sum_sq / n as Value - mean * mean).sqrt();
    let expected_std = nom * rvar / sigma;
    assert!((mean - nom).abs() < 0.05, "gauss mean {mean} != {nom}");
    assert!(
        (std - expected_std).abs() / expected_std < 0.05,
        "gauss std {std} != {expected_std}"
    );
}

#[test]
fn gauss_two_arg_defaults_sigma_to_one_like_xyce() {
    let ctx = ParamContext::new();
    let nom = 100.0;
    let expected_std = 5.0;
    let mut sum = 0.0;
    let mut sum2 = 0.0;
    let n = 10_000;
    for _ in 0..n {
        let v = eval_with(&ctx, "gauss(100, 0.05)");
        sum += v;
        sum2 += v * v;
    }
    let mean = sum / n as Value;
    let var = sum2 / n as Value - mean * mean;
    let std = var.sqrt();
    assert!((mean - nom).abs() < 0.1, "gauss mean {mean} != {nom}");
    assert!(
        (std - expected_std).abs() < 0.15,
        "gauss std {std} != {expected_std}"
    );
}

#[test]
fn agauss_matches_absolute_deviation_semantics() {
    // agauss(nom, avar, sigma): std dev = avar / sigma.
    let ctx = ParamContext::new();
    let n = 50_000;
    let mut sum = 0.0;
    let mut sum_sq = 0.0;
    for _ in 0..n {
        let v = eval_with(&ctx, "agauss(1.5, 0.3, 3)");
        sum += v;
        sum_sq += v * v;
    }
    let mean = sum / n as Value;
    let std = (sum_sq / n as Value - mean * mean).sqrt();
    assert!((mean - 1.5).abs() < 0.005, "agauss mean {mean} != 1.5");
    assert!((std - 0.1).abs() < 0.005, "agauss std {std} != 0.3/3 = 0.1");
}

#[test]
fn agauss_two_arg_defaults_sigma_to_one_like_xyce() {
    let ctx = ParamContext::new();
    let nom = 1.5;
    let expected_std = 0.3;
    let mut sum = 0.0;
    let mut sum2 = 0.0;
    let n = 10_000;
    for _ in 0..n {
        let v = eval_with(&ctx, "agauss(1.5, 0.3)");
        sum += v;
        sum2 += v * v;
    }
    let mean = sum / n as Value;
    let var = sum2 / n as Value - mean * mean;
    let std = var.sqrt();
    assert!((mean - nom).abs() < 0.005, "agauss mean {mean} != {nom}");
    assert!(
        (std - expected_std).abs() < 0.005,
        "agauss std {std} != {expected_std}"
    );
}

#[test]
fn unif_and_aunif_respect_bounds() {
    let ctx = ParamContext::new();
    for _ in 0..5_000 {
        // unif: nom * (1 ± rvar) bounds.
        let v = eval_with(&ctx, "unif(10, 0.2)");
        assert!((8.0..12.0).contains(&v), "unif draw {v} outside [8, 12)");
        // aunif: nom ± avar bounds.
        let w = eval_with(&ctx, "aunif(-3, 0.5)");
        assert!(
            (-3.5..-2.5).contains(&w),
            "aunif draw {w} outside [-3.5, -2.5)"
        );
    }
}

#[test]
fn unif_covers_both_sides_of_nominal() {
    let ctx = ParamContext::new();
    let mut above = 0usize;
    let mut below = 0usize;
    for _ in 0..2_000 {
        let v = eval_with(&ctx, "unif(1, 0.1)");
        if v > 1.0 {
            above += 1;
        } else if v < 1.0 {
            below += 1;
        }
    }
    assert!(
        above > 500 && below > 500,
        "unif draws one-sided: +{above}/-{below}"
    );
}

#[test]
fn nominal_statistical_mode_matches_xyce_non_sampling_semantics() {
    let mut ctx = ParamContext::new();
    ctx.set_statistical_mode(StatisticalParamMode::Nominal);

    assert_eq!(eval_with(&ctx, "agauss(1, 1, 1)"), 1.0);
    assert_eq!(eval_with(&ctx, "agauss(1, 1)"), 1.0);
    assert_eq!(eval_with(&ctx, "gauss(1, 1, 1)"), 1.0);
    assert_eq!(eval_with(&ctx, "gauss(1, 1)"), 1.0);
    assert_eq!(eval_with(&ctx, "2 * rand()"), 1.0);
    assert_eq!(eval_with(&ctx, "unif(1, 1)"), 1.0);
    assert_eq!(eval_with(&ctx, "aunif(1, 1)"), 1.0);
    assert_eq!(eval_with(&ctx, "limit(5, 0.5)"), 5.0);

    let replay = ParamContext::new();
    assert_eq!(
        ctx.random().next_uniform(),
        replay.random().next_uniform(),
        "nominal evaluation must not consume the statistical draw stream"
    );
}

#[test]
fn limit_two_arg_is_worst_case_two_point() {
    let ctx = ParamContext::new();
    let mut hi = 0usize;
    let mut lo = 0usize;
    for _ in 0..1_000 {
        let v = eval_with(&ctx, "limit(5, 0.5)");
        if (v - 5.5).abs() < 1e-12 {
            hi += 1;
        } else if (v - 4.5).abs() < 1e-12 {
            lo += 1;
        } else {
            panic!("limit(5, 0.5) produced {v}, expected exactly 4.5 or 5.5");
        }
    }
    assert!(hi > 0 && lo > 0, "limit never hit one side: +{hi}/-{lo}");
}

#[test]
fn limit_of_three_arguments_is_the_middle_one() {
    let ctx = ParamContext::new();
    assert_eq!(eval_with(&ctx, "limit(5, 0, 2)"), 2.0);
    assert_eq!(eval_with(&ctx, "limit(-5, 0, 2)"), 0.0);
    assert_eq!(eval_with(&ctx, "limit(1, 0, 2)"), 1.0);
    // The bounds in either order, as in LTspice and QSPICE.
    assert_eq!(eval_with(&ctx, "limit(5, 2, 0)"), 2.0);
    assert_eq!(eval_with(&ctx, "limit(-5, 2, 0)"), 0.0);
    assert_eq!(eval_with(&ctx, "limit(1, 2, 0)"), 1.0);
}

#[test]
fn statistical_functions_validate_arguments() {
    let ctx = ParamContext::new();
    assert!(matches!(
        eval_expression("agauss(1)", &ctx),
        Err(ExprError::WrongArgCount(_))
    ));
    assert!(matches!(
        eval_expression("gauss(1, 0.1, 1, 2)", &ctx),
        Err(ExprError::WrongArgCount(_))
    ));
    assert!(matches!(
        eval_expression("unif(1)", &ctx),
        Err(ExprError::WrongArgCount(_))
    ));
    assert!(matches!(
        eval_expression("limit(1)", &ctx),
        Err(ExprError::WrongArgCount(_))
    ));
    for expression in ["pwr(2,3,4)", "pwrs(2,3,4)", "sgn(1,2)", "sign(1,2)"] {
        assert!(matches!(
            eval_expression(expression, &ctx),
            Err(ExprError::WrongArgCount(_))
        ));
    }
}

#[test]
fn a_spread_of_zero_sigmas_gives_the_nominal_as_ngspice_does() {
    let mut ctx = ParamContext::new();
    ctx.set_statistical_mode(StatisticalParamMode::Sample);
    ctx.set("MM_OK", 0.0);
    assert_eq!(eval_with(&ctx, "gauss(1.5, 0.1, 0)"), 1.5);
    assert_eq!(
        eval_with(&ctx, "agauss(0.35e-6, 1e-8, (mm_ok != 1 ? 0 : 1))"),
        0.35e-6
    );
    assert_eq!(ctx.statistical_draw_count(), 0, "no spread draws nothing");
}

#[test]
fn ngspice_comparison_spellings() {
    // numparam accepts `=` as equality and `<>` as inequality.
    let ctx = ParamContext::new();
    assert_eq!(eval_with(&ctx, "(3 = 3)"), 1.0);
    assert_eq!(eval_with(&ctx, "(3 = 4)"), 0.0);
    assert_eq!(eval_with(&ctx, "(3 <> 4)"), 1.0);
    assert_eq!(eval_with(&ctx, "(3 <> 3)"), 0.0);
    // The two-character spellings keep working.
    assert_eq!(eval_with(&ctx, "(3 == 3)"), 1.0);
    assert_eq!(eval_with(&ctx, "(3 != 3)"), 0.0);
    // And `<`/`<=` are not shadowed by `<>`.
    assert_eq!(eval_with(&ctx, "(3 < 4)"), 1.0);
    assert_eq!(eval_with(&ctx, "(4 <= 4)"), 1.0);
}

#[test]
fn statistical_functions_compose_with_parameters_and_expressions() {
    let mut ctx = ParamContext::new();
    ctx.set("W", 2.0e-6);
    ctx.set_random_seed(5);
    let v = eval_with(&ctx, "W * (1 + agauss(0, 0.01, 1))");
    assert!(v > 1.8e-6 && v < 2.2e-6, "composed draw {v} implausible");
}

#[test]
fn power_operator_matches_ngspice_numparam() {
    // Every value below pins an ngspice-46 .param oracle result: power
    // binds tighter than unary minus, chains fold left, and a sign in
    // exponent position applies to the immediate operand only.
    let ctx = ParamContext::new();
    assert_eq!(eval_with(&ctx, "-2^2"), -4.0);
    assert_eq!(eval_with(&ctx, "3-2^2"), -1.0);
    assert_eq!(eval_with(&ctx, "2^-2"), 0.25);
    assert_eq!(eval_with(&ctx, "2^3^2"), 64.0);
    assert_eq!(eval_with(&ctx, "4^3^0.5"), 8.0);
    assert_eq!(eval_with(&ctx, "2^-3^2"), 0.015625);
    assert_eq!(eval_with(&ctx, "2^-3^2*4"), 0.0625);
    assert_eq!(eval_with(&ctx, "2^-3-1"), -0.875);
    assert_eq!(eval_with(&ctx, "2**-2"), 0.25);
    assert_eq!(eval_with(&ctx, "-2**2"), -4.0);
    assert_eq!(eval_with(&ctx, "2**3**2"), 64.0);
}

#[test]
fn complex_division_retains_finite_range_and_cancellation() {
    let mut ctx = ParamContext::new();
    let minimum = Value::from_bits(1);
    for divisor in [minimum, Value::MIN_POSITIVE, 1e-200, 1.0, 1e200, Value::MAX] {
        for sign in [1.0, -1.0] {
            ctx.set("a", divisor * sign);
            ctx.set("b", divisor);
            assert_eq!(eval_with(&ctx, "a/b"), sign);
            ctx.set_complex("b", ComplexValue::new(0.0, divisor));
            assert_eq!(
                eval_expression_complex("a/b", &ctx).unwrap(),
                ComplexValue::new(0.0, -sign)
            );
        }
    }
    // Expected bits are rounded from exact rational operations on the input
    // binary64 values, including a nonzero residual below rounded products.
    let cases = [
        (
            [1.0, 2.0],
            [3.0, 4.0],
            [0x3fdc28f5c28f5c29, 0x3fb47ae147ae147b],
        ),
        (
            [1.0 + Value::EPSILON, 1.0],
            [1.0, 1.0 - Value::EPSILON],
            [0x3ff0000000000001, 0x3960000000000001],
        ),
        ([1e308, 1e308], [1e308, 1e308], [0x3ff0000000000000, 0]),
        ([1e-300, 1e-300], [1e-300, 1e-300], [0x3ff0000000000000, 0]),
        (
            [1.0, 1.0],
            [Value::MAX, Value::MAX],
            [0x0004000000000000, 0],
        ),
        (
            [Value::MAX, -Value::MAX],
            [1.0, 1.0],
            [0, 0xffefffffffffffff],
        ),
        (
            [minimum, minimum],
            [1e-200, 1e-200],
            [0x2654e718d7d7625a, 0],
        ),
        (
            [minimum, -minimum],
            [Value::MAX, Value::MAX],
            [0, 0x8000000000000000],
        ),
        (
            [1e308, -1e308],
            [1e-300, 1e-300],
            [0, Value::NEG_INFINITY.to_bits()],
        ),
    ];
    for (left, right, expected) in cases {
        ctx.set_complex("a", ComplexValue::new(left[0], left[1]));
        ctx.set_complex("b", ComplexValue::new(right[0], right[1]));
        let actual = eval_expression_complex("a/b", &ctx).unwrap();
        assert_eq!(
            [actual.re.to_bits(), actual.im.to_bits()],
            expected,
            "{left:?}/{right:?}: {actual:?}"
        );
    }
    for real in [0.0, -0.0] {
        for imaginary in [0.0, -0.0] {
            ctx.set_complex("b", ComplexValue::new(real, imaginary));
            assert!(matches!(
                eval_expression_complex("a/b", &ctx),
                Err(ExprError::DivisionByZero)
            ));
        }
    }
}

#[test]
fn xyce_complex_log10_negative_param_projects_components() {
    let mut ctx = ParamContext::new();
    let value = eval_expression_complex("log10(-1)", &ctx)
        .unwrap_or_else(|e| panic!("complex log10 failed: {e}"));
    let expected_im = -std::f64::consts::PI / std::f64::consts::LN_10;

    assert!(value.re.abs() < 1.0e-14, "real part {}", value.re);
    assert!(
        (value.im - expected_im).abs() < 1.0e-14,
        "imaginary part {}",
        value.im
    );

    ctx.set_complex("r0", value);
    assert!(eval_with(&ctx, "r0").abs() < 1.0e-14);
    assert!(eval_with(&ctx, "re(r0)").abs() < 1.0e-14);
    assert!((eval_with(&ctx, "img(r0)") - expected_im).abs() < 1.0e-14);
}

#[test]
fn log_function_follows_expression_dialect() {
    let mut ctx = ParamContext::new();
    assert!((eval_with(&ctx, "log(100)") - 100.0_f64.ln()).abs() < 1.0e-14);
    assert!((eval_with(&ctx, "ln(100)") - 100.0_f64.ln()).abs() < 1.0e-14);
    assert!((eval_with(&ctx, "log10(100)") - 2.0).abs() < 1.0e-14);

    ctx.set_expression_dialect(crate::config::ExpressionDialect::Xyce);
    assert!((eval_with(&ctx, "log(100)") - 2.0).abs() < 1.0e-14);
    assert!((eval_with(&ctx, "ln(100)") - 100.0_f64.ln()).abs() < 1.0e-14);
    assert!((eval_with(&ctx, "log10(100)") - 2.0).abs() < 1.0e-14);
}

#[test]
fn xyce_expression_boundary_normalizes_non_finite_results() {
    let mut ctx = ParamContext::new();
    assert_eq!(eval_with(&ctx, "log(0)"), Value::NEG_INFINITY);

    ctx.set_expression_dialect(crate::config::ExpressionDialect::Xyce);
    assert_eq!(eval_with(&ctx, "log(0)"), -1.0e50);
    assert_eq!(eval_with(&ctx, "-log(0)"), 1.0e50);
    assert_eq!(eval_with(&ctx, "exp(1000)"), 1.0e50);
    assert_eq!(eval_with(&ctx, "log(0)-log(0)"), 0.0);
    // An overflow keeps its direction; an invalid operation has none to keep.
    // Every expectation below that is `1.0e50` rather than `-1.0e50` reaches
    // the boundary as a NaN, and Xyce's `fixNan` assigns the positive sentinel
    // without reading a sign. These previously pinned the sign bit x86 happens
    // to put on its indefinite NaN, which is why they held here and not on the
    // Linux runner.
    assert_eq!(eval_with(&ctx, "re(1/0)"), 1.0e50);
    assert_eq!(eval_with(&ctx, "img(1/0)"), 1.0e50);
    assert_eq!(eval_with(&ctx, "re(0/0)"), 1.0e50);
    assert_eq!(eval_with(&ctx, "img(0/0)"), 1.0e50);
    assert_eq!(eval_with(&ctx, "(1/0)-(1/0)"), 0.0);
    assert_eq!(eval_with(&ctx, "(1%0)-(1%0)"), 1.0e50);
    assert_eq!(eval_with(&ctx, "fmod(1,0)-fmod(1,0)"), 1.0e50);

    ctx.set("zero", 0.0);
    ctx.set("tiny", 1.0e-200);
    assert_eq!(eval_with(&ctx, "1/zero"), 1.0e50);
    // `inf - inf` is invalid, not an overflow: x86 answers with its sign-bit-set
    // indefinite NaN, and the sentinel must not inherit that.
    assert_eq!(eval_with(&ctx, "(1/zero)-(1/zero)"), 1.0e50);
    assert_eq!(eval_with(&ctx, "1/tiny"), 1.0e200);
    assert_eq!(eval_with(&ctx, "fmod(1,zero)"), 1.0e50);
    assert_eq!(eval_with(&ctx, "mod(1,zero)"), 1.0e50);
    ctx.set_complex("complex_left", ComplexValue::new(5.5, 7.0));
    ctx.set_complex("complex_right", ComplexValue::new(2.0, -3.0));
    assert_eq!(eval_with(&ctx, "fmod(complex_left,complex_right)"), 1.5);

    ctx.set("not_a_number", Value::NAN);
    assert_eq!(eval_with(&ctx, "not_a_number"), 1.0e50);

    ctx.set_complex(
        "non_finite_complex",
        ComplexValue::new(Value::NEG_INFINITY, Value::INFINITY),
    );
    assert_eq!(
        eval_expression_complex("non_finite_complex", &ctx)
            .expect("Xyce complex expression evaluates"),
        ComplexValue::new(-1.0e50, 1.0e50)
    );
}

/// The sentinel a non-finite result collapses to has to be a property of the
/// expression, not of the host's floating-point library.
///
/// IEEE-754 leaves the sign bit of a NaN *produced* by an invalid operation
/// unspecified, and the C libraries really do disagree: `fmod(1, 0)` hands back
/// a positive NaN on MSVC and a negative one on glibc. So rather than wait for
/// a platform to supply one, every spelling is fed to the boundary directly —
/// whichever a host produces, the published value is the same. An infinity is
/// the opposite case: its sign says which way the value overflowed, and that
/// survives.
#[test]
fn the_non_finite_sentinel_never_depends_on_a_nan_sign_bit() {
    for nan in [
        Value::NAN,
        -Value::NAN,
        Value::NAN.copysign(-1.0),
        Value::NAN.copysign(1.0),
        // The x86 "real indefinite" and its sign-bit-clear twin, which is the
        // exact difference `0.0/0.0` and `fmod(1, 0)` show between libraries.
        Value::from_bits(0xFFF8_0000_0000_0000),
        Value::from_bits(0x7FF8_0000_0000_0000),
    ] {
        assert!(nan.is_nan(), "fixture must be a NaN");
        assert_eq!(
            normalize_xyce_expression_component(nan),
            1.0e50,
            "NaN with signbit={} must not change the sentinel",
            nan.is_sign_negative()
        );
    }

    assert_eq!(normalize_xyce_expression_component(Value::INFINITY), 1.0e50);
    assert_eq!(
        normalize_xyce_expression_component(Value::NEG_INFINITY),
        -1.0e50
    );
    assert_eq!(normalize_xyce_expression_component(-2.5), -2.5);
    assert_eq!(normalize_xyce_expression_component(0.0), 0.0);

    // Both components of a complex result follow the one rule.
    assert_eq!(
        normalize_xyce_expression_result(ComplexValue::new(
            Value::NAN.copysign(-1.0),
            Value::NEG_INFINITY
        )),
        ComplexValue::new(1.0e50, -1.0e50)
    );
}

#[test]
fn substitution_observers_are_nested_and_preserve_xyce_values() {
    for bad in [Value::NAN, Value::INFINITY, Value::NEG_INFINITY] {
        let ((value, inner), outer) = observe_xyce_substitutions(|| {
            observe_xyce_substitutions(|| normalize_xyce_expression_component(bad))
        });
        assert!(inner && outer);
        assert_eq!(value, normalize_xyce_expression_component(bad));
        assert_eq!(
            observe_xyce_substitutions(|| normalize_xyce_expression_component(value)),
            (value, false)
        );
    }
}

#[test]
fn xyce_hyperbolic_functions_follow_expression_dialect() {
    let mut ctx = ParamContext::new();
    assert!(eval_with(&ctx, "atanh(1)").is_infinite());
    assert_eq!(eval_with(&ctx, "tanh(21)"), 21.0_f64.tanh());

    ctx.set_expression_dialect(crate::config::ExpressionDialect::Xyce);

    assert_eq!(eval_with(&ctx, "atanh(1)"), 1.0e50);
    let constant_complex =
        eval_expression_complex("atanh(2)", &ctx).expect("constant complex ATANH evaluates");
    assert!((constant_complex.re - 0.5 * 3.0_f64.ln()).abs() < 1.0e-14);
    assert!((constant_complex.im - std::f64::consts::FRAC_PI_2).abs() < 1.0e-14);

    let upper_saturated_atanh = (1.0 - 1.0e-12_f64).atanh();
    let lower_saturated_atanh = (1.0e-12_f64 - 1.0).atanh();
    ctx.set("upper", 2.0);
    ctx.set("lower", -2.0);
    assert!((eval_with(&ctx, "atanh(upper)") - upper_saturated_atanh).abs() < 1.0e-14);
    assert!((eval_with(&ctx, "atanh(lower)") - lower_saturated_atanh).abs() < 1.0e-14);
    assert_eq!(eval_with(&ctx, "tanh(21)"), 1.0);
    assert_eq!(eval_with(&ctx, "tanh(-21)"), -1.0);

    let runtime_input = num_complex::Complex64::new(0.5, 0.25);
    ctx.set_complex(
        "RUNTIME_COMPLEX",
        ComplexValue::new(runtime_input.re, runtime_input.im),
    );
    for (name, expected) in [
        ("sinh", runtime_input.sinh()),
        ("cosh", runtime_input.cosh()),
        ("tanh", runtime_input.tanh()),
        ("asinh", runtime_input.asinh()),
        ("acosh", runtime_input.acosh()),
        ("atanh", runtime_input.atanh()),
    ] {
        let actual = eval_expression_complex(&format!("{name}(RUNTIME_COMPLEX)"), &ctx)
            .unwrap_or_else(|error| panic!("runtime {name}: {error}"));
        assert!(
            (actual.re - expected.re).abs() < 1.0e-14,
            "{name}: {actual:?}"
        );
        assert!(
            (actual.im - expected.im).abs() < 1.0e-14,
            "{name}: {actual:?}"
        );
    }
    ctx.set_complex("SATURATED", ComplexValue::new(21.0, 3.0));
    assert_eq!(
        eval_expression_complex("tanh(SATURATED)", &ctx).expect("saturated TANH"),
        ComplexValue::from(1.0)
    );
    let clamped = eval_expression_complex("atanh(SATURATED)", &ctx).expect("clamped ATANH");
    assert_eq!(clamped.im.to_bits(), 0.0_f64.to_bits());
    assert!((clamped.re - upper_saturated_atanh).abs() < 1.0e-14);
}

#[test]
fn xyce_literal_inverse_functions_match_std_complex_branch_cuts() {
    let mut ctx = ParamContext::new();
    ctx.set_expression_dialect(crate::config::ExpressionDialect::Xyce);
    let imaginary = |expression: &str| {
        eval_expression_complex(expression, &ctx)
            .unwrap_or_else(|error| panic!("{expression}: {error}"))
            .im
    };
    let acosh_two = 2.0_f64.acosh();
    for (expression, expected) in [
        ("asin(2)", acosh_two),
        ("asin(-2)", -acosh_two),
        ("acos(2)", -acosh_two),
        ("acos(-2)", acosh_two),
        ("acosh(2)", 0.0),
        ("acosh(-2)", -std::f64::consts::PI),
        ("acosh(-1)", -std::f64::consts::PI),
        ("acosh(-0.5)", -2.0 * std::f64::consts::PI / 3.0),
        ("acosh(0)", std::f64::consts::FRAC_PI_2),
        ("acosh(0.5)", std::f64::consts::PI / 3.0),
        ("acosh(1)", 0.0),
        ("atan(2)", 0.0),
        ("atan(-2)", -0.0),
        ("atanh(2)", std::f64::consts::FRAC_PI_2),
        ("atanh(-2)", -std::f64::consts::FRAC_PI_2),
    ] {
        let actual = imaginary(expression);
        assert!(
            (actual - expected).abs() < 1.0e-12,
            "{expression}: expected imaginary {expected}, got {actual}"
        );
        if expected == 0.0 {
            assert_eq!(
                actual.to_bits(),
                expected.to_bits(),
                "{expression}: signed zero mismatch"
            );
        }
    }
    assert_eq!(imaginary("asinh(2)").to_bits(), 0.0_f64.to_bits());
    assert_eq!(imaginary("asinh(-2)").to_bits(), (-0.0_f64).to_bits());

    ctx.set("NEGATIVE_HALF", -0.5);
    ctx.set("NEGATIVE_TWO", -2.0);
    let runtime_acosh =
        eval_expression_complex("acosh(NEGATIVE_HALF)", &ctx).expect("runtime ACOSH evaluates");
    assert!((runtime_acosh.im - 2.0 * std::f64::consts::PI / 3.0).abs() < 1.0e-12);
    let runtime_atanh =
        eval_expression_complex("atanh(NEGATIVE_TWO)", &ctx).expect("runtime ATANH evaluates");
    assert_eq!(runtime_atanh.im.to_bits(), 0.0_f64.to_bits());
}

#[test]
fn xyce_complex_literals_and_projection_functions() {
    let mut ctx = ParamContext::new();
    ctx.set_expression_dialect(crate::config::ExpressionDialect::Xyce);
    let literal = eval_expression_complex("3.0+2.0J", &ctx)
        .unwrap_or_else(|e| panic!("complex literal failed: {e}"));
    assert!((literal.re - 3.0).abs() < 1.0e-14);
    assert!((literal.im - 2.0).abs() < 1.0e-14);
    assert!((eval_with(&ctx, "m(3.0+2.0J)") - 13.0_f64.sqrt()).abs() < 1.0e-14);

    let sqrt_negative = eval_expression_complex("sqrt(-1.0)", &ctx)
        .unwrap_or_else(|e| panic!("complex sqrt failed: {e}"));
    assert!(sqrt_negative.re.abs() < 1.0e-14);
    assert!((sqrt_negative.im + 1.0).abs() < 1.0e-14);
    assert!((eval_with(&ctx, "img(sqrt(-1.0))") + 1.0).abs() < 1.0e-14);

    ctx.set("NEGATIVE_ONE", -1.0);
    let sqrt_bound = eval_expression_complex("sqrt(NEGATIVE_ONE)", &ctx)
        .unwrap_or_else(|e| panic!("bound complex sqrt failed: {e}"));
    assert_eq!(sqrt_bound.re.to_bits(), 0.0_f64.to_bits());
    assert_eq!(sqrt_bound.im, 1.0);

    let sqrt_positive_below = super::eval::complex_sqrt(ComplexValue::new(4.0, -0.0));
    assert_eq!(sqrt_positive_below.re, 2.0);
    assert_eq!(sqrt_positive_below.im.to_bits(), (-0.0_f64).to_bits());
}

#[test]
fn parser_preserves_complex_param_storage() {
    let netlist = crate::netlist::Netlist::parse(
        "complex params\n\
         .param r0={log10(-1)}\n\
         .param realPart=1.0e-4\n\
         .param imagPart=2.0e-4\n\
         .param par1={realPart + imagPart*1.0J}\n\
         .param alias=par1\n\
         .END\n",
    )
    .expect("complex parameter deck parses");

    let r0 = netlist.params.get_complex("r0").expect("r0 exists");
    let expected_im = -std::f64::consts::PI / std::f64::consts::LN_10;
    assert!(r0.re.abs() < 1.0e-14);
    assert!((r0.im - expected_im).abs() < 1.0e-14);

    let par1 = netlist.params.get_complex("par1").expect("par1 exists");
    assert!((par1.re - 1.0e-4).abs() < 1.0e-18);
    assert!((par1.im - 2.0e-4).abs() < 1.0e-18);
    assert_eq!(netlist.params.get_complex("alias"), Some(par1));
}

#[test]
fn number_suffixes_read_the_deck_suffix_table() {
    // The shapes are numparam's, pinned against ngspice-46: letters after a
    // number are swallowed and the scale factor applies even after a
    // scientific exponent. The scale table is the deck lexer's, so a number
    // means the same thing in an expression as in a value position — which
    // deviates from numparam where the tables disagree: `1a` is a unit
    // ampere (numparam reads atto), `1mil` is 25.4e-6 (numparam reads
    // milli), and `1MHz` is 1e6 (numparam reads milli).
    let ctx = ParamContext::new();
    assert_eq!(eval_with(&ctx, "10kohm"), 10_000.0);
    assert_eq!(eval_with(&ctx, "1MegHz"), 1e6);
    assert_eq!(eval_with(&ctx, "1mil"), 25.4e-6);
    assert_eq!(eval_with(&ctx, "1MHz"), 1e6);
    assert_eq!(eval_with(&ctx, "1e3k"), 1e6);
    // numparam computes `mantissa * scale`, a unit in the last place off the
    // decimal literal 2.5e-6 (ngspice-46 reads `{(2.5u-2.5e-6)*1e22}` as
    // -4.235). A suffix here names the decimal it writes, as it does in a
    // B-source, where ngspice-46 reads `(10u-10e-6)*1e21` as 0.
    assert_eq!(eval_with(&ctx, "2.5u"), 2.5e-6);
    assert_eq!(eval_with(&ctx, "1a"), 1.0);
    assert_eq!(eval_with(&ctx, "5xyz"), 5.0);
    assert_eq!(eval_with(&ctx, "10k + 1"), 10_001.0);
    assert_eq!(eval_with(&ctx, "3meg"), 3e6);
    assert_eq!(eval_with(&ctx, "3x"), 3e6);
    assert_eq!(eval_with(&ctx, "3X"), 3e6);
}

#[test]
fn global_parameter_expressions_expand_live_dependencies_case_insensitively() {
    let mut ctx = ParamContext::new();
    ctx.define_global_expression("X2", "2+TIME*2", None);
    ctx.define_global_expression("p", "1+x2", None);

    let prepared = prepare_behavioral_expression("P", &ctx).expect("global expression expands");

    assert!(
        behavioral_expression_references_runtime_quantity(&prepared),
        "expanded expression must preserve TIME: {prepared}"
    );
    assert!(!prepared.to_ascii_uppercase().contains("X2"), "{prepared}");
    assert!(!prepared.to_ascii_uppercase().contains("P"), "{prepared}");
    crate::expr::parse_expression_strict(&prepared).expect("expanded expression compiles");
}

#[test]
fn available_runtime_bindings_materialize_retained_parameter_namespaces() {
    let mut ctx = ParamContext::new();
    ctx.define_global_expression("RTEMP", "TEMP", None);
    ctx.define_global_expression("PARAMMULT", "RTEMP*VT", None);
    ctx.define_global_expression("SHADOWED", "TEMP+1", None);
    ctx.set("SHADOWED", 5.0);
    ctx.set("TEMP", 37.0);
    ctx.set("VT", 0.03);

    assert_eq!(materialize_available_parameter_expressions(&mut ctx), 3);
    assert_eq!(ctx.get("RTEMP"), Some(37.0));
    assert!((ctx.get("PARAMMULT").expect("PARAMMULT materialized") - 1.11).abs() < 1.0e-15);
    assert_eq!(
        ctx.get("SHADOWED"),
        Some(5.0),
        "ordinary bindings must continue to shadow a materialized global value"
    );
}

#[test]
fn ordinary_parameter_expressions_expand_live_dependencies_and_shadow_lexically() {
    let mut ctx = ParamContext::new();
    ctx.define_parameter_expression("PAR_TIME", "TIME", None);
    ctx.define_parameter_expression("SCALED", "2*par_time", None);

    let prepared =
        prepare_behavioral_expression("scaled+1", &ctx).expect("ordinary expression expands");
    assert!(
        behavioral_expression_references_runtime_quantity(&prepared),
        "expanded ordinary parameter must preserve TIME: {prepared}"
    );
    assert!(!prepared.to_ascii_uppercase().contains("PAR_TIME"));
    assert!(!prepared.to_ascii_uppercase().contains("SCALED"));

    let mut child = ctx.clone();
    child.set("PAR_TIME", 3.0);
    let shadowed = prepare_behavioral_expression("PAR_TIME", &child)
        .expect("child numeric binding shadows symbolic parent");
    assert_eq!(eval_expression(&shadowed, &child).unwrap(), 3.0);
    assert_eq!(child.get_parameter_expression("PAR_TIME"), None);
}

#[test]
fn xyce_parser_retains_runtime_ordinary_params_and_folds_forward_static_params() {
    let options = crate::netlist::NetlistParseOptions {
        expression_dialect: ExpressionDialect::Xyce,
        ..crate::netlist::NetlistParseOptions::default()
    };
    let netlist = crate::netlist::Netlist::parse_with_options(
        "ordinary runtime params\n\
         .param parTime={TIME}\n\
         .param shifted={parTime+1}\n\
         .param staticForward={base+1}\n\
         .param base=2\n\
         b1 out 0 v={shifted}\n\
         r1 out 0 {staticForward}\n\
         .tran 1 2\n\
         .end\n",
        options,
    )
    .expect("Xyce ordinary TIME parameter deck parses");

    assert_eq!(
        netlist.params.get_parameter_expression("PARTIME"),
        Some("TIME")
    );
    assert_eq!(
        netlist.params.get_parameter_expression("SHIFTED"),
        Some("parTime+1")
    );
    assert_eq!(netlist.params.get("STATICFORWARD"), Some(3.0));
    assert_eq!(
        netlist.params.get_parameter_expression("STATICFORWARD"),
        None
    );
    let prepared = prepare_behavioral_expression("shifted", &netlist.params)
        .expect("runtime ordinary dependency prepares");
    assert!(behavioral_expression_references_runtime_quantity(&prepared));
    assert!(!prepared.to_ascii_uppercase().contains("PARTIME"));
}

#[test]
fn xyce_file_table_parameter_expressions_remain_runtime() {
    let options = crate::netlist::NetlistParseOptions {
        expression_dialect: ExpressionDialect::Xyce,
        ..crate::netlist::NetlistParseOptions::default()
    };
    let netlist = crate::netlist::Netlist::parse_with_options(
        "file-backed parameter expression\n\
         .param table_val={table(\"table.txt\")}\n\
         .param rvalue={(table_val>0.0)?table_val:0.0}\n\
         b1 out 0 v={rvalue}\n\
         .tran 1n 2n\n\
         .end\n",
        options,
    )
    .expect("Xyce file-backed TABLE parameters parse");

    assert_eq!(
        netlist.params.get_parameter_expression("TABLE_VAL"),
        Some("table(\"table.txt\")")
    );
    assert_eq!(
        netlist.params.get_parameter_expression("RVALUE"),
        Some("(table_val>0.0)?table_val:0.0")
    );

    let prepared = prepare_behavioral_expression("rvalue", &netlist.params)
        .expect("nested file-backed parameter expression prepares");
    assert!(
        prepared.contains("TABLE(\"table.txt\")"),
        "prepared expression must preserve the file literal: {prepared}"
    );
    assert!(behavioral_expression_references_runtime_quantity(&prepared));
    crate::expr::parse_expression_strict(&prepared)
        .expect("prepared file-backed expression compiles for runtime evaluation");
}

#[test]
fn xyce_ordinary_parameter_cycles_fail_and_ngspice_behavior_is_unchanged() {
    let xyce = crate::netlist::NetlistParseOptions {
        expression_dialect: ExpressionDialect::Xyce,
        ..crate::netlist::NetlistParseOptions::default()
    };
    let cycle = crate::netlist::Netlist::parse_with_options(
        "ordinary cycle\n.param a={b+1}\n.param b={a+1}\n.end\n",
        xyce,
    )
    .expect_err("ordinary parameter cycle must fail");
    assert!(
        cycle.to_string().contains("cyclic .PARAM dependency"),
        "{cycle}"
    );

    let ngspice = crate::netlist::Netlist::parse(
        "ngspice runtime ordinary parameter\n.param p={TIME}\n.end\n",
    )
    .expect_err("non-Xyce ordinary TIME behavior remains unchanged");
    assert!(
        ngspice.to_string().contains("Undefined parameter"),
        "{ngspice}"
    );
}

#[test]
fn subcircuit_numeric_param_shadows_top_level_runtime_ordinary_param() {
    let options = crate::netlist::NetlistParseOptions {
        expression_dialect: ExpressionDialect::Xyce,
        ..crate::netlist::NetlistParseOptions::default()
    };
    let netlist = crate::netlist::Netlist::parse_with_options(
        "runtime parameter scope\n\
         .param gain={TIME}\n\
         btop top 0 v={gain}\n\
         x1 child 0 cell\n\
         .subckt cell p n\n\
         .param gain=2\n\
         bchild p n v={gain}\n\
         .ends\n\
         .tran 1 2\n\
         .end\n",
        options,
    )
    .expect("runtime ordinary parameter scope parses");
    let cell = netlist
        .subcircuits
        .iter()
        .find(|subcircuit| subcircuit.name.eq_ignore_ascii_case("cell"))
        .expect("cell definition");
    assert!(
        cell.only_cards()
            .params
            .iter()
            .any(|(name, value)| name.eq_ignore_ascii_case("gain") && *value == 2.0),
        "local numeric GAIN definition was not retained: {cell:?}"
    );
    let flattened = crate::netlist::flatten_netlist(&netlist).expect("scope flattens");
    let expressions = flattened
        .iter()
        .filter_map(|element| match &element.kind {
            crate::netlist::ElementKind::BehavioralVoltage { expression, .. } => {
                Some((element.name.to_ascii_uppercase(), expression.clone()))
            }
            _ => None,
        })
        .collect::<std::collections::HashMap<_, _>>();
    let top = expressions.get("BTOP").expect("top behavioral source");
    let prepared_top =
        prepare_behavioral_expression(top, &netlist.params).expect("top expression prepares");
    assert!(
        behavioral_expression_references_runtime_quantity(&prepared_top),
        "{prepared_top}"
    );
    let child = expressions
        .get("X1.BCHILD")
        .expect("flattened child behavioral source");
    assert!(
        !behavioral_expression_references_runtime_quantity(child),
        "{child}; flattened expressions: {expressions:?}"
    );
    assert_eq!(eval_expression(child, &netlist.params).unwrap(), 2.0);
}

#[test]
fn global_parameter_redefinitions_do_not_freeze_dependent_numeric_projections() {
    let mut ctx = ParamContext::new();
    ctx.define_global_expression("A", "2", Some(ComplexValue::from(2.0)));
    ctx.define_global_expression("B", "A+1", Some(ComplexValue::from(3.0)));
    ctx.define_global_expression("A", "TIME", None);

    let prepared = prepare_behavioral_expression("B", &ctx).expect("live dependency expands");

    assert!(
        behavioral_expression_references_runtime_quantity(&prepared),
        "B must follow the redefined live A expression: {prepared}"
    );
}

#[test]
fn merging_an_ordinary_parameter_shadows_but_preserves_the_global_namespace() {
    let mut base = ParamContext::new();
    base.define_global_expression("A", "TIME", None);
    let mut overlay = ParamContext::new();
    overlay.set("A", 5.0);

    base.merge(&overlay);

    assert_eq!(base.get("A"), Some(5.0));
    assert_eq!(base.get_global_expression("A"), Some("TIME"));
    let prepared = prepare_behavioral_expression("A", &base).expect("ordinary wins");
    assert_eq!(prepared, "5");
}

#[test]
fn ordinary_and_global_namespaces_are_order_independent_and_type_exclusive() {
    for global_first in [false, true] {
        let mut params = ParamContext::new();
        if global_first {
            params.define_global_expression("P", "TIME", None);
            params.set("P", 7.0);
        } else {
            params.set("P", 7.0);
            params.define_global_expression("P", "TIME", None);
        }
        assert_eq!(params.get("P"), Some(7.0));
        assert_eq!(params.get_global_expression("P"), Some("TIME"));
        assert_eq!(prepare_behavioral_expression("P", &params).unwrap(), "7");
    }

    let mut params = ParamContext::new();
    params.set("K", 2.0);
    params.set_string("K", "model.lib");
    assert_eq!(params.get("K"), None);
    assert_eq!(params.get_string("K"), Some("model.lib"));
    params.set("K", 3.0);
    assert_eq!(params.get("K"), Some(3.0));
    assert_eq!(params.get_string("K"), None);

    params.set_global("G", 4.0);
    params.set_global_string("G", "global.lib");
    assert_eq!(params.get("G"), None);
    assert_eq!(params.get_string("G"), Some("global.lib"));
    params.set_global("G", 5.0);
    assert_eq!(params.get("G"), Some(5.0));
    assert_eq!(params.get_string("G"), None);

    let legal_frequency_name = crate::netlist::Netlist::parse_with_options(
        "legal FREQUENCY user parameter\n\
         .PARAM PERIOD=2\n\
         .GLOBAL_PARAM FREQUENCY={1/PERIOD}\n\
         .END\n",
        crate::netlist::NetlistParseOptions {
            expression_dialect: ExpressionDialect::Xyce,
            ..crate::netlist::NetlistParseOptions::default()
        },
    )
    .expect("FREQUENCY is not a reserved Xyce special identifier");
    assert_eq!(legal_frequency_name.params.get("FREQUENCY"), Some(0.5));

    let reserved_hertz = crate::netlist::Netlist::parse_with_options(
        "reserved HERTZ global name\n.GLOBAL_PARAM HERTZ=1\n.END\n",
        crate::netlist::NetlistParseOptions {
            expression_dialect: ExpressionDialect::Xyce,
            ..crate::netlist::NetlistParseOptions::default()
        },
    )
    .expect_err("HERTZ is the canonical Xyce frequency special alias");
    assert!(
        reserved_hertz.to_string().contains("reserved"),
        "{reserved_hertz}"
    );
}

#[test]
fn xyce_runtime_specials_remain_live_through_ordinary_params_and_vm_context() {
    let netlist = crate::netlist::Netlist::parse_with_options(
        "runtime specials\n\
         .param LIVE={TIME+TEMP+VT+GMIN}\n\
         B1 1 0 V={LIVE}\n\
         .tran 1 1\n\
         .end\n",
        crate::netlist::NetlistParseOptions {
            expression_dialect: ExpressionDialect::Xyce,
            ..crate::netlist::NetlistParseOptions::default()
        },
    )
    .expect("Xyce runtime specials parse");
    let prepared = prepare_behavioral_expression("LIVE", &netlist.params).unwrap();
    assert!(behavioral_expression_references_runtime_quantity(&prepared));
    let ast = crate::expr::parse_expression_strict(&prepared).unwrap();
    let program = crate::expr::compile(&ast);
    let context = crate::expr::Context::transient(&[], &[], 2.0)
        .with_temperature(50.0)
        .with_gmin(1.0e-6)
        .with_expression_dialect(ExpressionDialect::Xyce);
    let actual = crate::expr::Vm::new().execute(&program, &context);
    let expected = 2.0
        + 50.0
        + crate::constants::thermal_voltage(crate::constants::celsius_to_kelvin(50.0))
        + 1.0e-6;
    assert!((actual - expected).abs() <= 1.0e-14, "{prepared}: {actual}");

    let delta_time = crate::netlist::Netlist::parse_with_options(
        "unsupported delta-time special\n.param LIVE={DT}\n.end\n",
        crate::netlist::NetlistParseOptions {
            expression_dialect: ExpressionDialect::Xyce,
            ..crate::netlist::NetlistParseOptions::default()
        },
    )
    .expect_err("DT must fail explicitly until the active timestep is supplied to expressions");
    assert!(
        delta_time.to_string().contains("Undefined parameter: DT"),
        "{delta_time}"
    );
}

#[test]
fn subcircuit_instance_runtime_argument_keeps_caller_lexical_binding() {
    let netlist = crate::netlist::Netlist::parse_with_options(
        "runtime instance arg\n\
         .param SCALE=2\n\
         .subckt S 1 0 PARAMS: GAIN=1\n\
         .param SCALE=9\n\
         BCHILD 1 0 V={GAIN}\n\
         .ends S\n\
         X1 1 0 S GAIN={SCALE*TIME}\n\
         .tran 1 1\n\
         .end\n",
        crate::netlist::NetlistParseOptions {
            expression_dialect: ExpressionDialect::Xyce,
            ..crate::netlist::NetlistParseOptions::default()
        },
    )
    .expect("runtime subcircuit argument parses");
    let flattened = crate::netlist::flatten_netlist(&netlist).expect("runtime argument flattens");
    let expression = flattened
        .iter()
        .find_map(|element| match &element.kind {
            crate::netlist::ElementKind::BehavioralVoltage { expression, .. }
                if element.name.to_ascii_uppercase().contains("BCHILD") =>
            {
                Some(expression)
            }
            _ => None,
        })
        .expect("flattened child expression");
    assert!(behavioral_expression_references_runtime_quantity(
        expression
    ));
    let ast = crate::expr::parse_expression_strict(expression).unwrap();
    let value = crate::expr::Vm::new().execute(
        &crate::expr::compile(&ast),
        &crate::expr::Context::transient(&[], &[], 3.0),
    );
    assert_eq!(value, 6.0, "caller SCALE=2 must be captured: {expression}");
}

#[test]
fn global_parameter_expression_validation_rejects_cycles_and_circuit_probes() {
    let mut cyclic = ParamContext::new();
    cyclic.define_global_expression("A", "B+1", Some(ComplexValue::from(1.0)));
    cyclic.define_global_expression("B", "A+1", Some(ComplexValue::from(2.0)));
    let cycle = validate_global_parameter_expressions(&cyclic)
        .expect_err("cyclic global parameters must fail");
    assert!(cycle.contains("cyclic .GLOBAL_PARAM dependency"), "{cycle}");

    let mut probed = ParamContext::new();
    probed.define_global_expression("A", "V(1)+1", None);
    let probe = validate_global_parameter_expressions(&probed)
        .expect_err("global parameters may not depend on circuit probes");
    assert!(probe.contains("may not reference node voltages"), "{probe}");
}

#[test]
fn parameter_circuit_probe_classifier_matches_xyce_classes_and_precedence() {
    for (expression, expected_kind, expected_reference) in [
        ("76k+v(3)", ParameterCircuitProbeKind::NodeVoltage, "V(3)"),
        ("v(2e+3)", ParameterCircuitProbeKind::NodeVoltage, "V(2E+3)"),
        (
            "76k+i(v2)",
            ParameterCircuitProbeKind::DeviceCurrent,
            "I(V2)",
        ),
        ("76k+i(c2)", ParameterCircuitProbeKind::LeadCurrent, "I(C2)"),
        (
            "i(X1:v2)",
            ParameterCircuitProbeKind::DeviceCurrent,
            "I(X1:V2)",
        ),
        (
            "i(X1:c2)",
            ParameterCircuitProbeKind::LeadCurrent,
            "I(X1:C2)",
        ),
        (
            "i(foo:V1)",
            ParameterCircuitProbeKind::LeadCurrent,
            "I(FOO:V1)",
        ),
        (
            "i(v1.p)",
            ParameterCircuitProbeKind::DeviceCurrent,
            "I(V1.P)",
        ),
        ("i(c1.p)", ParameterCircuitProbeKind::LeadCurrent, "I(C1.P)"),
    ] {
        assert_eq!(
            parameter_expression_circuit_probe(expression),
            Some(ParameterCircuitProbe {
                kind: expected_kind,
                reference: expected_reference.to_string(),
            }),
            "{expression}"
        );
    }

    for designator in ["v", "e", "H", "l"] {
        let expression = format!("i({designator}dev)");
        assert_eq!(
            parameter_expression_circuit_probe(&expression)
                .expect("branch-bearing device current is classified")
                .kind,
            ParameterCircuitProbeKind::DeviceCurrent,
            "{expression}"
        );
    }
    assert_eq!(
        parameter_expression_circuit_probe("i(Bdev)")
            .expect("behavioral-source current is classified")
            .kind,
        ParameterCircuitProbeKind::LeadCurrent,
        "Xyce's lead-current vector wins for B sources"
    );
    assert_eq!(
        parameter_expression_circuit_probe("v(1)+i(v2)+i(c2)"),
        Some(ParameterCircuitProbe {
            kind: ParameterCircuitProbeKind::LeadCurrent,
            reference: "I(C2)".to_string(),
        }),
        "Xyce diagnostic precedence is Lead > Device > Node"
    );
    assert_eq!(
        parameter_expression_circuit_probe("time+freq+temper"),
        None,
        "valid non-probe runtime symbols must not be over-classified"
    );
    for malformed in [
        "V()", "V(a,b,c)", "V(1+2)", "I()", "I(v1,v2)", "I(3)", "I(v1+v2)",
    ] {
        assert_eq!(
            parameter_expression_circuit_probe(malformed),
            None,
            "malformed probe syntax must retain ordinary parser error ordering: {malformed}"
        );
    }
}

#[test]
fn frequency_dependency_classifier_uses_expression_structure() {
    for expression in ["FREQ", "2*PI*HERTZ"] {
        assert!(
            behavioral_expression_references_frequency(expression),
            "{expression} contains an AC frequency symbol"
        );
    }
    for expression in ["5", "\"FREQ\"", "V(FREQ)", "I(HERTZ)"] {
        assert!(
            !behavioral_expression_references_frequency(expression),
            "{expression} does not use frequency as an expression value"
        );
    }

    let mut bound = ParamContext::new();
    bound.set("FREQ", 5.0);
    bound.set("HERTZ", 1_000.0);
    assert!(
        !behavioral_expression_references_unbound_frequency("FREQ+HERTZ", &bound),
        "explicit parameter bindings shadow runtime frequency spellings"
    );
    assert!(!behavioral_expression_references_frequency("FREQUENCY"));
    assert!(!behavioral_expression_references_frequency("F"));
}

#[test]
fn global_parameter_validation_accepts_static_statistical_projections() {
    let mut params = ParamContext::new();
    for (name, expression, value) in [
        ("PA", "AGAUSS(1,1,1)", 1.0),
        ("PB", "GAUSS(1,1,1)", 1.0),
        ("PC", "2*RAND()", 1.0),
        ("PD", "UNIF(1,1)", 1.0),
        ("PE", "AUNIF(1,1)", 1.0),
    ] {
        params.define_global_expression(name, expression, Some(ComplexValue::from(value)));
    }

    validate_global_parameter_expressions(&params)
        .expect("statically evaluated statistical globals must remain valid");
    for name in ["PA", "PB", "PC", "PD", "PE"] {
        assert_eq!(params.get(name), Some(1.0));
        let prepared = prepare_behavioral_expression(name, &params)
            .expect("static statistical global expands from its stored projection");
        let value = eval_expression(&prepared, &ParamContext::new())
            .expect("expanded projection remains a scalar expression");
        assert_eq!(value, 1.0, "{name} expanded as {prepared}");
    }
}

#[test]
fn parser_retains_dynamic_globals_and_static_numeric_projections() {
    let netlist = crate::netlist::Netlist::parse(
        "global expressions\n\
         .global_param x2={2+time*2}\n\
         .global_param p={1+x2}\n\
         .global_param static={2+3}\n\
         v1 1 0 1\n\
         r1 1 0 {p}\n\
         .tran 0 1\n\
         .end\n",
    )
    .expect("dynamic global-parameter deck parses");

    assert_eq!(netlist.params.get_global_expression("x2"), Some("2+time*2"));
    assert_eq!(netlist.params.get_global_expression("P"), Some("1+x2"));
    assert_eq!(netlist.params.get("static"), Some(5.0));
    assert_eq!(netlist.params.get_global_expression("STATIC"), Some("2+3"));
}

#[test]
fn parser_rejects_invalid_global_parameter_scopes_names_and_dependencies() {
    for (label, deck, expected) in [
        (
            "undefined",
            "bad global\n.global_param a={missing+1}\n.end\n",
            "Unable to resolve global parameter A",
        ),
        (
            "reserved",
            "bad global\n.global_param time=2\n.end\n",
            "reserved by the simulator",
        ),
        (
            "subcircuit",
            "bad global\n.subckt s 1 0\n.global_param a=2\nr1 1 0 1\n.ends\n.end\n",
            "only valid in the top-level",
        ),
    ] {
        let error = crate::netlist::Netlist::parse(deck)
            .expect_err(&format!("{label} global parameter must fail"));
        assert!(
            error.to_string().contains(expected),
            "unexpected {label} diagnostic: {error}"
        );
    }
}

#[test]
fn forward_declared_static_global_dependencies_flatten_for_scalar_devices() {
    let netlist = crate::netlist::Netlist::parse(
        "forward static globals\n\
         .global_param total={base+1}\n\
         .global_param base=2\n\
         ctop 1 0 {total}\n\
         x1 1 0 cell\n\
         .subckt cell p n\n\
         c1 p n {total}\n\
         .ends\n\
         .end\n",
    )
    .expect("forward global dependency parses");

    let flattened = crate::netlist::flatten_netlist(&netlist).expect("capacitor flattens");
    let capacitances: Vec<_> = flattened
        .iter()
        .filter_map(|element| match &element.kind {
            crate::netlist::ElementKind::Capacitor { value, .. } => Some(*value),
            _ => None,
        })
        .collect();

    assert_eq!(capacitances, vec![3.0, 3.0]);
}

#[test]
fn behavioral_preparation_polls_abort_inside_one_large_expression() {
    let expression = (0..4096)
        .map(|index| format!("TIME+{index}"))
        .collect::<Vec<_>>()
        .join("+");
    let abort = crate::abort_signal::CountingAbort::new(8);
    let error = prepare_behavioral_expression_with_abort(&expression, &ParamContext::new(), &abort)
        .expect_err("large single-expression preparation must be cancellable");
    assert_eq!(error, BehavioralPreparationError::Aborted);
    assert!(
        abort.count() >= 9,
        "abort was not polled during preparation"
    );
}

#[test]
fn statistical_dependencies_follow_function_captures_and_formal_scopes() {
    let mut ctx = ParamContext::new();
    ctx.set("rv", 100.0);
    ctx.mark_spectre_statistical_parameter("rv");
    ctx.define_function("hidden", vec!["x".into()], "rv*x");
    ctx.define_function("nested", vec!["x".into()], "hidden(x)+1");
    ctx.define_function("shadow", vec!["rv".into()], "rv*2");
    ctx.define_function("wrapper", vec!["rv".into()], "hidden(rv)");
    ctx.define_function("rv", vec!["x".into()], "x*2");
    ctx.define_function("recursive", vec!["x".into()], "recursive(x)");
    for (expression, expected) in [
        ("RV+1", true),
        ("hidden(2)", true),
        ("nested(3)", true),
        ("R1 out 0 {nested(3)}", true),
        ("DC {hidden(1)} AC 1", true),
        ("shadow(3)", false),
        ("wrapper(3)", true),
        ("rv(3)", false),
        ("recursive(3)", false),
        ("\"rv hidden(2)\"", false),
        ("irrelevant_rv_suffix+3", false),
    ] {
        assert_eq!(
            ctx.expression_references_spectre_statistics(expression),
            expected,
            "{expression}"
        );
    }
    for name in ["#capture", "@capture", "`capture", "$capture"] {
        ctx.define_function(name, vec!["x".into()], "nested(x)");
        assert!(ctx.expression_references_spectre_statistics(&format!("{name}(2)")));
    }
}

/// What says how far an expression moves the stream agrees with the move
/// evaluating it makes, and says nothing where its parameters decide.
#[test]
fn fixed_stream_steps_are_the_steps_evaluating_takes() {
    for (expression, fixed) in [
        ("2*w+sqrt(l*w)", true),
        ("4n*t+sw*agauss(0,1.0,1)*(4n*(s/sqrt(l*w)))", true),
        ("-gauss(1,0.1)+AGAUSS(0,1,3)**2 && w", true),
        ("1+gauss(0.1)", true),
        ("agauss(0,1,0)", false),
        ("agauss(0,w,1)", false),
        ("if(w>1,agauss(0,1,1),0)", false),
        ("sqrt(agauss(5,0.1,1))", false),
        ("w+unif(1,0.1)", false),
        ("limit(1,0.1)", false),
    ] {
        let mut ctx = ParamContext::new();
        for name in ["w", "l", "t", "s", "sw"] {
            ctx.set(name, 2.0);
        }
        let steps = super::eval::fixed_stream_steps(&parse_expression(expression).unwrap());
        assert_eq!(steps.is_some(), fixed, "{expression}");
        if let Some(steps) = steps {
            let before = ctx.statistical_draw_count();
            eval_expression_complex(expression, &ctx).unwrap();
            assert_eq!(ctx.statistical_draw_count() - before, steps, "{expression}");
        }
    }
}

#[test]
fn statistical_captures_preserve_binding_versions_complex_semantics_and_draws() {
    let mut ctx = ParamContext::new();
    ctx.set_expression_dialect(ExpressionDialect::Xyce);
    ctx.set_random_seed(41);
    ctx.set_spectre_statistical_parameters(["RV".into()]);
    ctx.set("RV", 100.0);
    ctx.set("offset", 10.0);
    ctx.set("negative", -1.0);
    ctx.set_complex("z", ComplexValue::new(3.0, 4.0));
    ctx.define_function("f", vec!["x".into()], "x+offset");
    let bind = |ctx: &mut ParamContext, name: &str, expression: &str| {
        let capture = ctx
            .capture_statistical_parameter_expression(expression)
            .unwrap();
        let nominal = eval_expression_complex(expression, ctx).unwrap();
        ctx.set_complex(name, nominal);
        ctx.retain_statistical_parameter_capture(name, capture);
        nominal
    };
    let original = bind(
        &mut ctx,
        "a",
        "f(rv)+img(sqrt(negative))+img(z)+agauss(0,1,1)",
    );
    bind(&mut ctx, "b", "a*2");
    ctx.set("a", 7.0);
    ctx.set("offset", 900.0);
    ctx.set("negative", 1.0);
    ctx.set_complex("z", ComplexValue::new(0.0, 0.0));
    ctx.define_function("f", vec!["x".into()], "2*x");
    ctx.set("RV", 200.0);
    let expected_next_draw = ctx.isolated_random_clone().random().next_uniform();
    assert_eq!(
        ctx.checkpoint_semantic_snapshot(),
        ctx.clone().checkpoint_semantic_snapshot()
    );
    ctx.materialize_statistical_parameter_captures().unwrap();
    let expected = 2.0 * (original.re + 100.0);
    assert!((ctx.get("b").unwrap() / expected - 1.0).abs() < 1e-14);
    assert_eq!(ctx.get("a"), Some(7.0));
    assert_eq!(ctx.get_complex("b").unwrap().im, 0.0);
    assert_eq!(ctx.random().next_uniform(), expected_next_draw);
}

#[test]
fn polynomial_preparation_can_be_cancelled_before_lowering_finishes() {
    let expression = format!("POLY(1) TIME {}", "0 ".repeat(4096));
    let abort = CountingAbort::new(8);
    let error = prepare_behavioral_expression_with_abort(&expression, &ParamContext::new(), &abort)
        .expect_err("polynomial tokenization must poll cancellation");
    assert_eq!(error, BehavioralPreparationError::Aborted);
    assert_eq!(abort.count(), 9);
}

#[test]
fn prepared_host_bindings_reach_shared_function_bodies_and_remain_lazy() {
    let mut ctx = ParamContext::new();
    ctx.define_function("choose", vec!["X".into()], "IF(X,HOST(),0)");
    let mut bound_calls = 0;
    let expression = parse_expression("choose(0)+choose(1)").unwrap();
    let mut prepared = PreparedExpression::compile_with_bindings(
        &expression,
        &ctx,
        &std::collections::HashSet::new(),
        &mut |node| {
            if matches!(node, Expr::FnCall { name, .. } if name == "HOST") {
                bound_calls += 1;
                // A typed host binding cannot be captured by a formal with the
                // same spelling. Production measurement keys also use NUL.
                Ok(Some("X".to_owned()))
            } else {
                Ok(None)
            }
        },
    )
    .unwrap();
    assert_eq!(
        bound_calls, 1,
        "shared bodies must not expand at every call"
    );
    let mut reads = 0;
    let value = prepared
        .evaluate_with(&ctx, &mut |name| {
            assert_eq!(name, "X");
            reads += 1;
            Ok(Some(7.0.into()))
        })
        .unwrap();
    assert_eq!(value, 7.0.into());
    assert_eq!(reads, 1, "the unused branch must not read the host");
}

#[test]
fn host_binding_errors_inside_user_functions_propagate_from_compilation() {
    let mut ctx = ParamContext::new();
    ctx.define_function("outer", vec![], "HOST()");
    let error = PreparedExpression::compile_with_bindings(
        &parse_expression("outer()").unwrap(),
        &ctx,
        &std::collections::HashSet::new(),
        &mut |node| {
            if matches!(node, Expr::FnCall { name, .. } if name == "HOST") {
                Err(ExprError::InvalidArgument(
                    "host compilation cancelled".to_owned(),
                ))
            } else {
                Ok(None)
            }
        },
    )
    .unwrap_err();
    assert_eq!(
        error,
        ExprError::InvalidArgument("host compilation cancelled".to_owned())
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn prepared_deep_function_graph_uses_bounded_native_stack() {
    std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(|| {
            let mut ctx = ParamContext::new();
            ctx.define_function("F0", vec!["X".to_owned()], "X");
            for index in 1..2048 {
                ctx.define_function(
                    &format!("F{index}"),
                    vec!["X".to_owned()],
                    &format!("F{}(X)+1", index - 1),
                );
            }
            let mut prepared =
                PreparedExpression::compile(&parse_expression("F2047(1)").unwrap(), &ctx).unwrap();
            let value = prepared.evaluate_with(&ctx, &mut |_| Ok(None)).unwrap();
            assert_eq!(value, 2048.0.into());
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn prepared_recursive_function_graph_keeps_distinct_call_scopes() {
    let mut ctx = ParamContext::new();
    ctx.define_function("F", vec!["X".to_owned()], "IF(X<=0,0,G(X-1)+1)");
    ctx.define_function("G", vec!["X".to_owned()], "F(X)");
    let mut prepared =
        PreparedExpression::compile(&parse_expression("F(5)+G(3)").unwrap(), &ctx).unwrap();
    assert_eq!(
        prepared.evaluate_with(&ctx, &mut |_| Ok(None)).unwrap(),
        8.0.into()
    );
}

#[test]
fn prepared_cancellation_bounds_literal_function_work_and_allows_reuse() {
    let mut ctx = ParamContext::new();
    ctx.set("DEPTH", 14.0);
    ctx.define_function(
        "WORK",
        vec!["X".to_owned()],
        "IF(X<=0,1,WORK(X-1)+WORK(X-1))",
    );
    let mut prepared =
        PreparedExpression::compile(&parse_expression("WORK(DEPTH)").unwrap(), &ctx).unwrap();
    let abort = crate::abort_signal::CountingAbort::new(128);
    assert!(matches!(
        prepared.evaluate_with_abort(&ctx, &mut |_| Ok(None), &abort),
        Err(ExpressionEvaluationError::Aborted)
    ));
    assert_eq!(abort.count(), 129);
    assert_eq!(abort.polls_after_abort(), 0);
    ctx.set("DEPTH", 2.0);
    assert_eq!(
        prepared
            .evaluate_with_abort(&ctx, &mut |_| Ok(None), &crate::NoAbort)
            .unwrap(),
        4.0.into()
    );
}

#[test]
fn prepared_cancellation_precedes_random_draws_and_preserves_expression_errors() {
    let ctx = ParamContext::new();
    let fresh = ParamContext::new();
    let mut prepared =
        PreparedExpression::compile(&parse_expression("RAND()").unwrap(), &ctx).unwrap();
    let abort = crate::abort_signal::CountingAbort::new(0);
    assert!(matches!(
        prepared.evaluate_with_abort(&ctx, &mut |_| Ok(None), &abort),
        Err(ExpressionEvaluationError::Aborted)
    ));
    assert_eq!(ctx.random().next_uniform(), fresh.random().next_uniform());
    let mut invalid = PreparedExpression::compile(&parse_expression("1/0").unwrap(), &ctx).unwrap();
    assert!(matches!(
        invalid.evaluate_with_abort(&ctx, &mut |_| Ok(None), &crate::NoAbort),
        Err(ExpressionEvaluationError::Expression(
            ExprError::DivisionByZero
        ))
    ));
}

#[test]
fn parameter_binding_cancels_both_value_and_derivative_evaluation() {
    for directions in [false, true] {
        let mut ctx = ParamContext::new();
        ctx.set("DEPTH", 14.0);
        ctx.define_function("F0", Vec::new(), "1");
        for index in 1..=14 {
            ctx.define_function(
                &format!("F{index}"),
                Vec::new(),
                &format!("F{}()+F{}()", index - 1, index - 1),
            );
        }
        ctx.define_function("WORK", vec!["X".into()], "IF(X>2,F14(),X+X)");
        if directions {
            ctx.seed_parameter_direction("DEPTH", false);
        }
        let abort = crate::abort_signal::CountingAbort::new(128);
        assert!(matches!(
            ctx.evaluate_parameter_binding_with_abort("WORK(DEPTH)", &abort),
            Err(ExpressionEvaluationError::Aborted)
        ));
        assert_eq!(abort.count(), 129);
        assert_eq!(abort.polls_after_abort(), 0);
        // A cancelled evaluation does not leave function argument bindings on
        // a subsequent call, with or without the derivative kernel.
        ctx.set("DEPTH", 2.0);
        assert_eq!(
            ctx.evaluate_parameter_binding("WORK(DEPTH)").unwrap().0,
            4.0.into()
        );
    }
}

#[test]
fn deferred_parameter_resolution_cancels_after_a_missing_dependency_resumes() {
    let mut ctx = ParamContext::new();
    ctx.define_function("WORK", vec!["X".into()], "IF(X<=0,1,WORK(X-1)+WORK(X-1))");
    ctx.define_parameter_expression("DEPTH", "14", None);
    ctx.define_parameter_expression("EXPENSIVE", "WORK(DEPTH)", None);
    let mut resolver = ParameterResolver::default();
    let abort = crate::abort_signal::CountingAbort::new(128);
    assert!(matches!(
        resolver.resolve("EXPENSIVE", "WORK(DEPTH)", &ctx, &abort),
        Err(ParameterResolutionError::Aborted)
    ));
    assert_eq!(abort.count(), 129);
    assert_eq!(abort.polls_after_abort(), 0);
}

#[test]
fn control_quoted_vectors_preserve_regular_strings_and_ternary_separators() {
    let abort = crate::abort_signal::NoAbort;
    let mut variables = ParamContext::new();
    variables.set("PARAM:P", 3.0);
    variables.set("A", 4.0);
    variables.set("B", 5.0);
    for (source, expected) in [
        (r#""PARAM:p""#, 3.0),
        (r#"1?"PARAM:p":B"#, 3.0),
        ("1?A:B", 4.0),
        ("0?A:B", 5.0),
    ] {
        let expression = parse_control_expression_with_abort(source, &abort).unwrap();
        assert_eq!(
            evaluate_complex(&expression, &variables).unwrap(),
            expected.into()
        );
    }
    assert!(matches!(
        parse_expression(r#""PARAM:p""#).unwrap(),
        Expr::StringLiteral(_)
    ));
    assert!(parse_control_expression_with_abort("A B", &abort).is_err());
    let abort = crate::abort_signal::CountingAbort::new(8);
    assert!(matches!(
        parse_control_expression_with_abort(&format!("\"{}\"", "p".repeat(1024)), &abort),
        Err(ParseExpressionWithAbortError::Aborted)
    ));
}

/// ngspice indexes a control vector as `x[i]` or `x[lo,hi]`, binding tighter
/// than `^` (frontend/parse-bison.y:93). Only control expressions read
/// brackets so; any other expression parses `a[1]` as before.
#[test]
fn control_expressions_index_operands_and_other_expressions_do_not() {
    let abort = crate::abort_signal::NoAbort;
    let parse = |source: &str| {
        format!(
            "{:?}",
            parse_control_expression_with_abort(source, &abort).unwrap()
        )
    };
    let index = |args: Vec<Expr>| {
        format!(
            "{:?}",
            Expr::FnCall {
                name: "[]".into(),
                args
            }
        )
    };
    let x = || Expr::Param("X".into());
    assert_eq!(parse("x[2]"), index(vec![x(), Expr::Number(2.0)]));
    assert_eq!(
        parse("x[1, n]"),
        index(vec![x(), Expr::Number(1.0), Expr::Param("N".into())])
    );
    let indexed = Expr::FnCall {
        name: "[]".into(),
        args: vec![x(), Expr::Number(1.0)],
    };
    let squared = Expr::BinOp {
        op: BinOpKind::Pow,
        left: Box::new(indexed),
        right: Box::new(Expr::Number(2.0)),
    };
    assert_eq!(
        parse("-x[1]^2"),
        format!(
            "{:?}",
            Expr::UnaryOp {
                op: UnaryOpKind::Neg,
                operand: Box::new(squared),
            }
        )
    );
    let probe = parse_control_expression_with_abort("v(out)", &abort).unwrap();
    assert_eq!(parse("v(out)[3]"), index(vec![probe, Expr::Number(3.0)]));
    assert_eq!(
        parse("@m1[gm]"),
        format!("{:?}", Expr::Param("@M1[gm]".into()))
    );
    assert!(parse_control_expression_with_abort("x[1", &abort).is_err());
    assert_eq!(
        parse_expression("a[1]").unwrap_err(),
        ExprError::TrailingInput("[1]".into())
    );
    assert_eq!(
        parse_expression("2*a[b]").unwrap_err(),
        ExprError::TrailingInput("[b]".into())
    );
}

/// ngspice's control lexer reads `gt lt ge le ne eq and or not` as
/// operators when an operator character, a blank or the end follows them
/// (frontend/parse.c:785); other expressions keep them as names.
#[test]
fn control_expressions_read_ngspice_word_operators() {
    let abort = crate::abort_signal::NoAbort;
    let mut variables = ParamContext::new();
    variables.set("A", 3.0);
    variables.set("ORDER", 2.0);
    let value = |source: &str| {
        let expression = parse_control_expression_with_abort(source, &abort).unwrap();
        evaluate_complex(&expression, &variables).unwrap().re
    };
    for (source, expected) in [
        ("a eq 3", 1.0),
        ("a EQ 2", 0.0),
        ("a ne 2", 1.0),
        ("a gt 2 and a lt 4", 1.0),
        ("a ge 4 or a le 3", 1.0),
        ("not(a eq 3)", 0.0),
        ("not a eq 2", 0.0),
        ("not a - 3", 1.0),
        ("a eq(3)", 1.0),
        ("order*2", 4.0),
    ] {
        assert_eq!(value(source), expected, "{source}");
    }
    assert!(parse_control_expression_with_abort("a eq", &abort).is_err());
    // ngspice's comma makes a complex number (cmath3.c:95 cx_comma).
    let complex = |source: &str| {
        let expression = parse_control_expression_with_abort(source, &abort).unwrap();
        evaluate_complex(&expression, &variables).unwrap()
    };
    assert_eq!(complex("(0,2) * 3"), ComplexValue::new(0.0, 6.0));
    assert_eq!(complex("(a, a+1)"), ComplexValue::new(3.0, 4.0));
    assert_eq!(complex("((1,2), (3,4))"), ComplexValue::new(5.0, 5.0));
    assert!(parse_expression("(0,2)").is_err());
    assert_eq!(
        parse_expression("a eq 3").unwrap_err(),
        ExprError::TrailingInput("eq 3".into())
    );
}

#[test]
fn output_operands_recognize_device_parameters_without_changing_ternary_syntax() {
    let ctx = ParamContext::new();
    let text = "enable?yes:no";
    let Expr::FnCall { name, args } = ctx.parse_output_operand(text).unwrap() else {
        panic!("expected a conditional");
    };
    assert_eq!(name, "IF");
    assert!(matches!(
        args.as_slice(),
        [Expr::Param(c), Expr::Param(a), Expr::Param(b)]
            if c == "ENABLE" && a == "YES" && b == "NO"
    ));
    assert!(ctx.parse_expression("r1:R").is_err());
    assert!(matches!(
        ctx.parse_output_operand("r1:ReSiStAnCe").unwrap(),
        Expr::Param(name) if name == "R1:ReSiStAnCe"
    ));
}

#[test]
fn xyce_expressions_read_a_colon_inside_a_name_as_part_of_it() {
    // Xyce's lexer (ExpressionLexer.l ID) takes ':' into a name, so
    // {X1:R1:R*2} names the device parameter X1:R1:R; a ternary's ':' needs
    // whitespace before it, and a number cannot start a name.
    let abort = crate::abort_signal::NoAbort;
    let mut variables = ParamContext::new();
    variables.set("X1:R1:R", 3.0);
    variables.set("A", 4.0);
    variables.set("B", 5.0);
    for (source, expected) in [
        ("X1:R1:R*2", 6.0),
        ("1 ? A : B", 4.0),
        ("0?1:2", 2.0),
        ("0 ? A :B", 5.0),
    ] {
        let expression = parse_xyce_expression_with_abort(source, &abort).unwrap();
        assert_eq!(
            evaluate_complex(&expression, &variables).unwrap(),
            expected.into(),
            "{source}"
        );
    }
    // Every other dialect keeps the ternary reading.
    assert!(parse_expression("X1:R1:R*2").is_err());
    assert_eq!(
        evaluate_complex(&parse_expression("1?A:B").unwrap(), &variables).unwrap(),
        4.0.into()
    );
}

#[test]
fn model_temperature_dependency_inspection_visits_function_graph_once() {
    use crate::abort_signal::CountingAbort;
    let mut context = ParamContext::new();
    context.define_function("f0", vec![], "1");
    for index in 1..=30 {
        context.define_function(
            &format!("f{index}"),
            vec![],
            &format!("f{}()+f{}()", index - 1, index - 1),
        );
    }
    let abort = CountingAbort::new(128);
    assert!(
        !context
            .model_expression_references_temperature_with_abort("f30()", &abort)
            .unwrap()
    );
    assert!(abort.count() < 128);
}

#[test]
fn model_temperature_dependency_inspection_cancels_without_sampling() {
    use crate::abort_signal::{CountingAbort, NoAbort};
    let mut context = ParamContext::new();
    context.define_function("thermal", vec![], "rand()+TEMP");
    assert!(
        context
            .model_expression_references_temperature_with_abort("thermal()", &NoAbort)
            .unwrap()
    );
    assert_eq!(
        context.random().next_uniform(),
        RandomState::default().next_uniform()
    );
    let abort = CountingAbort::new(1);
    assert!(matches!(
        context.model_expression_references_temperature_with_abort("thermal()", &abort),
        Err(BehavioralPreparationError::Aborted)
    ));
    assert_eq!(abort.polls_after_abort(), 0);
}

/// A quoted string in an expression runs to the next quote with nothing
/// escaped, as the deck lexer reads one: a Windows path keeps its separators,
/// a trailing one included.
#[test]
fn an_expression_string_keeps_its_backslashes() {
    for (source, expected) in [
        (r#""C:\data\wave.tbl""#, r"C:\data\wave.tbl"),
        (r#""\\server\share\t.tbl""#, r"\\server\share\t.tbl"),
        (r#""data\""#, r"data\"),
    ] {
        match parse_expression(source) {
            Ok(Expr::StringLiteral(value)) => assert_eq!(value, expected, "{source}"),
            other => panic!("{source} parsed as {other:?}"),
        }
    }
}

#[test]
fn an_observed_parameter_reaches_the_cards_and_instances_that_read_it() {
    use crate::netlist::NetlistParseOptions;
    use crate::netlist::parser::{
        ParameterOverride, parse_netlist_with_parameter_overrides_and_abort,
    };
    let source = "reach\n.param a=1 c=3\n.param b={a*2}\nV1 1 0 {a}\nR1 1 0 {b}\nR2 1 0 {c}\n\
        .subckt load n r=1\nR1 n 0 {r}\n.ends\nX1 1 load r={a}\nX2 1 load r={c}\n.end\n";
    let mut parsed = parse_netlist_with_parameter_overrides_and_abort(
        source,
        NetlistParseOptions::default(),
        &[ParameterOverride {
            name: "A".to_owned(),
            value: 1.0,
            global: false,
            direction: false,
            reach: true,
        }],
        &crate::abort_signal::NoAbort,
    )
    .unwrap();
    crate::netlist::flatten_netlist(&parsed).unwrap();
    let reach = parsed.params.end_parameter_reach().expect("observed");
    assert!(
        reach.is_complete(),
        "{:?} {:?}",
        reach.unattributed,
        reach.refusals
    );
    let mut cards = Vec::new();
    let mut elements = Vec::new();
    for site in &reach.sites {
        match site {
            ParameterReachSite::Card { head, .. } => cards.push(head.as_str()),
            ParameterReachSite::Element { path, .. } => elements.push(path.as_str()),
            ParameterReachSite::Model { .. } => {}
        }
    }
    for card in [".PARAM", "V1", "R1"] {
        assert!(
            cards.contains(&card),
            "{card} read the parameter: {cards:?}"
        );
    }
    assert!(elements.contains(&"X1"), "X1 reads it: {elements:?}");
    for unreached in ["R2", "X2"] {
        assert!(
            !cards.contains(&unreached) && !elements.contains(&unreached),
            "{unreached} reads no carrying binding: {cards:?} {elements:?}"
        );
    }
}

/// Every call has arguments of its own, a call inside an argument of a call of
/// the same function included, in both evaluators. The values are the sums
/// worked out by hand, and those of QSPICE and ngspice.
#[test]
fn a_function_called_in_its_own_argument_keeps_each_call_s_arguments() {
    let mut ctx = ParamContext::new();
    ctx.set("D", 1.0);
    ctx.define_function("INC", vec!["Y".to_owned()], "y+1");
    ctx.define_function("SQ", vec!["Y".to_owned()], "y*y");
    ctx.define_function("LESS", vec!["A".to_owned(), "B".to_owned()], "a-b");
    ctx.define_function("TWICE", vec!["Y".to_owned()], "inc(inc(y))*y");
    for (expression, expected) in [
        ("inc(inc(D))", 3.0),
        ("inc(inc(inc(D)))", 4.0),
        ("sq(inc(sq(2)))", 25.0),
        ("less(less(9,2),less(3,1))", 5.0),
        ("less(1,less(inc(2),less(5,4)))", -1.0),
        ("twice(twice(1))", 15.0),
        ("inc(D)+inc(2)", 5.0),
    ] {
        let parsed = parse_expression(expression).unwrap();
        assert_eq!(evaluate(&parsed, &ctx).unwrap(), expected, "{expression}");
        assert_eq!(
            PreparedExpression::compile(&parsed, &ctx)
                .unwrap()
                .evaluate_with(&ctx, &mut |_| Ok(None))
                .unwrap(),
            expected.into(),
            "{expression}, compiled"
        );
    }
}

/// A formal read again in one call reuses its argument's value: nested calls
/// that each read their formal twice cost one argument read per call, where
/// reading the argument again per read doubled the work per level.
#[test]
fn a_formal_read_again_reuses_its_argument() {
    use crate::expr::Derivative;
    let mut ctx = ParamContext::new();
    ctx.define_function("TWICE", vec!["X".to_owned()], "X+X");
    ctx.define_function("SQUARE", vec!["X".to_owned()], "X*X");
    let nested = (0..24).fold("P".to_owned(), |inner, _| format!("TWICE({inner})"));
    let mut prepared =
        PreparedExpression::compile(&parse_expression(&nested).unwrap(), &ctx).unwrap();
    let mut reads = 0usize;
    let value = prepared
        .evaluate_with(&ctx, &mut |name| {
            assert_eq!(name, "P");
            reads += 1;
            Ok(Some(1.5.into()))
        })
        .unwrap();
    assert_eq!(value, ComplexValue::from(1.5 * f64::from(1 << 24)));
    assert_eq!(reads, 1);

    // A derivative read with the argument is reused with it.
    let mut prepared =
        PreparedExpression::compile(&parse_expression("SQUARE(SQUARE(P))").unwrap(), &ctx).unwrap();
    let (value, direction) = prepared
        .evaluate_scalar_direction_with(&ctx, &mut |name| {
            assert_eq!(name, "P");
            Ok(Some((2.0.into(), Derivative::from(1.0))))
        })
        .unwrap();
    assert_eq!(value, 16.0);
    assert_eq!(direction.binary64(), 32.0);
}

/// An output expression reads each `.FUNC` body once and calls it by
/// reference, with the value the calls written out give; where the deck
/// binds probe operands, each binding of a function reads its own instance.
#[test]
fn an_output_expression_calls_each_function_body_by_reference() {
    use crate::abort_signal::NoAbort;
    let mut ctx = ParamContext::new();
    ctx.set_function_probe_operands(FunctionProbeOperands::Literal);
    ctx.define_function("leaf", vec!["a".into(), "b".into()], "a < b ? a : b");
    ctx.define_function("mid", vec!["a".into(), "b".into()], "leaf(a,b)+leaf(b,a)");
    ctx.define_function("top", vec!["a".into()], "mid(a,a+mid(a,1))");
    let text = "top(p)+leaf(1,2)";
    let output = OutputExpression::parse(text, &ctx, &NoAbort).unwrap();
    let keys = output
        .instances()
        .iter()
        .map(FunctionInstance::key)
        .collect::<Vec<_>>();
    assert_eq!(keys, ["TOP", "MID", "LEAF"]);
    let resolve = |name: &str| Ok((name == "P").then(|| ComplexValue::from(3.0)));
    let value = PreparedExpression::compile_output(
        output.root(),
        &output,
        &ctx,
        &std::collections::HashSet::new(),
        &mut |_| Ok(None),
    )
    .unwrap()
    .evaluate_with(&ctx, &mut |name| resolve(name))
    .unwrap();
    let written_out = expand_output_user_functions(text, &ctx).unwrap();
    let expected = PreparedExpression::compile(&parse_expression(&written_out).unwrap(), &ctx)
        .unwrap()
        .evaluate_with(&ctx, &mut |name| resolve(name))
        .unwrap();
    assert_eq!(value, expected);

    ctx.define_function("loop", vec!["x".into()], "loop(x)");
    ctx.define_function("broken", vec![], "(");
    for (text, message) in [
        ("leaf(1)", "Function 'LEAF' expects 2 args but got 1"),
        ("loop(1)", "Detected recursive .FUNC expansion for 'LOOP'"),
        ("broken()", "Failed to parse .FUNC BROKEN body '('"),
    ] {
        match OutputExpression::parse(text, &ctx, &NoAbort) {
            Err(OutputExpressionError::Semantic(detail)) => {
                assert!(detail.starts_with(message), "{text}: {detail}");
            }
            other => panic!("{text} read as {other:?}"),
        }
    }

    let mut ctx = ParamContext::new();
    ctx.set("p", 3.0);
    ctx.define_function("fv", vec!["x".to_string()], "v(x)*2");
    ctx.define_function("fn", vec!["x".to_string()], "fv(x)+1");
    let output = OutputExpression::parse("fn(n1)+fn(p)+fv(n1)", &ctx, &NoAbort).unwrap();
    let keys = output
        .instances()
        .iter()
        .map(FunctionInstance::key)
        .collect::<Vec<_>>();
    assert_eq!(keys, ["FN(N1)", "FV(N1)", "FN(3)", "FV(3)"]);
    let bound = output.instance("FV(3)").unwrap();
    assert_eq!(bound.probe_binding("x"), Some("3"));
    assert_eq!(serialize_bound_body(bound.body()), "V(3)*2");
    match OutputExpression::parse("fn(1+2)", &ctx, &NoAbort) {
        Err(OutputExpressionError::Semantic(detail)) => assert!(
            detail.starts_with(".FUNC FV reads its argument 'X' as a node or device name in V(X)")
                && detail.contains("which names neither"),
            "{detail}"
        ),
        other => panic!("fn(1+2) read as {other:?}"),
    }
}

fn serialize_bound_body(body: &Expr) -> String {
    match body {
        Expr::BinOp {
            op: BinOpKind::Mul,
            left,
            right,
        } => match (left.as_ref(), right.as_ref()) {
            (Expr::FnCall { name, args }, Expr::Number(factor)) => match args.as_slice() {
                [Expr::Param(node)] => format!("{name}({node})*{factor}"),
                _ => format!("{body:?}"),
            },
            _ => format!("{body:?}"),
        },
        _ => format!("{body:?}"),
    }
}
