use rspice_core::netlist::expr::{ExprError, ParamContext, eval_expression_complex};

/// A function that calls itself ends where its own condition does:
/// `F(2) = 2*F(1) = 4*F(0) = 4`.
#[test]
fn a_function_that_calls_itself_ends_where_its_condition_does() {
    let mut context = ParamContext::new();
    context.define_function("F", vec!["X".into()], "IF(X<=0,1,F(X-1)+F(X-1))");
    assert_eq!(
        eval_expression_complex("F(2)", &context).unwrap(),
        4.0.into()
    );
}

#[test]
fn endless_function_calls_report_errors_without_growing_the_evaluator_stack() {
    for (name, body, expression) in [("F", "X+F(X)", "F(1)"), ("G", "X+F(X)", "G(1)")] {
        let mut context = ParamContext::new();
        context.define_function("F", vec!["X".into()], "X+G(X)");
        context.define_function(name, vec!["X".into()], body);
        let error = eval_expression_complex(expression, &context).unwrap_err();
        assert!(
            matches!(&error, ExprError::InvalidArgument(message) if message.contains("function nesting exceeds maximum depth")),
            "{expression}: {error}"
        );
        // A failed evaluation cannot leave argument bindings on the context.
        context.define_function("F", vec!["X".into()], "X+1");
        assert_eq!(
            eval_expression_complex("F(2)", &context).unwrap(),
            3.0.into()
        );
    }
}
