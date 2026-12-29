//! Integral SystemVerilog parameter arrays have immutable, per-specialization
//! storage. Pack the constant once and reuse the existing checked selection
//! operations. The original axes still determine declaration order and stride.
use super::*;

pub(super) fn prepare(
    resolver: &mut Unroller<'_>,
    slot: usize,
    parameter: &mut ParameterDecl,
    inner: Vec<VectorRange>,
) -> Result<(), ParseError> {
    let rank = parameter.dimensions.len();
    let span = parameter.span;
    if rank > crate::semantic::MAX_PARAMETER_ARRAY_RANK {
        return Err(error(span, "too many unpacked parameter array dimensions"));
    }
    let signed = parameter.signedness == Some(Signedness::Signed)
        || (parameter.signedness.is_none() && parameter.param_type == ParamType::Integer);
    let two_state = parameter.sv_integral.is_some_and(|ty| ty.is_two_state());
    let mut ranges = Vec::with_capacity(rank + inner.len() + 1);
    for dim in std::mem::take(&mut parameter.dimensions) {
        let mut range = VectorRange {
            msb: dim.start,
            lsb: dim.end,
            span: dim.span,
        };
        resolver.substitute(&mut range.msb);
        resolver.substitute(&mut range.lsb);
        if dim.by_size {
            let n = resolver.packed_bound(&range.lsb)?;
            let Some((_, end)) = ArrayDimension::size_bounds(n) else {
                return Err(error(dim.span, "a parameter array size must be positive"));
            };
            range.lsb = integer(end, dim.span);
        }
        ranges.push(range);
    }
    let scalar = inner.is_empty() && parameter.scalar_integral();
    if let Some(outer) = parameter.packed_range.take() {
        if !scalar {
            ranges.push(outer);
            ranges.extend(inner);
        }
    } else if parameter.param_type == ParamType::Integer {
        ranges.push(crate::parser::digital_routines::fixed_range(31, span));
    } else {
        return Err(error(
            span,
            "an integral element type is required for a parameter array",
        ));
    }
    for range in &mut ranges[rank..] {
        resolver.substitute(&mut range.msb);
        resolver.substitute(&mut range.lsb);
    }
    let (outer, inner) = ranges.split_first_mut().expect("unpacked dimension");
    let axes = flatten_range(outer, inner, &resolver.constants, resolver.time_scale)?;
    let width = axes[0].range.width() * axes[0].stride;
    let shape = Shape {
        axes,
        unpacked: Unpacked::Rank(0),
        two_state,
        usage: ShapeUse::ArrayParameter(rank),
        signed_element: signed.then_some(rank),
    };
    let ty = shape.parameter_type(rank);
    if let Some(value) = &mut parameter.default
        && (!parameter.is_given
            || matches!(
                value,
                Expression::Identifier(_)
                    | Expression::ArrayLiteral(_)
                    | Expression::Conditional(_)
            ))
    {
        shape.parameter_initializer(resolver, value, rank, &ty)?;
    }
    parameter.packed_range = Some(crate::parser::digital_routines::fixed_range(
        width - 1,
        span,
    ));
    parameter.signedness = Some(Signedness::Unsigned);
    parameter.sv_integral = Some(if two_state {
        SvIntegralType::Bit
    } else {
        SvIntegralType::Logic
    });
    parameter.type_is_explicit = false;
    parameter.param_type = ParamType::Real;
    let mut definition = parameter.clone();
    if let Some(value) = &mut definition.default {
        resolver.substitute_parameter_value(value);
    }
    std::sync::Arc::make_mut(
        resolver
            .constants
            .parameter_array_types
            .get_or_insert_with(Default::default),
    )
    .insert(parameter.name.clone(), ty);
    resolver.constants.definitions[slot] = definition;
    resolver.packed.insert(parameter.name.clone(), shape);
    Ok(())
}

impl Shape {
    pub(super) fn parameter_type(&self, rank: usize) -> ParameterArrayType {
        ParameterArrayType {
            extents: self.axes[..rank]
                .iter()
                .map(|axis| axis.range.width())
                .collect(),
            width: self.axes[rank - 1].stride,
            signed: self.signed_element == Some(rank),
            two_state: self.two_state,
        }
    }

    fn parameter_choice(
        &self,
        resolver: &Unroller<'_>,
        value: &mut Expression,
        rank: usize,
        ty: &ParameterArrayType,
    ) -> Result<(), ParseError> {
        // Validate both arms even when the predicate is already known.
        let mut pending = vec![&mut *value];
        while let Some(arm) = pending.pop() {
            if let Expression::Conditional(branch) = arm {
                pending.push(&mut *branch.else_expr);
                pending.push(&mut *branch.then_expr);
            } else {
                self.parameter_initializer(resolver, arm, rank, ty)?;
            }
        }
        resolver.substitute_array_operand(value);
        let row = self.axes[0];
        *value = crate::canonical_ir::digital_lower::array_parameter_choice(
            value,
            &resolver.constants,
            resolver.time_scale,
            row.stride * row.range.width(),
            row.stride,
            self.two_state,
        )
        .map_err(|message| error(value.span(), &message))?;
        Ok(())
    }

    pub(super) fn parameter_initializer(
        &self,
        resolver: &Unroller<'_>,
        value: &mut Expression,
        rank: usize,
        ty: &ParameterArrayType,
    ) -> Result<(), ParseError> {
        match value {
            Expression::Identifier(id) => {
                if resolver
                    .constants
                    .parameter_array_types
                    .as_ref()
                    .and_then(|arrays| arrays.get(&id.name))
                    != Some(ty)
                {
                    return Err(error(
                        id.span,
                        "parameter arrays require matching extents and equivalent element types",
                    ));
                }
                Ok(())
            }
            Expression::ArrayLiteral(_) => self.array_pattern(resolver, value, rank),
            Expression::Conditional(_) => self.parameter_choice(resolver, value, rank, ty),
            _ => Err(error(
                value.span(),
                "a parameter array needs an array initializer",
            )),
        }
    }

    pub(super) fn array_pattern(
        &self,
        resolver: &Unroller<'_>,
        value: &mut Expression,
        rank: usize,
    ) -> Result<(), ParseError> {
        if !matches!(value, Expression::ArrayLiteral(lit) if lit.assignment_pattern) {
            return Err(error(
                value.span(),
                "a parameter array needs an assignment pattern",
            ));
        }
        let shape = Shape {
            axes: self.axes[rank..].into(),
            unpacked: Unpacked::Extents(
                self.axes[..rank].iter().map(|a| a.range.width()).collect(),
            ),
            ..self.clone()
        };
        resolver.packed_value(value, &shape, rank)?;
        if rank > 1
            && let Expression::ArrayLiteral(lit) = value
        {
            check_rows(&lit.elements, rank)?;
        }
        resolver.pattern(value, &self.axes, None, self.two_state)
    }
}

// Flattening must not turn a scalar into an entire row by implicit extension.
fn check_rows(elements: &[ArrayLiteralElement], rank: usize) -> Result<(), ParseError> {
    if rank <= 1 {
        return Ok(());
    }
    for item in elements {
        match item {
            ArrayLiteralElement::Value(Expression::ArrayLiteral(row)) if row.assignment_pattern => {
                check_rows(&row.elements, rank - 1)?
            }
            ArrayLiteralElement::Value(value) => {
                return Err(error(value.span(), "expected a nested parameter array row"));
            }
            ArrayLiteralElement::Replication(rep) => check_rows(&rep.elements, rank)?,
        }
    }
    Ok(())
}

impl Unroller<'_> {
    // A whole parameter transfer copies the already folded bits. Both
    // declarations map their own leftmost element to the most significant
    // word regardless of their index directions.
    pub(in crate::parser::generate) fn substitute_parameter_value(&self, value: &mut Expression) {
        if let Expression::Identifier(id) = value
            && let Some(arrays) = &self.constants.parameter_array_types
            && arrays.contains_key(self.scoped_names.get(&id.name).unwrap_or(&id.name))
        {
            self.rename(&mut id.name);
            return;
        }
        self.substitute(value);
    }

    pub(in crate::parser::generate) fn substitute_parameter_default(&self, p: &mut ParameterDecl) {
        if let Some(value) = &mut p.default {
            if !p.dimensions.is_empty()
                || self
                    .constants
                    .parameter_array_types
                    .as_ref()
                    .is_some_and(|a| a.contains_key(&p.name))
            {
                self.substitute_array_operand(value);
            } else {
                self.substitute(value);
            }
        }
    }

    // A query can select a whole parameter or leave unpacked axes intact.
    // Bind just the indices. Flattening the reference to packed storage here
    // would erase the array's rank and element type before matching choices.
    pub(in crate::parser::generate) fn array_parameter_query(
        &self,
        function: &mut SystemFunction,
    ) -> bool {
        // A whole array's packed storage already has the exact bit count.
        // Keep the bound name for specialization and skip building axes.
        if function.name == "$bits"
            && self.constants.parameter_array_types.is_some()
            && let [Expression::Identifier(id)] = function.args.as_mut_slice()
        {
            let bound = self.scoped_names.get(&id.name);
            if bound != Some(&id.name)
                && !self.bindings.contains_key(&id.name)
                && self
                    .packed
                    .get(bound.unwrap_or(&id.name))
                    .is_some_and(|shape| matches!(shape.usage, ShapeUse::ArrayParameter(_)))
            {
                self.rename(&mut id.name);
                return true;
            }
        }
        if function.name != PARAMETER_SUBARRAY {
            return false;
        }
        let Some(operand) = function.args.first_mut() else {
            return false;
        };
        match operand {
            Expression::Identifier(id) => self.rename(&mut id.name),
            Expression::ArrayAccess(a) => {
                self.rename(&mut a.array);
                self.substitute(&mut a.index);
            }
            Expression::Digital(node) => self.substitute_digital(node),
            _ => return false,
        }
        true
    }
}
