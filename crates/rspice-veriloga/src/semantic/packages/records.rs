//! Bind fixed unpacked records before ordinary integral expression lowering.
//! No runtime field lookup is needed. A drive, copy or return is one value,
//! and a member reference becomes a fixed slice with the member's own type.
use super::*;
use aggregates::number;
use rspice_veriloga_runtime::packed_word::{PackedField, PackedKind, PackedWordLayout};
use std::{cell::RefCell, collections::HashSet, sync::Arc};

type Layout = Arc<PackedWordLayout>;

#[derive(Default)]
pub(crate) struct RecordAccess {
    objects: HashMap<SmolStr, Layout>,
    aliases: HashMap<SmolStr, Layout>,
    nets: HashSet<SmolStr>,
    hidden: RefCell<HashMap<SmolStr, usize>>,
    members: HashMap<SmolStr, Member>,
    driver: Option<SmolStr>,
    result: Option<SmolStr>,
    whole: RefCell<HashSet<Span>>,
    failure: RefCell<Option<SemanticError>>,
}

struct Member {
    object: SmolStr,
    index: Option<Expression>,
    field: PackedField,
}

impl Member {
    fn target(&self, span: Span) -> DigitalLValue {
        let name = self.object.clone();
        let start = self.field.offset;
        let end = start + self.field.width().expect("validated member") - 1;
        let msb = Box::new(number(end.into(), span));
        let lsb = Box::new(number(start.into(), span));
        if let Some(index) = &self.index {
            DigitalLValue::ArraySelect(ArraySelectExpr {
                name,
                index: Box::new(index.clone()),
                additional_indices: Vec::new(),
                select: PackedSelect::Part { msb, lsb },
                span,
            })
        } else {
            DigitalLValue::PartSelect {
                name,
                msb,
                lsb,
                span,
            }
        }
    }

    fn read(&self, span: Span) -> Expression {
        // Direct assignments already convert through encode(). A member
        // used as an expression can also become a routine copy-back target.
        let raw = if self.field.kind == PackedKind::TwoState && self.index.is_none() {
            let width = self.field.width().expect("validated member");
            Expression::Digital(DigitalExpr::IndexedPartSelect(IndexedPartSelectExpr {
                name: self.object.clone(),
                member: Some(Box::new(IndexedPartMember {
                    bounds: (i64::from(width - 1), 0),
                    offset: IndexedPartOrigin::Fixed(self.field.offset),
                    coerce: true,
                })),
                indices: Vec::new(),
                base: Box::new(number(0, span)),
                width: Box::new(number(width.into(), span)),
                ascending: true,
                span,
            }))
        } else {
            self.target(span).read_expression()
        };
        if self.field.kind == PackedKind::Real && self.index.is_none() {
            IntegralCastTarget::RealMember.apply(raw)
        } else if self.field.kind == PackedKind::Real {
            real_conversion("$bitstoreal", raw)
        } else if self.field.signed {
            IntegralCastTarget::SignedMember.apply(raw)
        } else {
            raw
        }
    }
}

fn real_conversion(name: &'static str, value: Expression) -> Expression {
    Expression::SystemFunction(SystemFunction {
        name: name.into(),
        span: value.span(),
        args: vec![value],
    })
}

fn encode(field: &PackedField, value: Expression) -> Expression {
    if field.kind == PackedKind::Real {
        return real_conversion("$realtobits", value);
    }
    IntegralCastTarget::RecordField {
        width: field.width().expect("validated member"),
        signed: field.signed,
        two_state: field.kind == PackedKind::TwoState,
    }
    .apply(value)
}

impl RecordAccess {
    // A second pass over module uses must not reinterpret a bound local
    // or argument just because the module has a record with that name.
    pub(crate) fn hide(&self, name: &SmolStr) {
        if self.driver.is_none()
            && (self.objects.contains_key(name) || self.aliases.contains_key(name))
        {
            *self.hidden.borrow_mut().entry(name.clone()).or_default() += 1;
        }
    }

    pub(crate) fn restore(&self, name: &SmolStr) {
        let mut hidden = self.hidden.borrow_mut();
        if let Some(count) = hidden.get_mut(name) {
            *count -= 1;
            if *count == 0 {
                hidden.remove(name);
            }
        }
    }

    fn object(&self, name: &str) -> Option<&Layout> {
        self.objects
            .get(name)
            .filter(|_| !self.hidden.borrow().contains_key(name))
    }

    pub(crate) fn override_target(&self, target: &DigitalLValue) {
        if let DigitalLValue::Identifier { name, span } = target
            && let Some(member) = self.members.get(name)
            && self.nets.contains(&member.object)
        {
            self.fail("force or release requires a whole user-defined net", *span);
        }
    }

    fn bind(&mut self, symbol: &SmolStr, path: &HierarchicalName) -> Result<bool, SemanticError> {
        let Some(root) = path.segments.first() else {
            return Ok(false);
        };
        let Some(record) = self.objects.get(&root.name) else {
            return Ok(false);
        };
        if path.absolute || path.branch.is_some() {
            return Ok(false);
        }
        if path.segments.len() != 2
            || path.segments[1].index.is_some()
            || (self.driver.as_ref() == Some(&root.name)) != root.index.is_some()
        {
            return Err(error("expected a single record member".into(), path.span));
        }
        let name = &path.segments[1].name;
        let field = record
            .fields
            .iter()
            .find(|f| f.name == name.as_str())
            .ok_or_else(|| {
                error(
                    format!("record `{}` has no member `{name}`", root.name),
                    path.segments[1].span,
                )
            })?;
        self.members.insert(
            symbol.clone(),
            Member {
                object: root.name.clone(),
                index: root.index.clone(),
                field: field.clone(),
            },
        );
        Ok(true)
    }

    fn fail(&self, message: &str, span: Span) {
        self.failure
            .borrow_mut()
            .get_or_insert_with(|| error(message.into(), span));
    }

    fn finish(self) -> Result<(), SemanticError> {
        self.failure.into_inner().map_or(Ok(()), Err)
    }

    pub(crate) fn allow_whole(&self, value: &Expression) {
        if let Expression::Identifier(id) = value
            && self.object(&id.name).is_some()
        {
            self.whole.borrow_mut().insert(id.span);
        }
    }

    fn cast_type(&self, cast: &IntegralCastExpr) -> Option<&Layout> {
        if let IntegralCastTarget::Width(ty) = &cast.target
            && let Expression::Identifier(id) = ty.as_ref()
        {
            return self.aliases.get(&id.name);
        }
        None
    }

    fn pattern(&self, record: &PackedWordLayout, value: &mut Expression) {
        let span = value.span();
        if let Expression::Digital(DigitalExpr::IntegralCast(cast)) = value
            && self.cast_type(cast).is_some_and(|ty| ty.as_ref() == record)
        {
            *value = std::mem::replace(&mut *cast.operand, number(0, span));
        }
        let source = match value {
            Expression::Identifier(id) if self.driver.as_ref() != Some(&id.name) => Some(&id.name),
            Expression::ArrayAccess(a) if self.driver.as_ref() == Some(&a.array) => Some(&a.array),
            _ => None,
        };
        if let Some(name) = source
            && self.object(name).is_some_and(|ty| ty.as_ref() == record)
        {
            self.whole.borrow_mut().insert(span);
            return;
        }
        let Expression::ArrayLiteral(literal) = value else {
            return self.fail("record assignment requires an assignment pattern or a value of the same record type",span);
        };
        let named = literal.keys.is_some();
        if !literal.assignment_pattern || (!named && literal.elements.len() != record.fields.len())
        {
            return self.fail(
                "expected an assignment pattern with one value per record member",
                span,
            );
        }
        let mut elements = std::mem::take(&mut literal.elements).into_iter();
        let mut by_name = BTreeMap::new();
        if let Some(keys) = literal.keys.take() {
            for (key, item) in Vec::from(keys).into_iter().zip(elements.by_ref()) {
                if by_name.insert(key.clone(), item).is_some() {
                    return self.fail(&format!("duplicate record member `{key}`"), span);
                }
            }
        }
        let default = by_name.remove("default");
        literal.elements.reserve(record.fields.len());
        for field in &record.fields {
            let item = if named {
                by_name
                    .remove(field.name.as_str())
                    .or_else(|| default.clone())
            } else {
                elements.next()
            };
            let Some(ArrayLiteralElement::Value(expr)) = item else {
                return self.fail(
                    &format!(
                        "expected one value per record member, missing `{}`",
                        field.name
                    ),
                    span,
                );
            };
            literal
                .elements
                .push(ArrayLiteralElement::Value(encode(field, expr)));
        }
        if let Some((extra, item)) = by_name.first_key_value() {
            return self.fail(&format!("unknown record member `{extra}`"), item.span());
        }
        literal.assignment_pattern = false;
    }

    pub(crate) fn result(&self, value: &mut Expression) {
        if let Some(name) = &self.result {
            self.initializer(name, value);
        }
    }

    pub(crate) fn assignment(&self, target: &DigitalLValue, value: &mut Expression) {
        if let DigitalLValue::Identifier { name, .. } = target {
            self.initializer(name, value);
        }
    }

    pub(crate) fn initializer(&self, name: &SmolStr, value: &mut Expression) {
        if let Some(record) = self.object(name) {
            self.pattern(record, value);
        } else if let Some(member) = self.members.get(name) {
            *value = encode(&member.field, value.clone());
        }
    }

    fn refuse_select(&self, name: &str, span: Span) {
        if self.object(name).is_some() || self.members.contains_key(name) {
            self.fail("a record must be accessed by member name", span);
        }
    }

    /// Array queries see a member's declared axis, including singleton
    /// ranges. A whole record has no array axis or scalar expression form,
    /// but its integral fields do have a fixed bit-stream size (SV 20.6.2).
    pub(crate) fn query(&self, call: &mut SystemFunction) {
        let dimensions = ArrayQuery::from_name(&call.name).is_some();
        if !dimensions && call.name != "$bits" {
            return;
        }
        let Some(arg) = call.args.first_mut() else {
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

    fn query_source(&self, arg: &mut Expression, dimensions: bool, inherited: bool) {
        let Expression::Identifier(id) = arg else {
            return;
        };
        if let Some(member) = self.members.get(&id.name) {
            if dimensions && let Some((left, right)) = member.field.range {
                let span = id.span;
                let bounds = [number(left, span), number(right, span)];
                // A conditional also compares signing and state domains.
                // Keep its typed field read alongside the original range.
                let (name, args) = if inherited {
                    let [msb, lsb] = bounds;
                    (
                        PACKED_SUBARRAY,
                        vec![Expression::Identifier(id.clone()), msb, lsb],
                    )
                } else {
                    (BITS_TYPE, Vec::from(bounds))
                };
                *arg = Expression::SystemFunction(SystemFunction {
                    name: name.into(),
                    args,
                    span,
                });
            }
            return;
        }
        if self.driver.as_ref() == Some(&id.name) || self.hidden.borrow().contains_key(&id.name) {
            return;
        }
        if let Some(record) = self
            .objects
            .get(&id.name)
            .or_else(|| self.aliases.get(&id.name))
        {
            if dimensions {
                self.fail("an unpacked record has no array dimensions", id.span);
            } else if record
                .fields
                .iter()
                .any(|field| field.kind == PackedKind::Real)
            {
                self.fail("`$bits` requires a record of integral fields", id.span);
            } else {
                self.allow_whole(arg);
            }
        }
    }

    pub(crate) fn read(&self, expr: &mut Expression) {
        match expr {
            Expression::Identifier(id) => {
                if let Some(member) = self.members.get(&id.name) {
                    *expr = member.read(id.span);
                } else if self.object(&id.name).is_some()
                    && self.driver.as_ref() != Some(&id.name)
                    && !self.whole.borrow().contains(&id.span)
                {
                    self.fail("a record cannot be used as a scalar expression", id.span);
                }
            }
            Expression::Digital(DigitalExpr::IntegralCast(cast))
                if self.cast_type(cast).is_some() =>
            {
                self.fail(
                    "an unpacked record cannot be used as a packed cast",
                    cast.span,
                );
            }
            Expression::ArrayAccess(a) if !self.whole.borrow().contains(&a.span) => {
                self.refuse_select(&a.array, a.span)
            }
            Expression::Digital(DigitalExpr::PartSelect(s)) => self.refuse_select(&s.name, s.span),
            Expression::Digital(DigitalExpr::ArraySelect(s)) => self.refuse_select(&s.name, s.span),
            Expression::Digital(DigitalExpr::IndexedPartSelect(s)) => {
                self.refuse_select(&s.name, s.span)
            }
            _ => {}
        }
    }

    pub(crate) fn write(&self, target: &mut DigitalLValue) {
        match target {
            DigitalLValue::Identifier { name, span } => {
                if let Some(member) = self.members.get(name) {
                    *target = member.target(*span);
                }
            }
            DigitalLValue::BitSelect { name, span, .. }
            | DigitalLValue::PartSelect { name, span, .. } => self.refuse_select(name, *span),
            DigitalLValue::ArraySelect(s) => self.refuse_select(&s.name, s.span),
            DigitalLValue::IndexedPartSelect(s) => self.refuse_select(&s.name, s.span),
            DigitalLValue::Concat { elements,span } => {
                if elements.iter().any(|e| matches!(e,DigitalLValue::Identifier{name,..} | DigitalLValue::PartSelect{name,..} if self.objects.contains_key(name))) {
                    self.fail("record destinations cannot be part of a concatenation",*span);
                }
            }
        }
    }
}

pub(super) fn bind_module(module: &mut Module) -> Result<(), SemanticError> {
    let Some(types) = &module.sv_types else {
        return Ok(());
    };
    if !types.aliases.values().any(|ty| ty.record.is_some()) {
        return Ok(());
    }
    let mut access = RecordAccess::default();
    for (name, key) in &types.objects {
        if let Some(layout) = types.aliases.get(key).and_then(|ty| ty.record.as_ref()) {
            access.objects.insert(name.clone(), layout.clone());
        }
    }
    for (key, data) in &types.aliases {
        if let Some(layout) = &data.record {
            access.aliases.insert(key.clone(), layout.clone());
        }
    }
    access.nets.extend(
        module
            .digital_nets
            .iter()
            .flat_map(|n| &n.items)
            .filter(|item| access.objects.contains_key(&item.name))
            .map(|item| item.name.clone()),
    );
    for item in module
        .digital_variables
        .iter()
        .flat_map(|v| &v.items)
        .chain(module.digital_nets.iter().flat_map(|n| &n.items))
    {
        if !item.dimensions.is_empty() && access.objects.contains_key(&item.name) {
            return Err(error(
                "arrays of records are supported only as resolution function inputs".into(),
                item.span,
            ));
        }
    }
    let mut used = Vec::new();
    for (symbol, reference) in &module.pending_hierarchical_references {
        if access.bind(symbol, &reference.source)? {
            used.push(symbol.clone());
        }
    }
    for symbol in used {
        module.pending_hierarchical_references.remove(&symbol);
    }
    crate::parser::rewrite_record_accesses(module, &access);
    access.finish()
}

fn initial(name: SmolStr, layout: &PackedWordLayout, span: Span) -> DigitalStatement {
    let elements = layout
        .fields
        .iter()
        .map(|f| {
            let digit = if f.kind == PackedKind::Bits { 'x' } else { '0' };
            let width = f.width().expect("validated member");
            ArrayLiteralElement::Value(Expression::Number(NumberLit {
                raw: format!("{width}'b{digit}").into(),
                value: 0.0,
                span,
            }))
        })
        .collect();
    DigitalStatement::BlockingAssign(DigitalAssign {
        target: DigitalLValue::Identifier { name, span },
        value: Expression::ArrayLiteral(ArrayLiteralExpr {
            elements,
            keys: None,
            assignment_pattern: false,
            span,
        }),
        timing: None,
        read_modify_write: false,
        span,
    })
}

pub(super) fn bind_routine<T: std::borrow::Borrow<SvPackedType>>(
    function: &mut DigitalRoutine,
    typed: TypedRoutine,
    mut lookup: impl FnMut(&TypeRef) -> Result<T, SemanticError>,
) -> Result<(), SemanticError> {
    let mut access = RecordAccess::default();
    let mut init = Vec::new();
    if let DigitalRoutineKind::Function(ty) = &function.kind
        && let Some(record) = &ty.record
    {
        access.result = Some(function.name.clone());
        access.objects.insert(function.name.clone(), record.clone());
        init.push(initial(function.name.clone(), record, function.span));
    }
    for arg in &function.arguments {
        if let Some(layout) = &arg.ty.record {
            if !arg.dynamic_array || access.driver.is_some() {
                return Err(error(
                    "record arguments are supported only as a resolution function driver array"
                        .into(),
                    function.span,
                ));
            }
            access.objects.insert(arg.name.clone(), layout.clone());
            access.driver = Some(arg.name.clone());
        }
    }
    for (index, target) in typed.locals {
        let resolved = lookup(&target)?;
        let data = resolved.borrow();
        if let Some(layout) = &data.record {
            access
                .aliases
                .insert(target.written().into(), layout.clone());
        }
        let decl = function.digital_variables.get_mut(index).ok_or_else(|| {
            error(
                "missing declaration for typed routine local".into(),
                target.span,
            )
        })?;
        if data.aggregate.is_some() || !data.unpacked.is_empty() {
            return Err(error(
                "expected a fixed record or packed integral local type".into(),
                target.span,
            ));
        }
        if !data.inner.is_empty() || data.signed_element.is_some() {
            let patterns = std::sync::Arc::make_mut(
                function
                    .pattern_targets
                    .get_or_insert_with(Default::default),
            );
            patterns
                .names
                .extend(decl.items.iter().map(|item| item.name.clone()));
            patterns
                .locals
                .insert((decl.span.source.raw(), decl.span.start), target);
            continue;
        }
        if let Some(enumeration) = &data.enumeration {
            let enums =
                std::sync::Arc::make_mut(function.enums.get_or_insert_with(Default::default));
            for item in &decl.items {
                if !item.dimensions.is_empty() {
                    return Err(error("expected a scalar enum local".into(), item.span));
                }
                enums.variables.insert(item.name.clone(), enumeration.span);
            }
        }
        decl.kind = DigitalVariableKind::Integral(data.integral);
        decl.range = data.range.clone();
        decl.signedness = data.signedness;
        if let Some(record) = &data.record {
            for item in &decl.items {
                if !item.dimensions.is_empty() {
                    return Err(error("expected a scalar record local".into(), item.span));
                }
                access.objects.insert(item.name.clone(), record.clone());
                if item.init.is_none() {
                    init.push(initial(item.name.clone(), record, item.span));
                }
            }
        }
    }
    for (symbol, path) in typed.members {
        if !access.bind(&symbol, &path)? {
            return Err(error("expected a record member".into(), path.span));
        }
    }
    if access.objects.is_empty() {
        return Ok(());
    }
    if access.driver.is_none() || access.result.is_none() || !function.automatic {
        return Err(error(
            "records in functions require an automatic resolution function".into(),
            function.span,
        ));
    }
    crate::parser::rewrite_record_routine(function, &access);
    access.finish()?;
    let span = function.span;
    init.push(std::mem::replace(
        &mut function.body,
        DigitalStatement::Null(span),
    ));
    function.body = DigitalStatement::Block(DigitalBlock {
        name: None,
        variables: Vec::new(),
        digital_variables: Vec::new(),
        statements: init,
        span,
    });
    Ok(())
}
