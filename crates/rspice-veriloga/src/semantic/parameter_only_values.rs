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
//! walks the analog block in order and remembers the number stored in
//! each such variable plus the parameters it depends on. Any other write
//! forgets it.

use super::*;
use crate::array_index::{UnpackedArrayLayout, checked_rounded_i64};
use crate::canonical_ir::digital_lower;
use crate::numeric_literal::NumericLiteralValue;
use std::sync::Arc;

/// An index is evaluated where the array is read. The selected initializer
/// was bound at the declaration, outside any lexical blocks at the use site.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Binding {
    Current,
    Declaration,
}

pub(super) struct StoredValue {
    literal: Expression,
    sources: Vec<Arc<Source>>,
}

#[derive(Clone)]
enum Source {
    Expression(Expression),
    ArrayScalar(SmolStr),
}

pub(super) struct ArrayScalar {
    stored: StoredValue,
    value: f64,
    frozen: std::cell::Cell<bool>,
}

pub(super) struct ArrayValues {
    shape: UnpackedArrayLayout,
    element_type: ValueType,
    elements: Vec<Expression>,
}

fn stored_literal(value: f64, kind: ValueType, span: Span) -> Option<Expression> {
    Some(match kind {
        ValueType::Integer => exact_integer_expression(value as i64, span),
        ValueType::Real => Expression::Number(NumberLit {
            value,
            raw: SmolStr::new(format!("{value:e}")),
            span,
        }),
        _ => return None,
    })
}

impl SemanticAnalyzer {
    /// The packed constant evaluator cannot read unpacked storage. Bind just
    /// the affected scalar defaults in declaration order, keeping a reference
    /// to each predecessor instead of copying its whole dependency tree.
    pub(super) fn bind_array_derived_scalars(&mut self, declarations: &[&ParameterDecl]) {
        for &parameter in declarations {
            if !parameter.dimensions.is_empty()
                || parameter.packed_range.is_some()
                || parameter.signedness.is_some()
            {
                continue;
            }
            let Some(default) = &parameter.default else {
                continue;
            };
            let mut affected = false;
            flow_probes::visit_expression(default, &mut |node| {
                affected |= match node {
                    Expression::ArrayAccess(read) => self.parameter_arrays.contains(&read.array),
                    Expression::Digital(DigitalExpr::ArraySelect(read)) => {
                        self.parameter_arrays.contains(&read.name)
                    }
                    Expression::Identifier(id) => self.array_derived_scalars.contains_key(&id.name),
                    _ => false,
                };
            });
            if !affected {
                continue;
            }
            let Some(kind @ (ValueType::Integer | ValueType::Real)) = self
                .symbols
                .lookup(&parameter.name)
                .map(|symbol| symbol.value_type)
            else {
                continue;
            };
            let Some((sources, value)) =
                self.parameter_only_value(default, kind, Binding::Declaration, 0)
            else {
                continue;
            };
            self.array_derived_scalars.insert(
                parameter.name.clone(),
                ArrayScalar {
                    stored: StoredValue {
                        literal: stored_literal(value, kind, parameter.span)
                            .expect("numeric scalar"),
                        sources,
                    },
                    value,
                    frozen: std::cell::Cell::new(false),
                },
            );
        }
    }

    pub(super) fn protect_array_derived_scalars(&self, module: &mut AnalyzedModule) {
        if self.array_derived_scalars.is_empty() {
            return;
        }
        for parameter in &mut module.parameters {
            if let Some(scalar) = self.array_derived_scalars.get(&parameter.name)
                && scalar.frozen.get()
            {
                parameter.elaboration_value = Some(scalar.value);
            }
        }
    }

    /// Substitute the value *after* storage conversion. An integer rounds
    /// a real assignment, while a real assigned `3/2` holds 1.0, so dividing
    /// it again by 2 produces 0.5. Inlining the RHS would lose both rules.
    pub(super) fn note_parameter_only_assignment(
        &mut self,
        target: &SmolStr,
        target_type: ValueType,
        value: &Expression,
        scalar: bool,
    ) {
        let unconditional = scalar
            && self.current_guard().is_none()
            && self.runtime_loop_depth == 0
            && self.inline_stack.is_empty()
            && self.assignment_events.event_depth == 0
            && !self.in_analog_initial;
        let stored = unconditional.then(|| {
            let (sources, folded) =
                self.parameter_only_value(value, target_type, Binding::Current, 0)?;
            let literal = stored_literal(folded, target_type, value.span())?;
            Some(StoredValue { literal, sources })
        });
        if let Some(stored) = stored.flatten() {
            self.parameter_only_values.insert(target.clone(), stored);
        } else {
            self.parameter_only_values.remove(target);
        }
    }

    /// Protect parameter values only when a use actually fixes compiled
    /// structure. Ordinary parameter-derived variables remain adjustable.
    pub(super) fn freeze_parameter_only_value(
        &self,
        expression: &Expression,
        target_type: ValueType,
    ) -> Option<f64> {
        self.freeze_bound_value(expression, target_type, Binding::Current)
    }

    pub(super) fn freeze_bound_value(
        &self,
        expression: &Expression,
        target_type: ValueType,
        binding: Binding,
    ) -> Option<f64> {
        let (mut sources, folded) =
            self.parameter_only_value(expression, target_type, binding, 0)?;
        let mut selectors = self.physical_selectors.borrow_mut();
        while let Some(source) = sources.pop() {
            match Arc::unwrap_or_clone(source) {
                Source::Expression(value) => selectors.push(value),
                Source::ArrayScalar(name) => {
                    let scalar = &self.array_derived_scalars[&name];
                    if !scalar.frozen.replace(true) {
                        sources.extend(scalar.stored.sources.iter().cloned());
                    }
                }
            }
        }
        Some(folded)
    }

    /// Keep the expressions for dependency discovery separately from the
    /// typed literals. Sharing each source once avoids expanding a chain of
    /// repeated reads (`x = x + x`) into an exponentially large syntax tree.
    fn parameter_only_value(
        &self,
        expression: &Expression,
        target_type: ValueType,
        binding: Binding,
        depth: usize,
    ) -> Option<(Vec<Arc<Source>>, f64)> {
        let mut expression = expression.clone();
        let mut sources = Vec::new();
        let mut seen = HashSet::new();
        let mut has_references = false;
        let mut pending = vec![&mut expression];
        while let Some(node) = pending.pop() {
            let selection = match &*node {
                Expression::ArrayAccess(read)
                    if !read.normalized
                        && read.packed.is_none()
                        && self.parameter_arrays.contains(&read.array) =>
                {
                    Some((&read.array, vec![read.index.as_ref()]))
                }
                Expression::Digital(DigitalExpr::ArraySelect(read))
                    if self.parameter_arrays.contains(&read.name) =>
                {
                    let rank = self.arrays.get(&read.name)?.declared_dimensions.len();
                    let (indices, None) = read.split(rank)? else {
                        return None;
                    };
                    Some((&read.name, indices))
                }
                _ => None,
            };
            if let Some((name, indices)) = selection {
                // Only nested index/default substitutions recurse. Use
                // the same depth guard as other analog expression inlining.
                if (binding == Binding::Current && self.lookup_substitution(name).is_some())
                    || depth >= Self::MAX_INLINE_DEPTH
                {
                    return None;
                }
                // Both the address and the selected initializer can depend
                // on scalar parameters. Preserve both for specialization.
                let mut coordinates = Vec::with_capacity(indices.len());
                for index in indices {
                    let (dependencies, value) =
                        self.parameter_only_value(index, ValueType::Real, binding, depth + 1)?;
                    sources.extend(dependencies);
                    coordinates.push(checked_rounded_i64(value).ok()?);
                }
                let (element, kind) = self.constant_array_element(name, &coordinates)?;
                let (dependencies, value) =
                    self.parameter_only_value(&element, kind, Binding::Declaration, depth + 1)?;
                sources.extend(dependencies);
                *node = stored_literal(value, kind, node.span())?;
                continue;
            }
            if let Expression::Identifier(identifier) = node {
                if binding == Binding::Current
                    && self.lookup_substitution(&identifier.name).is_some()
                {
                    return None;
                }
                let kind = match binding {
                    Binding::Declaration => Some(SymbolKind::Parameter),
                    Binding::Current => self
                        .symbols
                        .lookup(&identifier.name)
                        .map(|symbol| symbol.kind),
                };
                match kind {
                    Some(SymbolKind::Variable) => {
                        let stored = self.parameter_only_values.get(&identifier.name)?;
                        *node = stored.literal.clone();
                        for source in &stored.sources {
                            if seen.insert(Arc::as_ptr(source)) {
                                sources.push(source.clone());
                            }
                        }
                    }
                    Some(SymbolKind::Parameter) => {
                        if let Some(scalar) = self.array_derived_scalars.get(&identifier.name) {
                            sources.push(Arc::new(Source::ArrayScalar(identifier.name.clone())));
                            *node = scalar.stored.literal.clone();
                        } else {
                            has_references = true;
                        }
                    }
                    Some(SymbolKind::ParamAlias) | None => has_references = true,
                    Some(_) => return None,
                }
                continue;
            }
            // Calls can read constants outside their actual arguments.
            has_references |= !matches!(
                node,
                Expression::Number(_)
                    | Expression::Unary(_)
                    | Expression::Binary(_)
                    | Expression::Conditional(_)
            );
            // A parameter query takes a name, not the value of its argument.
            if !parameter_defaults::is_parameter_query(node) {
                flow_probes::for_child_mut(node, &mut |child| pending.push(child));
            }
        }
        let bound = match binding {
            Binding::Current => constant_dependencies::bound_expression(self, &expression)?,
            Binding::Declaration => expression,
        };
        let evaluate = if target_type == ValueType::Integer {
            digital_lower::integer_assignment_constant
        } else {
            digital_lower::elaboration_constant
        };
        let number = evaluate(
            &bound,
            &self.digital_selector_constants,
            self.current_time_scale,
        )?;
        let folded = match (target_type, number) {
            (ValueType::Integer, NumericLiteralValue::Integer(integer)) => {
                f64::from(integer as i32)
            }
            (ValueType::Integer, NumericLiteralValue::Real(real)) => {
                f64::from(real_to_integer(real).ok()?)
            }
            _ => number
                .as_exact_f64("analog constant")
                .ok()
                .filter(|value| value.is_finite())?,
        };
        if has_references {
            sources.push(Arc::new(Source::Expression(bound)));
        }
        Some((sources, folded))
    }

    /// Unpacked coordinates use increasing physical slots while initializer
    /// elements follow declaration order. The axis reversal is its own inverse.
    fn constant_array_element(
        &self,
        name: &SmolStr,
        coordinates: &[i64],
    ) -> Option<(Expression, ValueType)> {
        use std::collections::hash_map::Entry;
        let mut arrays = self.parameter_only_arrays.borrow_mut();
        let array = match arrays.entry(name.clone()) {
            Entry::Occupied(value) => value.into_mut(),
            Entry::Vacant(slot) => {
                let declaration = self
                    .digital_selector_constants
                    .definitions
                    .iter()
                    .find(|d| d.name == *name)?;
                let layout = &self.arrays.get(name)?.declared_dimensions;
                let shape = UnpackedArrayLayout::new(layout, max_array_elements()).ok()?;
                let elements = crate::array_values::initializer_elements(
                    declaration.default.as_ref()?,
                    &shape,
                    |count| self.declared_array_pattern_count(count),
                )
                .ok()?
                .into_iter()
                .cloned()
                .collect();
                let element_type = match declaration.param_type {
                    ParamType::Integer => ValueType::Integer,
                    ParamType::Real => ValueType::Real,
                    _ => return None,
                };
                slot.insert(ArrayValues {
                    shape,
                    elements,
                    element_type,
                })
            }
        };
        let offset = array.shape.slot(coordinates, 0).ok()?;
        let ordinal = array.shape.declaration_slot(offset)?;
        Some((array.elements.get(ordinal)?.clone(), array.element_type))
    }
}
