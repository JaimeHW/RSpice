//! Solver equations for Laplace filters with a pole at the origin.
//! Their equilibrium is undefined in isolation but can be fixed by
//! feedback through the surrounding circuit, even outside the module.

use super::*;
use crate::laplace::{StateSpaceFilter, laplace_roots_to_polynomial};

// Use the same ascending coefficients as the ordinary filter converter,
// after replication and instance specialization. Leave invalid vectors
// to that converter for the original source diagnostic.
fn polynomial(argument: &Expression, roots: bool) -> Option<Vec<f64>> {
    if roots && matches!(argument, Expression::NullArgument(_)) {
        return Some(vec![1.0]);
    }
    let Expression::ArrayLiteral(array) = argument else {
        return None;
    };
    let values = array
        .elements
        .iter()
        .map(|element| match element {
            ArrayLiteralElement::Value(Expression::Number(n)) => Some(n.value),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    if values.is_empty() {
        return None;
    }
    if !roots {
        return Some(values);
    }
    if !values.len().is_multiple_of(2) {
        return None;
    }
    let pairs = values
        .chunks_exact(2)
        .map(|pair| (pair[0], pair[1]))
        .collect::<Vec<_>>();
    laplace_roots_to_polynomial(&pairs).ok()
}

impl SemanticAnalyzer {
    pub(super) fn may_have_origin_pole(&self, call: &CallExpr) -> bool {
        if !matches!(
            call.name.as_str(),
            "laplace_nd" | "laplace_np" | "laplace_zd" | "laplace_zp"
        ) || self.user_function_for_call(call).is_some()
        {
            return false;
        }
        // Borrow the ordinary expression tree for a fixed, nonzero d0.
        if call.name.ends_with('d')
            && let Some(Expression::ArrayLiteral(a)) = call.args.get(2)
            && let Some(ArrayLiteralElement::Value(Expression::Number(n))) = a.elements.first()
        {
            return n.value == 0.0;
        }
        true
    }

    pub(super) fn materialize_implicit_laplace(
        &mut self,
        call: &CallExpr,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<Option<Expression>> {
        self.validate_builtin_call_arity(call)?;
        self.validate_null_arguments(call)?;
        self.validate_filter_vector_operands(call)?;
        let mut call =
            self.freeze_laplace_coefficients(self.materialize_filter_call_replication(call)?)?;
        let Some(mut denominator) = call
            .args
            .get(2)
            .and_then(|arg| polynomial(arg, call.name.ends_with('p')))
        else {
            return Ok(None);
        };
        if denominator[0] != 0.0 || denominator.iter().all(|&v| v == 0.0) {
            return Ok(None);
        }
        let Some(mut numerator) = polynomial(&call.args[1], call.name.starts_with("laplace_z"))
        else {
            return Ok(None);
        };
        let span = call.span;
        self.validate_stateful_analog_operator_placement(&call.name, span)?;
        // An exact common power must not leave an unobservable free state.
        // A small finite coefficient is never treated as zero.
        if numerator.iter().all(|&v| v == 0.0) {
            numerator = vec![0.0];
            denominator = vec![1.0];
        } else {
            let common = numerator
                .iter()
                .zip(&denominator)
                .take_while(|(n, d)| **n == 0.0 && **d == 0.0)
                .count();
            numerator.drain(..common);
            denominator.drain(..common);
        }
        if denominator[0] != 0.0 {
            let vector = |values: &[f64]| {
                Expression::ArrayLiteral(ArrayLiteralExpr {
                    elements: values
                        .iter()
                        .map(|&v| ArrayLiteralElement::Value(Self::number_expr(v, span)))
                        .collect(),
                    assignment_pattern: true,
                    span,
                })
            };
            call.name = "laplace_nd".into();
            call.args[0] = self.materialize_output_function_calls(&call.args[0], module, sink)?;
            call.args[1] = vector(&numerator);
            call.args[2] = vector(&denominator);
            return Ok(Some(Expression::Call(call)));
        }
        numerator.reverse();
        denominator.reverse();
        let Ok(filter) = StateSpaceFilter::from_transfer_function(&numerator, &denominator) else {
            return Ok(None);
        };
        let Ok(realization) = filter.realization() else {
            return Ok(None);
        };

        // Transpose the ordinary controllable companion realization:
        // x' = A^T x + C^T u, y = x[last] + D u. Each row needs at most
        // the preceding state, the dynamic output and the input. Each
        // unknown uses the same charge and history as an implicit idt.
        // The private ddt states share this call's span. Record only poles
        // that remain after exact cancellation, never an ordinary filter.
        module
            .coupled_laplace_sites
            .insert((span.source.raw(), span.start, span.end), call.name.clone());
        let order = realization.c.len();
        let mut states = Vec::with_capacity(order);
        for _ in 0..order {
            states.push(self.implicit_state("laplace", span, module, sink)?);
        }
        if let Some(Expression::Number(tolerance)) = call.args.get(3) {
            // In the transposed realization the last unknown is Cx.
            // Exclude the algebraic feedthrough from the error estimate.
            module
                .internal_nodes
                .last_mut()
                .expect("coupled state")
                .laplace_abstol = Some(tolerance.value);
        }
        let output = &states[order - 1].0;
        let assign = |name, value| AssignmentStmt {
            target: LValue::Variable { name, span },
            value,
            span,
        };
        let scaled = |gain: f64, signal: &Expression| {
            if gain == 1.0 {
                signal.clone()
            } else {
                Self::binary_expr(BinaryOp::Mul, Self::number_expr(gain, span), signal.clone())
            }
        };
        // A shared input must be evaluated only once, including any
        // stateful operators inside it.
        let mut input = call.args.remove(0);
        if realization.d != 0.0 || realization.c[1..].iter().any(|&gain| gain != 0.0) {
            self.local_counter += 1;
            let name: SmolStr = format!("$rspice$laplace${}", self.local_counter).into();
            self.register_function_temp(module, name.clone(), VarType::Real, span)?;
            self.analyze_assignment(&assign(name.clone(), input), module, sink)?;
            input = Expression::Identifier(Identifier { name, span });
        }
        for (i, (_, name)) in states.iter().enumerate() {
            let gain = realization.c[i];
            let feedback = realization.a[order - 1][i];
            let mut rhs = if i == 0 {
                scaled(gain, &input)
            } else {
                let previous = states[i - 1].0.clone();
                if gain == 0.0 {
                    previous
                } else {
                    Self::binary_expr(BinaryOp::Add, previous, scaled(gain, &input))
                }
            };
            if feedback != 0.0 {
                rhs = Self::binary_expr(BinaryOp::Add, rhs, scaled(feedback, output));
            }
            self.analyze_assignment(&assign(name.clone(), rhs), module, sink)?;
        }
        Ok(Some(if realization.d == 0.0 {
            output.clone()
        } else {
            Self::binary_expr(BinaryOp::Add, output.clone(), scaled(realization.d, &input))
        }))
    }
}
