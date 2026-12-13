//! Variables whose value at a point depends only on parameters.
//!
//! The usual way to write a filter is to work a time constant out of the
//! parameters first and use it in the coefficient list:
//!
//! ```text
//! fp = gbw / gain;
//! V(out) <+ laplace_nd(V(in), '{1}, '{1, 1 / (`M_TWO_PI * fp)});
//! ```
//!
//! A Laplace filter is built once, from numbers, so a coefficient must be
//! fixed for the instance. `fp` is: the only assignment that reaches the call
//! runs on every evaluation and reads nothing but parameters. The analyzer
//! walks the analog block in order, so it keeps, for each such variable, the
//! expression of parameters it holds; any other write forgets it. A
//! coefficient that reads the variable reads that expression instead.

use super::*;

impl SemanticAnalyzer {
    /// Note what an assignment leaves in a scalar variable: the parameter
    /// expression it holds, when the assignment runs unconditionally and its
    /// value reads only parameters and such variables; otherwise nothing.
    pub(super) fn note_parameter_only_assignment(
        &mut self,
        target: &SmolStr,
        value: &Expression,
        scalar: bool,
    ) {
        let unconditional = scalar
            && self.current_guard().is_none()
            && self.runtime_loop_depth == 0
            && self.inline_stack.is_empty()
            && self.assignment_events.event_depth == 0
            && !self.in_analog_initial;
        match unconditional
            .then(|| self.parameter_only_value(value))
            .flatten()
        {
            Some((expression, _)) => {
                self.parameter_only_values
                    .insert(target.clone(), expression);
            }
            None => {
                self.parameter_only_values.remove(target);
            }
        }
    }

    /// `expression` with every variable that holds a parameter expression
    /// replaced by it, and the number it has for this elaboration; `None`
    /// when it reads anything else (another variable, a probe, a genvar) or
    /// does not fold to a finite number.
    pub(super) fn parameter_only_value(
        &self,
        expression: &Expression,
    ) -> Option<(Expression, f64)> {
        let mut expression = expression.clone();
        let mut pending = vec![&mut expression];
        while let Some(node) = pending.pop() {
            if let Expression::Identifier(identifier) = node {
                if self.lookup_substitution(&identifier.name).is_some() {
                    return None;
                }
                match self
                    .symbols
                    .lookup(&identifier.name)
                    .map(|symbol| symbol.kind)
                {
                    Some(SymbolKind::Variable) => {
                        *node = self.parameter_only_values.get(&identifier.name)?.clone();
                    }
                    Some(SymbolKind::Parameter | SymbolKind::ParamAlias) | None => {}
                    Some(_) => return None,
                }
                continue;
            }
            flow_probes::for_child_mut(node, &mut |child| pending.push(child));
        }
        let bound = constant_dependencies::bound_expression(self, &expression)?;
        let folded = crate::canonical_ir::digital_lower::elaboration_constant(
            &bound,
            &self.digital_selector_constants,
            self.current_time_scale,
        )?
        .as_exact_f64("laplace coefficient")
        .ok()
        .filter(|folded| folded.is_finite())?;
        Some((bound, folded))
    }
}
