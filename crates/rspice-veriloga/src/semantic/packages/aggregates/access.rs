//! A member path has already been parsed as a candidate hierarchical
//! reference. Consume only paths rooted at an object of aggregate type.
use super::*;
use std::cell::RefCell;

pub(super) struct Field<'a> {
    name: SmolStr,
    offset: u32,
    pub(super) layout: &'a Layout,
    coerce: bool,
    whole: bool,
    array_index: Option<Expression>,
}
pub(crate) struct Access<'a> {
    pub(super) arrays: HashMap<SmolStr, usize>,
    pub(super) packed_arrays: HashMap<SmolStr, VectorBounds>,
    pub(super) objects: BTreeMap<SmolStr, &'a Layout>,
    pub(super) fields: BTreeMap<SmolStr, Field<'a>>,
    pub(super) methods: BTreeMap<SmolStr, enum_methods::Method>,
    pub(super) shapes: Shapes,
    layouts: &'a BTreeMap<SmolStr, Layout>,
    failure: RefCell<Option<SemanticError>>,
}

impl<'a> Access<'a> {
    pub(super) fn new(shapes: Shapes, layouts: &'a BTreeMap<SmolStr, Layout>) -> Self {
        Self {
            shapes,
            layouts,
            methods: Default::default(),
            objects: Default::default(),
            arrays: Default::default(),
            packed_arrays: Default::default(),
            fields: Default::default(),
            failure: Default::default(),
        }
    }
    pub(super) fn resolve(
        &self,
        r: &ScopedHierarchicalReference,
        object: &SmolStr,
        arrays: &HashMap<SmolStr, (VectorBounds, VectorBounds)>,
    ) -> Result<Option<Field<'a>>, SemanticError> {
        if r.source.absolute || r.source.branch.is_some() || r.source.segments.len() < 2 {
            return Ok(None);
        }
        let first = &r.source.segments[0];
        let Some(mut layout) = self.objects.get(object).copied() else {
            return Ok(None);
        };
        if self.packed_arrays.contains_key(object) && first.index.is_none() {
            return Err(error(
                "a packed struct array requires an index before member selection".into(),
                first.span,
            ));
        }
        let object_width = layout.bounds.width();
        let storage_two_state = layout.two_state;
        let mut offset = match (arrays.get(object), r.scopes.first().and_then(|s| s.index)) {
            (None, None) => 0,
            (Some((rows, _)), Some(row)) if rows.contains(row) => {
                rows.checked_position_of(row).unwrap() as u32 * layout.bounds.width()
            }
            _ => {
                return Err(error(
                    "packed member selection requires a valid record index".into(),
                    first.span,
                ));
            }
        };
        let mut coerce = false;
        for segment in &r.source.segments[1..] {
            if layout.packed.is_some() {
                return Err(error(
                    "a packed array requires an element before member access".into(),
                    segment.span,
                ));
            }
            if segment.index.is_some() {
                return Err(error(
                    "a packed member may only have a final bit or part select".into(),
                    segment.span,
                ));
            }
            let field = layout
                .members
                .iter()
                .find(|f| f.name == segment.name)
                .ok_or_else(|| {
                    error(
                        format!("no packed member `{}` of `{}`", segment.name, layout.key),
                        segment.span,
                    )
                })?;
            coerce = field.data.two_state && !storage_two_state;
            layout = &field.data;
            offset += field.offset;
        }
        Ok(Some(Field {
            name: object.clone(),
            offset,
            layout,
            coerce,
            array_index: if first.index.is_some() && !arrays.contains_key(object) {
                Some(
                    r.index_dependencies
                        .first()
                        .ok_or_else(|| error("missing array coordinate".into(), first.span))?
                        .clone(),
                )
            } else {
                None
            },
            whole: first.index.is_none()
                && !arrays.contains_key(object)
                && object_width == layout.bounds.width(),
        }))
    }

    fn check<T>(&self, result: Result<T, SemanticError>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(err) => {
                let mut failure = self.failure.borrow_mut();
                if failure.is_none() {
                    *failure = Some(err);
                }
                None
            }
        }
    }
    pub(super) fn finish(self) -> Result<(), SemanticError> {
        self.failure.into_inner().map_or(Ok(()), Err)
    }

    pub(crate) fn assignment(&self, target: &DigitalLValue, value: &mut Expression) {
        if let DigitalLValue::Identifier { name, .. } = target {
            self.initializer(name, value);
        } else if let DigitalLValue::BitSelect { name, .. } = target
            && self
                .fields
                .get(name)
                .is_some_and(|f| f.coerce && f.layout.packed.is_none())
        {
            *value = IntegralCastTarget::Integral(SvIntegralType::Bit).apply(value.clone());
        } else if matches!(value, Expression::ArrayLiteral(lit) if lit.assignment_pattern) {
            let (name, rank) = match target {
                DigitalLValue::BitSelect { name, .. } => (name, 1),
                DigitalLValue::ArraySelect(s) if matches!(s.select, PackedSelect::Bit(_)) => {
                    (&s.name, 2 + s.additional_indices.len())
                }
                _ => return,
            };
            if rank == 1 && self.packed_arrays.contains_key(name) {
                if let Some(layout) = self.objects.get(name) {
                    self.check(layout.pattern(value, None, &self.shapes));
                }
            } else if self.arrays.get(name) == Some(&rank) {
                self.initializer(name, value);
            }
        }
    }
    pub(crate) fn initializer(&self, name: &SmolStr, value: &mut Expression) {
        if let Some(field) = self.fields.get(name) {
            self.check(field.layout.pattern(value, None, &self.shapes));
            if field.coerce {
                *value = field.layout.cast(value.clone());
            }
        } else if let Some(layout) = self.objects.get(name) {
            self.check(layout.pattern(value, self.packed_arrays.get(name).copied(), &self.shapes));
        }
    }

    pub(crate) fn typed_pattern(&self, cast: &mut IntegralCastExpr) {
        if let IntegralCastTarget::Width(t) = &cast.target
            && let Expression::Identifier(id) = t.as_ref()
            && let Some(layout) = self.layouts.get(&id.name)
        {
            self.check(layout.pattern(&mut cast.operand, None, &self.shapes));
        }
    }

    /// A member's declared type has its original bounds, whereas a slice of
    /// the backing vector is normalized to [width-1:0]. The selector of an
    /// unpacked element isn't evaluated by an object query.
    pub(crate) fn query(&self, function: &mut SystemFunction) {
        if !function.is_object_query() {
            return;
        }
        let dimensions = ArrayQuery::from_name(&function.name).is_some();
        let Some(arg) = function.args.first_mut() else {
            return;
        };
        if dimensions {
            arg.visit_dimension_sources_mut(|source, inherited| {
                self.query_source(source, true, inherited)
            });
        } else {
            self.query_source(arg, false, false);
        }
    }

    fn query_source(&self, source: &mut Expression, dimensions: bool, inherited: bool) {
        if let Expression::Identifier(id) = source
            && let Some(member) = self.fields.get(&id.name)
            && (member.layout.packed.is_none() || !dimensions)
        {
            if inherited || member.array_index.is_some() {
                // Keep the expression and any unevaluated array index for
                // validation with the field's declared packed type.
                let span = id.span;
                let read = std::mem::replace(source, number(0, span));
                *source = member.layout.cast(read);
            } else {
                id.name = member.layout.key.clone();
            }
        }
    }

    pub(crate) fn packed_members(
        &self,
    ) -> impl Iterator<Item = (SmolStr, crate::parser::PackedShape)> + '_ {
        self.fields.iter().filter_map(|(symbol, field)| {
            let shape = field.layout.packed.as_ref()?;
            Some((symbol.clone(), shape.clone()))
        })
    }

    pub(crate) fn member_origin(
        &self,
        symbol: &SmolStr,
    ) -> Option<crate::parser::MemberOrigin<'_>> {
        let field = self.fields.get(symbol)?;
        Some(crate::parser::MemberOrigin {
            name: &field.name,
            offset: field.offset,
            coerce: field.coerce,
            index: field.array_index.as_ref(),
        })
    }

    pub(super) fn enum_field(
        &self,
        reference: &ScopedHierarchicalReference,
        object: &SmolStr,
        rows: &HashMap<SmolStr, (VectorBounds, VectorBounds)>,
    ) -> Result<Expression, SemanticError> {
        let span = reference.source.span;
        let field = self
            .resolve(reference, object, rows)?
            .ok_or_else(|| error("unresolved packed enum field".into(), span))?;
        Ok(field
            .target(&self.shapes, Select::Whole, span)?
            .read_expression())
    }

    pub(crate) fn has_enum_methods(&self) -> bool {
        !self.methods.is_empty()
    }

    pub(crate) fn read(&self, expr: &mut Expression, scope: &HashMap<SmolStr, SmolStr>) {
        if !self.methods.is_empty() {
            let span = expr.span();
            let site = match expr {
                Expression::Call(call) => self
                    .methods
                    .get(&call.name)
                    .map(|m| (m, call.args.as_slice())),
                Expression::Identifier(id) => {
                    self.methods.get(&id.name).map(|m| (m, [].as_slice()))
                }
                _ => None,
            };
            if let Some((method, args)) = site {
                if let Some(value) = self.check(method.read(scope, args, span)) {
                    *expr = value;
                }
                return;
            }
        }
        // A single default can also fill a packed vector whose width is
        // first resolved in a generated or procedural scope.
        if let Expression::ArrayLiteral(a) = expr
            && let Some(keys) = a.keys.as_deref()
            && !(a.assignment_pattern && matches!(keys, [key] if key == "default"))
        {
            self.check::<()>(Err(error(
                "named assignment pattern requires a packed struct destination".into(),
                a.span,
            )));
            return;
        }
        let span = expr.span();
        let (name, select) = match expr {
            Expression::Identifier(id) => (&id.name, Select::Whole),
            Expression::ArrayAccess(a) => (&a.array, Select::Bit(&a.index)),
            Expression::Digital(DigitalExpr::PartSelect(s)) => {
                (&s.name, Select::Part(&s.msb, &s.lsb))
            }
            Expression::Digital(DigitalExpr::IndexedPartSelect(s)) => (&s.name, Select::Indexed(s)),
            _ => return,
        };
        let Some(field) = self.fields.get(name) else {
            return;
        };
        let signed = matches!(select, Select::Whole) && field.layout.signed;
        let bit = matches!(select, Select::Bit(_)) && field.layout.two_state;
        if let Some(target) = self.check(field.target(&self.shapes, select, span)) {
            let read = target.read_expression();
            *expr = if signed {
                IntegralCastTarget::SignedMember.apply(read)
            } else if bit {
                IntegralCastTarget::TwoStateElement.apply(read)
            } else {
                read
            };
        }
    }
    pub(crate) fn write(&self, target: &mut DigitalLValue) {
        let span = target.span();
        let (name, select) = match target {
            DigitalLValue::Identifier { name, .. } => (&*name, Select::Whole),
            DigitalLValue::BitSelect { name, index, .. } => (&*name, Select::Bit(index)),
            DigitalLValue::PartSelect { name, msb, lsb, .. } => (&*name, Select::Part(msb, lsb)),
            DigitalLValue::IndexedPartSelect(s) => (&s.name, Select::Indexed(s)),
            _ => return,
        };
        if !self.methods.is_empty() && self.methods.contains_key(name) {
            self.check::<()>(Err(error(
                "an enum method result is not assignable".into(),
                span,
            )));
            return;
        }
        if let Some(field) = self.fields.get(name) {
            // A whole union view needs no read-modify-write.
            if field.whole && matches!(select, Select::Whole) {
                *target = DigitalLValue::Identifier {
                    name: field.name.clone(),
                    span,
                };
            } else if let Some(slice) = self.check(field.target(&self.shapes, select, span)) {
                *target = slice;
            }
        }
    }
}

enum Select<'a> {
    Whole,
    Bit(&'a Expression),
    Part(&'a Expression, &'a Expression),
    Indexed(&'a IndexedPartSelectExpr),
}

impl Field<'_> {
    fn indexed_target(
        &self,
        base: &Expression,
        width: i64,
        ascending: bool,
        span: Span,
    ) -> DigitalLValue {
        let bounds = self.layout.bounds;
        DigitalLValue::IndexedPartSelect(IndexedPartSelectExpr {
            name: self.name.clone(),
            member: Some(Box::new(IndexedPartMember {
                bounds: (bounds.msb, bounds.lsb),
                offset: IndexedPartOrigin::Fixed(self.offset),
                coerce: self.coerce,
            })),
            indices: self.array_index.iter().cloned().collect(),
            base: Box::new(base.clone()),
            width: Box::new(number(width, span)),
            ascending,
            span,
        })
    }

    fn target(
        &self,
        shapes: &Shapes,
        select: Select<'_>,
        span: Span,
    ) -> Result<DigitalLValue, SemanticError> {
        let bounds = self.layout.bounds;
        let err = || {
            error(
                "packed member selection exceeds its declared range or has reversed direction"
                    .into(),
                span,
            )
        };
        let index = |i: i64| -> Result<_, SemanticError> {
            if !bounds.contains(i) {
                return Err(err());
            }
            Ok(i64::from(self.offset) + bounds.checked_position_of(i).unwrap())
        };
        let (msb, lsb) = match select {
            // Keep conversion on the target itself for updates and routine
            // copy-back, including members nested under a two-state field.
            Select::Whole if self.coerce => {
                let base = number(bounds.msb.min(bounds.lsb), span);
                return Ok(self.indexed_target(&base, bounds.width().into(), true, span));
            }
            Select::Whole => (index(bounds.msb)?, index(bounds.lsb)?),
            Select::Bit(bit) if self.coerce => return Ok(self.indexed_target(bit, 1, true, span)),
            Select::Bit(bit) => {
                let Ok(n) = shapes.integer(bit).and_then(index) else {
                    return Ok(self.indexed_target(bit, 1, true, span));
                };
                (n, n)
            }
            Select::Part(a, b) => {
                let (msb, lsb) = (shapes.integer(a)?, shapes.integer(b)?);
                let len = msb.abs_diff(lsb);
                if len >= u64::from(MAX_DIGITAL_VECTOR_WIDTH)
                    || (msb != lsb && (msb > lsb) != (bounds.msb >= bounds.lsb))
                {
                    return Err(err());
                }
                if self.coerce || !bounds.contains(msb) || !bounds.contains(lsb) {
                    return Ok(self.indexed_target(b, len as i64 + 1, msb >= lsb, span));
                }
                (index(msb)?, index(lsb)?)
            }
            Select::Indexed(sel) => {
                if !sel.indices.is_empty() {
                    return Err(err());
                }
                let size = shapes.integer(&sel.width)?;
                if size < 1 || size > i64::from(MAX_DIGITAL_VECTOR_WIDTH) {
                    return Err(err());
                }
                let fast = shapes.integer(&sel.base).ok().and_then(|base| {
                    let end = base.checked_add(if sel.ascending { size - 1 } else { 1 - size })?;
                    Some((index(base).ok()?, index(end).ok()?))
                });
                let Some((l, r)) = fast.filter(|_| !self.coerce) else {
                    return Ok(self.indexed_target(&sel.base, size, sel.ascending, span));
                };
                (l.max(r), l.min(r))
            }
        };
        if msb < lsb {
            return Err(err());
        }
        if let Some(index) = &self.array_index {
            return Ok(DigitalLValue::IndexedPartSelect(IndexedPartSelectExpr {
                name: self.name.clone(),
                member: None,
                indices: vec![index.clone()],
                base: Box::new(number(lsb, span)),
                width: Box::new(number(msb - lsb + 1, span)),
                ascending: true,
                span,
            }));
        }
        Ok(DigitalLValue::PartSelect {
            name: self.name.clone(),
            msb: Box::new(number(msb, span)),
            lsb: Box::new(number(lsb, span)),
            span,
        })
    }
}
