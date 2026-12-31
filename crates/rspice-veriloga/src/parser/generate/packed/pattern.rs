//! Size assignment-pattern elements before joining them into one packed word.
//! A plain concatenation keeps its operands' own widths.

use super::*;

fn destination(target: &DigitalLValue) -> Option<(&SmolStr, usize, Option<Tail<'_>>)> {
    Some(match target {
        DigitalLValue::Identifier { name, .. } => (name, 0, None),
        DigitalLValue::BitSelect { name, .. } => (name, 1, None),
        DigitalLValue::PartSelect { name, msb, lsb, .. } => (name, 0, Some(Tail::Part(msb, lsb))),
        DigitalLValue::ArraySelect(s) => match &s.select {
            PackedSelect::Bit(_) => (&s.name, 2 + s.additional_indices.len(), None),
            PackedSelect::Part { msb, lsb } => (
                &s.name,
                1 + s.additional_indices.len(),
                Some(Tail::Part(msb, lsb)),
            ),
        },
        DigitalLValue::IndexedPartSelect(s) => (&s.name, s.indices.len(), Some(Tail::Indexed(s))),
        DigitalLValue::Concat { .. } => return None,
    })
}

impl Parser<'_> {
    pub(in crate::parser) fn remember_pattern_target(
        &mut self,
        target: &DigitalLValue,
        value: &Expression,
    ) {
        if has_pattern(value)
            && let Some((name, ..)) = destination(target)
        {
            let target = self
                .hierarchical_names
                .get(name)
                .and_then(|path| path.segments.last())
                .map_or(name, |terminal| &terminal.name);
            self.pattern_targets.names.insert(target.clone());
        }
    }

    // Keep modules with no vector pattern on the ordinary elaboration path.
    // One range covers every name in a comma-separated declaration.
    fn mark_generated_vectors(&self, constructs: &mut [GenerateConstruct]) {
        let mark = |block: &mut GenerateBlock| {
            self.mark_pattern_vectors(&mut block.items);
            self.mark_generated_vectors(&mut block.nested);
        };
        for construct in constructs {
            match construct {
                GenerateConstruct::Loop(v) => mark(&mut v.body),
                GenerateConstruct::Block(v) => mark(v),
                GenerateConstruct::Conditional(v) => {
                    mark(&mut v.then_block);
                    if let Some(block) = &mut v.else_block {
                        mark(block);
                    }
                }
                GenerateConstruct::Case(v) => {
                    for item in &mut v.items {
                        mark(&mut item.block);
                    }
                    if let Some(block) = &mut v.default {
                        mark(block);
                    }
                }
            }
        }
    }

    pub(in crate::parser) fn mark_pattern_vectors(&self, module: &mut Module) {
        if self.pattern_targets.names.is_empty() {
            return;
        }
        // A hierarchical write can follow the generate block it targets.
        // Visit declarations after reading all assignments in this module.
        self.mark_generated_vectors(&mut module.generates);
        let nets = module.digital_nets.iter().map(|d| &d.items);
        let vars = module
            .digital_variables
            .iter()
            .filter(|d| {
                !matches!(
                    d.kind,
                    DigitalVariableKind::Real | DigitalVariableKind::Event
                )
            })
            .map(|d| &d.items);
        for decl in &module.variables {
            if decl.var_type == VarType::Integer {
                for item in &decl.items {
                    if self.pattern_targets.names.contains(&item.name) {
                        module.packed_rows.entry(item.name.clone()).or_default();
                    }
                }
            }
        }
        for items in nets.chain(vars) {
            if let Some(first) = items.first()
                && items
                    .iter()
                    .any(|i| self.pattern_targets.names.contains(&i.name))
            {
                module.packed_rows.entry(first.name.clone()).or_default();
            }
        }
    }
}

fn vector_formal(p: &ParameterDecl) -> bool {
    p.sv_type.is_some()
        || p.packed_range.is_some()
        || (p.type_is_explicit && p.param_type == ParamType::Integer)
}

pub(in crate::parser) fn vector_pattern_default(p: &ParameterDecl) -> bool {
    // A named type may provide all of the packed axes. Its definition is
    // only available after binding package imports and type arguments.
    (!p.dimensions.is_empty() || p.default.as_ref().is_some_and(has_pattern) || p.sv_type.is_some())
        && vector_formal(p)
}

pub(in crate::parser::generate) struct LocalPatterns {
    targets: PatternTargets,
    pub(in crate::parser::generate) result: Option<SmolStr>,
}

impl PackedTargets {
    pub(in crate::parser::generate) fn check_order(
        &self,
        decls: &[SvTypedef],
    ) -> Result<(), ParseError> {
        for target in self.locals.values() {
            if target.package.is_none()
                && decls
                    .iter()
                    .any(|d| d.name == target.name && d.span.start >= target.span.start)
            {
                return Err(ParseError::new(
                    ParseErrorKind::SvRefused(format!(
                        "typedef `{}` must be declared before use",
                        target.name
                    )),
                    target.span,
                ));
            }
        }
        Ok(())
    }
}

impl LocalPatterns {
    pub(in crate::parser::generate) fn new(targets: PatternTargets) -> Self {
        Self {
            targets,
            result: None,
        }
    }
}

impl Unroller<'_> {
    pub(in crate::parser::generate) fn bind_routine_patterns(
        &mut self,
        routine: &mut DigitalRoutine,
    ) {
        let Some(patterns) = &mut self.patterns else {
            return;
        };
        if let DigitalRoutineKind::Function(ty) = &mut routine.kind
            && (patterns.targets.names.contains(&routine.name)
                || routine.package_origin.is_some()
                || routine.generated_path.is_some())
        {
            patterns.result = Some(routine.name.clone());
            self.bind_formal_pattern(&routine.name, ty, routine.span);
        }
        for arg in &mut routine.arguments {
            if !arg.dynamic_array
                && self
                    .patterns
                    .as_ref()
                    .is_some_and(|p| p.targets.names.contains(&arg.name))
            {
                self.bind_formal_pattern(&arg.name, &mut arg.ty, arg.span);
            }
        }
    }

    fn bind_formal_pattern(&mut self, name: &SmolStr, ty: &mut DigitalRoutineType, span: Span) {
        if ty.record.is_some() || ty.named.is_some() {
            return;
        }
        let kind = match ty.kind {
            DigitalRoutineValueKind::Reg | DigitalRoutineValueKind::Time => {
                DigitalVariableKind::Reg
            }
            DigitalRoutineValueKind::Integer => DigitalVariableKind::Integer,
            DigitalRoutineValueKind::Integral(t) => DigitalVariableKind::Integral(t),
            DigitalRoutineValueKind::Real => return,
        };
        if let Some(shape) = self.local_shape(kind, &mut ty.range, &[], span) {
            self.packed.insert(name.clone(), shape);
        }
    }

    fn local_shape(
        &mut self,
        kind: DigitalVariableKind,
        range: &mut Option<VectorRange>,
        inner: &[VectorRange],
        span: Span,
    ) -> Option<Shape> {
        match vector_axes(
            range,
            inner,
            Some(kind),
            span,
            &self.constants,
            self.time_scale,
        ) {
            Ok(axes) => Some(Shape {
                axes,
                two_state: kind.is_two_state(),
                unpacked: Unpacked::Rank(0),
                usage: if inner.is_empty() {
                    ShapeUse::PatternOnly
                } else {
                    ShapeUse::Local
                },
                signed_element: None,
            }),
            Err(error) => {
                self.packed_error.get_mut().get_or_insert(error);
                None
            }
        }
    }

    pub(in crate::parser::generate) fn bind_local_integer(
        &mut self,
        name: &SmolStr,
        dimensions: &[ArrayDimension],
    ) {
        if self
            .patterns
            .as_ref()
            .is_some_and(|p| p.targets.names.contains(name))
        {
            self.packed.insert(
                name.clone(),
                Shape::integer(Unpacked::resolve(
                    dimensions,
                    true,
                    &self.constants,
                    self.time_scale,
                )),
            );
        }
    }

    pub(in crate::parser::generate) fn local_pattern_shape(
        &mut self,
        decl: &mut DigitalVariableDecl,
    ) -> Option<Shape> {
        if let Some(inner) = &mut decl.local_packed {
            for axis in std::sync::Arc::make_mut(inner) {
                self.substitute(&mut axis.msb);
                self.substitute(&mut axis.lsb);
            }
        }
        let patterns = self.patterns.as_ref()?;
        if let Some(target) = patterns
            .targets
            .locals
            .get(&(decl.span.source.raw(), decl.span.start))
        {
            let name = target.written();
            let Some(ty) = self
                .query_types
                .as_ref()
                .and_then(|t| t.aliases.get(name.as_str()))
            else {
                self.packed_error.get_mut().get_or_insert_with(|| {
                    ParseError::new(
                        ParseErrorKind::SvRefused(format!("unknown local type `{name}`")),
                        target.span,
                    )
                });
                return None;
            };
            if !ty.is_plain_integral() {
                self.packed_error.get_mut().get_or_insert_with(|| {
                    ParseError::new(
                        ParseErrorKind::SvRefused(format!(
                            "local type `{name}` must denote a packed integral value"
                        )),
                        target.span,
                    )
                });

                return None;
            }
            let prefixed = decl.range.is_some();
            let mut inner = decl
                .local_packed
                .take()
                .as_deref()
                .unwrap_or_default()
                .to_vec();
            let signed_element = ty.signed_depth(usize::from(prefixed) + inner.len());
            decl.kind = DigitalVariableKind::Integral(ty.storage_type(prefixed));
            if prefixed {
                inner.extend(ty.range.iter().cloned());
            } else {
                decl.signedness = ty.signedness;
                decl.range = ty.range.clone();
            }
            inner.extend_from_slice(&ty.inner);
            let mut shape = self.local_shape(decl.kind, &mut decl.range, &inner, decl.span)?;
            shape.signed_element = signed_element;
            return Some(shape);
        }
        if let Some(inner) = decl.local_packed.take() {
            return self.local_shape(decl.kind, &mut decl.range, &inner, decl.span);
        }
        if matches!(
            decl.kind,
            DigitalVariableKind::Real | DigitalVariableKind::Event
        ) || !decl
            .items
            .iter()
            .any(|item| patterns.targets.names.contains(&item.name))
        {
            return None;
        }
        self.local_shape(decl.kind, &mut decl.range, &[], decl.span)
    }

    pub(in crate::parser::generate) fn bind_local_item(
        &mut self,
        shape: &Shape,
        item: &DigitalDeclItem,
    ) {
        let mut shape = shape.clone();
        if let Some(depth) = &mut shape.signed_element {
            *depth += item.dimensions.len();
        }
        shape.unpacked =
            Unpacked::resolve(&item.dimensions, true, &self.constants, self.time_scale);
        self.packed.insert(item.name.clone(), shape);
    }

    pub(in crate::parser::generate) fn packed_initializer(
        &self,
        name: &SmolStr,
        value: &mut Expression,
    ) {
        if let Some(shape) = self.packed.get(name)
            && let Err(error) = self.packed_value(value, shape, shape.unpacked.len())
        {
            self.packed_error.borrow_mut().get_or_insert(error);
        }
    }

    pub(in crate::parser::generate) fn packed_assignment(
        &self,
        target: &DigitalLValue,
        value: &mut Expression,
    ) {
        if !matches!(
            value,
            Expression::ArrayLiteral(_) | Expression::Conditional(_)
        ) {
            return;
        }
        let Some((name, depth, part)) = destination(target) else {
            return;
        };
        let Some(shape) = self.packed.get(name) else {
            return;
        };
        let Some(consumed) = depth.checked_sub(shape.unpacked.len()) else {
            if part.is_none()
                && let Err(error) = self.packed_value(value, shape, shape.unpacked.len() - depth)
            {
                self.packed_error.borrow_mut().get_or_insert(error);
            }
            return;
        };
        let Some(axes) = shape.axes.get(consumed..) else {
            return;
        };
        let width = match part {
            Some(Tail::Part(a, b)) => self
                .packed_bound(a)
                .ok()
                .zip(self.packed_bound(b).ok())
                .and_then(|(a, b)| u32::try_from(a.abs_diff(b)).ok()?.checked_add(1)),
            Some(Tail::Indexed(s)) => self
                .packed_bound(&s.width)
                .ok()
                .and_then(|w| u32::try_from(w).ok()),
            _ => None,
        };
        if let Err(error) = self.pattern(value, axes, width, shape.two_state) {
            self.packed_error.borrow_mut().get_or_insert(error);
        }
    }

    // Leave the unpacked levels (including their replication counts) for the
    // array evaluator. Only the word at the end of each path gets packed.
    pub(super) fn packed_value(
        &self,
        value: &mut Expression,
        shape: &Shape,
        rank: usize,
    ) -> Result<(), ParseError> {
        if rank == 0 {
            return self.pattern(value, &shape.axes, None, shape.two_state);
        }
        match value {
            Expression::Conditional(branch) => {
                self.packed_value(&mut branch.then_expr, shape, rank)?;
                self.packed_value(&mut branch.else_expr, shape, rank)
            }
            Expression::ArrayLiteral(a) if a.keys.is_none() => {
                self.unpacked_elements(&mut a.elements, shape, rank - 1, 0)
            }
            Expression::ArrayLiteral(a)
                if a.assignment_pattern
                    && a.keys
                        .as_deref()
                        .is_some_and(|keys| matches!(keys, [key] if key == "default")) =>
            {
                let span = a.span;
                let Unpacked::Extents(axes) = &shape.unpacked else {
                    return Err(error(
                        span,
                        "an unpacked default requires fixed positive dimensions",
                    ));
                };
                let mut total = 1usize;
                let extents = &axes[axes.len() - rank..];
                for &extent in extents {
                    total = total
                        .checked_mul(extent as usize)
                        .filter(|&size| size <= crate::semantic::max_array_elements())
                        .ok_or_else(|| {
                            error(span, "unpacked default exceeds the array element limit")
                        })?;
                }
                // A default descends through every remaining unpacked axis
                // and through packed rows to the innermost packed word.
                if shape.axes.len() > 1 {
                    self.pattern(value, &shape.axes, None, shape.two_state)?;
                } else {
                    let Some(ArrayLiteralElement::Value(mut leaf)) = a.elements.pop() else {
                        return Err(error(span, "expected an unpacked default value"));
                    };
                    self.pattern(&mut leaf, &shape.axes, None, shape.two_state)?;
                    *value = leaf;
                }
                for &extent in extents.iter().rev() {
                    let item = std::mem::replace(value, integer(0, span));
                    *value = Expression::ArrayLiteral(ArrayLiteralExpr {
                        elements: vec![ArrayLiteralElement::Replication(ReplicationExpr {
                            count: Box::new(integer(i64::from(extent), span)),
                            elements: vec![ArrayLiteralElement::Value(item)],
                            span,
                        })],
                        keys: None,
                        assignment_pattern: true,
                        span,
                    });
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn unpacked_elements(
        &self,
        elements: &mut [ArrayLiteralElement],
        shape: &Shape,
        rank: usize,
        depth: usize,
    ) -> Result<(), ParseError> {
        for item in elements {
            match item {
                ArrayLiteralElement::Value(v) => self.packed_value(v, shape, rank)?,
                ArrayLiteralElement::Replication(rep) => {
                    if depth >= crate::array_values::MAX_REPLICATION_NESTING {
                        return Err(error(
                            rep.span,
                            "array pattern replication nesting limit exceeded",
                        ));
                    }
                    self.unpacked_elements(&mut rep.elements, shape, rank, depth + 1)?;
                }
            }
        }
        Ok(())
    }

    fn local_replication(&self, value: &Expression) -> bool {
        match value {
            Expression::Conditional(branch) => {
                self.local_replication(&branch.then_expr)
                    || self.local_replication(&branch.else_expr)
            }
            Expression::ArrayLiteral(literal) if literal.assignment_pattern => {
                literal.elements.iter().any(|item| {
                    let Some(rep) = item.first_replication() else {
                        return false;
                    };
                    let mut local = false;
                    crate::ast::visit_expression(&rep.count, &mut |expr| {
                        local |= super::super::default_read(expr)
                            .is_some_and(|name| self.scoped_names.contains_key(name));
                    });
                    local
                })
            }
            _ => false,
        }
    }

    pub(super) fn pattern(
        &self,
        value: &mut Expression,
        axes: &[Axis],
        width: Option<u32>,
        two_state: bool,
    ) -> Result<(), ParseError> {
        // A replication count can query a procedural local which has no
        // entry in the module constant environment. The assignment lowering
        // pass knows the lexical scope and can size a flat vector there.
        if axes.len() == 1
            && self.patterns.is_some()
            && !self.scoped_names.is_empty()
            && self.local_replication(value)
        {
            return Ok(());
        }
        let count = |source: &Expression| {
            let mut count = source.clone();
            self.substitute(&mut count);
            self.packed_bound(&count)
        };
        PatternSizer { count: &count }.pattern(value, axes, width, two_state)
    }
}

impl Shape {
    /// A procedural local or a generated vector may first have a concrete
    /// width during lowering. Its element type is one packed bit.
    pub(crate) fn size_vector_pattern(
        value: &mut Expression,
        width: u32,
        resolve: impl Fn(&Expression) -> Option<i64>,
    ) -> Result<(), ParseError> {
        let count = |e: &Expression| {
            resolve(e).ok_or_else(|| error(e.span(), "expected a constant replication count"))
        };
        let axis = Axis {
            range: VectorBounds::SCALAR,
            stride: 1,
        };
        PatternSizer { count: &count }.pattern(value, &[axis], Some(width), false)
    }
}

struct PatternSizer<'a> {
    count: &'a dyn Fn(&Expression) -> Result<i64, ParseError>,
}

impl PatternSizer<'_> {
    fn pattern(
        &self,
        value: &mut Expression,
        axes: &[Axis],
        width: Option<u32>,
        two_state: bool,
    ) -> Result<(), ParseError> {
        let literal = match value {
            Expression::Conditional(branch) => {
                self.pattern(&mut branch.then_expr, axes, width, two_state)?;
                return self.pattern(&mut branch.else_expr, axes, width, two_state);
            }
            Expression::ArrayLiteral(lit) if lit.assignment_pattern => lit,
            _ => return Ok(()),
        };
        let span = literal.span;
        let Some((axis, rest)) = axes.split_first() else {
            return Err(error(span, "assignment pattern for a single bit"));
        };
        let extent = width.unwrap_or_else(|| axis.range.width());
        if let Some(keys) = literal.keys.take() {
            if keys.iter().any(|key| key != "default") {
                return Err(error(
                    span,
                    "named assignment pattern requires a packed struct destination",
                ));
            }
            if keys.len() != 1 {
                return Err(error(
                    span,
                    "only a single default key is supported in a packed array pattern",
                ));
            }
            // A default, even one written as another pattern, fills each
            // innermost vector. A single packed axis has scalar elements.
            let mut elements = std::mem::take(&mut literal.elements);
            let leaf = rest.last().map(std::slice::from_ref).unwrap_or_default();
            let size = leaf.first().map_or(1, |axis| axis.range.width());
            let copies = extent
                .checked_mul(axis.stride)
                .filter(|&w| w <= MAX_DIGITAL_VECTOR_WIDTH)
                .ok_or_else(|| error(span, "assignment pattern exceeds the vector width limit"))?
                / size;
            self.pattern_elements(&mut elements, leaf, size, two_state, 0)?;
            literal
                .elements
                .push(ArrayLiteralElement::Replication(ReplicationExpr {
                    count: Box::new(integer(i64::from(copies), span)),
                    elements,
                    span,
                }));
        } else {
            let count =
                self.pattern_elements(&mut literal.elements, rest, axis.stride, two_state, 0)?;
            if count != extent {
                return Err(error(
                    span,
                    &format!("packed assignment pattern needs {extent} elements, got {count}"),
                ));
            }
        }
        literal.assignment_pattern = false;
        if literal
            .elements
            .iter()
            .any(|item| matches!(item, ArrayLiteralElement::Replication(_)))
        {
            expand_effects(value)?;
        }
        Ok(())
    }

    fn pattern_elements(
        &self,
        elements: &mut [ArrayLiteralElement],
        rest: &[Axis],
        stride: u32,
        two_state: bool,
        depth: usize,
    ) -> Result<u32, ParseError> {
        let mut total = 0u32;
        for item in elements {
            let (size, span) = match item {
                ArrayLiteralElement::Value(value) => {
                    self.pattern(value, rest, None, two_state)?;
                    let span = value.span();
                    let original = std::mem::replace(value, integer(0, span));
                    *value = IntegralCastTarget::RecordField {
                        width: stride,
                        signed: false,
                        two_state,
                    }
                    .apply(original);
                    (1, span)
                }
                ArrayLiteralElement::Replication(rep) => {
                    if depth >= crate::array_values::MAX_REPLICATION_NESTING {
                        return Err(error(
                            rep.span,
                            "packed assignment pattern replication nesting limit exceeded",
                        ));
                    }
                    let copies = u32::try_from((self.count)(&rep.count)?)
                        .ok()
                        .filter(|&n| n > 0)
                        .ok_or_else(|| error(rep.span, "expected a positive replication count"))?;
                    // A count can refer to names local to this specialization.
                    *rep.count = integer(i64::from(copies), rep.count.span());
                    let body = self.pattern_elements(
                        &mut rep.elements,
                        rest,
                        stride,
                        two_state,
                        depth + 1,
                    )?;
                    (
                        copies.checked_mul(body).ok_or_else(|| {
                            error(
                                rep.span,
                                "packed assignment pattern replication is too large",
                            )
                        })?,
                        rep.span,
                    )
                }
            };
            total = total
                .checked_add(size)
                .ok_or_else(|| error(span, "packed assignment pattern is too large"))?;
        }
        Ok(total)
    }
}

pub(crate) fn has_pattern(value: &Expression) -> bool {
    match value {
        Expression::ArrayLiteral(lit) => lit.assignment_pattern,
        Expression::Conditional(branch) => {
            has_pattern(&branch.then_expr) || has_pattern(&branch.else_expr)
        }
        _ => false,
    }
}

/// In a pattern each copy is a separate evaluation. A concatenation
/// replication evaluates its operand only once. Keep the compact form
/// for pure values, including wide default fills.
fn expand_effects(value: &mut Expression) -> Result<(), ParseError> {
    let mut effects = false;
    crate::ast::visit_expression(value, &mut |e| match e {
        Expression::Call(_) => effects = true,
        Expression::SystemFunction(f) if f.digital_pure_arity().is_none() => effects = true,
        _ => {}
    });
    if !effects {
        return Ok(());
    }
    let Expression::ArrayLiteral(literal) = value else {
        unreachable!()
    };
    let values = crate::array_values::dimension_elements(
        &literal.elements,
        MAX_DIGITAL_VECTOR_WIDTH as usize,
        &mut |e| match e {
            Expression::Number(n) => Some(n.value as i64),
            _ => None,
        },
        0,
    )
    .map_err(|detail| error(literal.span, &detail))?;
    let mut budget = crate::semantic::max_replication_work();
    for value in &values {
        crate::ast::visit_expression(value, &mut |_| budget = budget.saturating_sub(1));
        if budget == 0 {
            return Err(error(
                literal.span,
                "packed pattern expansion exceeds the replication work limit",
            ));
        }
    }
    literal.elements = values
        .into_iter()
        .cloned()
        .map(ArrayLiteralElement::Value)
        .collect();
    Ok(())
}

/// The operand belongs to the parent, while its row widths belong to the
/// child. Size it before folding in the parent, using earlier overrides
/// in declaration order, even when their named arguments came later.
pub(crate) fn size_packed_override(
    child: &Module,
    slot: usize,
    previous: &[(usize, Expression)],
    parent: &DigitalConstants,
    time: crate::time_scale::ModuleTimeScale,
    value: &mut Expression,
) -> Result<Option<ParameterDecl>, ParseError> {
    let actual = match value {
        Expression::Identifier(id) => parent
            .parameter_array_types
            .as_ref()
            .and_then(|types| types.get(&id.name)),
        _ => None,
    };
    let raw = child
        .generate_template
        .as_ref()
        .map_or(child, |t| &t.module);
    let p = &raw.parameters[slot];
    let name = &p.name;
    let tracked = raw.packed_rows.contains_key(name);
    let formal = !p.dimensions.is_empty() && tracked && vector_formal(p);
    let choice = matches!(value, Expression::Conditional(_));
    if choice
        && !formal
        && let Some(arrays) = &parent.parameter_array_types
    {
        let mut arms = vec![&*value];
        while let Some(arm) = arms.pop() {
            match arm {
                Expression::Conditional(c) => arms.extend([&*c.then_expr, &*c.else_expr]),
                Expression::Identifier(id) if arrays.contains_key(&id.name) => {
                    return Err(error(
                        id.span,
                        "a parameter array choice requires an array destination",
                    ));
                }
                _ => {}
            }
        }
    }
    let pattern = has_pattern(value) || formal && choice;
    let packed_scalar = tracked && p.dimensions.is_empty();
    if !pattern {
        match (formal, actual) {
            (false, None) if packed_scalar => {}
            (false, None) => return Ok(None),
            (true, Some(_)) => {}
            _ => {
                return Err(error(
                    value.span(),
                    "an unpacked parameter override requires an array value and an array destination",
                ));
            }
        }
    }
    // Only the SystemVerilog parser records unpacked parameter arrays here.
    // AMS arrays retain their assignment patterns for per-element conversion.
    if !tracked && (!p.dimensions.is_empty() || !vector_formal(p)) {
        return Ok(None);
    }
    let mut id = 0;
    let mut receiver = Unroller::for_bindings(&mut id);
    receiver.constants = super::super::module_constants(raw);
    receiver.time_scale = raw.time_scale;
    for (index, current) in child.parameters[..slot].iter().enumerate() {
        if current.is_given {
            receiver.constants.definitions[index].default = current.default.clone();
            receiver.constants.definitions[index].is_given = true;
        }
    }
    for (index, closed) in previous {
        receiver.constants.definitions[*index].default = Some(closed.clone());
        receiver.constants.definitions[*index].is_given = true;
    }
    receiver
        .constants
        .given
        .include_overrides(&receiver.constants.definitions);
    for index in 0..=slot {
        let mut parameter = raw.parameters[index].clone();
        parameter.default = receiver.constants.definitions[index].default.clone();
        parameter.is_given = receiver.constants.definitions[index].is_given;
        let mut inner = raw.packed_rows.get(&parameter.name).cloned();
        if index == slot {
            parameter.default = None;
            inner.get_or_insert_with(Vec::new);
        }
        prepare_declared(
            &mut receiver,
            index,
            &mut parameter,
            inner,
            raw.sv_types.as_deref(),
        )?;
    }
    if let Some(e) = receiver.packed_error.into_inner() {
        return Err(e);
    }
    if let Some(actual) = actual {
        if receiver
            .constants
            .parameter_array_types
            .as_ref()
            .and_then(|types| types.get(name))
            != Some(actual)
        {
            return Err(error(
                value.span(),
                "parameter arrays require matching extents and equivalent element types",
            ));
        }
        return Ok(None);
    }
    let Some(shape) = receiver.packed.get(name) else {
        // The record layout pass owns named fields.
        return Ok(None);
    };
    if pattern {
        shape.size_pattern(value, parent, time)?;
    }
    // This declaration has the effective flattened range. The original
    // child may still carry the width selected by the default dimensions.
    Ok(packed_scalar.then(|| receiver.constants.definitions.swap_remove(slot)))
}

impl Shape {
    pub(crate) fn size_pattern(
        &self,
        value: &mut Expression,
        constants: &DigitalConstants,
        time: crate::time_scale::ModuleTimeScale,
    ) -> Result<(), ParseError> {
        let mut id = 0;
        let mut caller = Unroller::for_bindings(&mut id);
        // A positional pattern without replication needs no caller constants.
        // A choice needs the caller's predicate and array bindings.
        if !matches!(value, Expression::ArrayLiteral(a) if a.first_replication().is_none()) {
            caller.constants = constants.clone();
        }
        caller.time_scale = time;
        if let ShapeUse::ArrayParameter(rank) = self.usage {
            if matches!(value, Expression::Conditional(_)) {
                return self.parameter_initializer(
                    &caller,
                    value,
                    rank,
                    &self.parameter_type(rank),
                );
            }
            return self.array_pattern(&caller, value, rank);
        }
        caller.pattern(value, &self.axes, None, self.two_state)
    }
}

pub(in crate::parser::generate) fn cast_types(module: &Module) -> Option<std::sync::Arc<SvTypes>> {
    (module.has_type_casts && module.needs_pattern_types)
        .then(|| module.sv_types.clone().unwrap_or_default())
}

// A branch or array bound may read a typed pattern before aggregate lowering.
// Visit only the defaults here. Generate bodies still bind their own genvars.
pub(super) fn prepare_casts(
    module: &mut Module,
    types: std::sync::Arc<SvTypes>,
) -> Result<(), ParseError> {
    let mut id = 0;
    let mut resolver = Unroller::for_bindings(&mut id);
    resolver.constants = super::super::module_constants(module);
    resolver.time_scale = module.time_scale;
    resolver.cast_types = Some(types);
    for (index, p) in module
        .parameters
        .iter_mut()
        .chain(&mut module.localparams)
        .enumerate()
    {
        if let Some(value) = &mut p.default {
            resolver.substitute(value);
            resolver.constants.definitions[index].default = Some(value.clone());
        }
    }
    if let Some(error) = resolver.packed_error.into_inner() {
        record_error(module, error)?;
    }
    Ok(())
}

impl Unroller<'_> {
    pub(in crate::parser::generate) fn cast_pattern(
        &self,
        cast: &mut IntegralCastExpr,
        types: &SvTypes,
    ) -> Result<(), ParseError> {
        use IntegralCastTarget as Target;
        let span = cast.operand.span();
        let atom = |width: u32| Axis {
            range: VectorBounds {
                msb: i64::from(width - 1),
                lsb: 0,
            },
            stride: 1,
        };
        let (axis, binary) = match &cast.target {
            Target::Integer => (Some(atom(32)), false),
            Target::Time => (Some(atom(64)), false),
            Target::Integral(ty) => (ty.atom_width().map(atom), ty.is_two_state()),
            Target::Width(_) => {
                let Some(id) = cast.type_name(Some(types)) else {
                    return Err(error(
                        span,
                        "a size cast cannot supply the type of an assignment pattern",
                    ));
                };
                let data = &types.aliases[&id.name];
                // Record members bind after the selected generate body is known.
                if data.aggregate.is_some() || data.record.is_some() {
                    return Ok(());
                }
                if data.enumeration.is_some() || !data.unpacked.is_empty() {
                    return Err(error(
                        span,
                        "expected a packed array type for assignment pattern",
                    ));
                }
                let axes = if let Some(mut outer) = data.range.clone() {
                    flatten_range(&mut outer, &data.inner, &self.constants, self.time_scale)?
                } else {
                    std::sync::Arc::from([])
                };
                return self.pattern(&mut cast.operand, &axes, None, data.integral.is_two_state());
            }
            Target::Signing(_) => {
                return Err(error(span, "assignment pattern requires a data type"));
            }
            _ => return Ok(()),
        };
        self.pattern(&mut cast.operand, axis.as_slice(), None, binary)
    }
}
