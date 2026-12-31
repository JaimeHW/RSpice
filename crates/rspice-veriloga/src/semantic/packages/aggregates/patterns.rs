use super::*;

impl Shapes {
    fn size_pattern(
        &self,
        shape: &crate::parser::PackedShape,
        value: &mut Expression,
    ) -> Result<(), SemanticError> {
        shape
            .size_pattern(value, &self.constants, self.time)
            .map_err(|e| error(e.to_string(), e.span))
    }
}

impl Layout {
    pub(super) fn cast(&self, expr: Expression) -> Expression {
        let span = expr.span();
        Expression::Digital(DigitalExpr::IntegralCast(IntegralCastExpr {
            target: IntegralCastTarget::Width(Box::new(Expression::Identifier(Identifier {
                name: self.key.clone(),
                span,
            }))),
            signing: None,
            operand: Box::new(expr),
            span,
        }))
    }

    /// Size each struct independently, leaving the outer pattern and its
    /// replication counts for the unpacked parameter array checker.
    pub(super) fn element_patterns(
        &self,
        value: &mut Expression,
        shapes: &Shapes,
    ) -> Result<(), SemanticError> {
        match value {
            Expression::Conditional(c) => {
                self.element_patterns(&mut c.then_expr, shapes)?;
                self.element_patterns(&mut c.else_expr, shapes)?;
            }
            Expression::ArrayLiteral(lit) if lit.assignment_pattern => {
                let mut pending = vec![&mut lit.elements];
                while let Some(elements) = pending.pop() {
                    for elem in elements {
                        match elem {
                            ArrayLiteralElement::Value(v) => self.pattern(v, None, shapes)?,
                            ArrayLiteralElement::Replication(r) => pending.push(&mut r.elements),
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Turn the pattern into an ordered concatenation of context-sized
    /// fields. Concatenation itself would give the operands no context.
    pub(super) fn pattern(
        &self,
        value: &mut Expression,
        rows: Option<VectorBounds>,
        shapes: &Shapes,
    ) -> Result<(), SemanticError> {
        if let Expression::Conditional(branch) = value {
            self.pattern(&mut branch.then_expr, rows, shapes)?;
            return self.pattern(&mut branch.else_expr, rows, shapes);
        }
        if self.members.is_empty()
            && !self.union
            && rows.is_none()
            && matches!(value, Expression::ArrayLiteral(a) if a.assignment_pattern)
        {
            // A scalar and an explicit [0:0] field both have width one.
            // Only the latter has an axis for a nested pattern to consume.
            let single;
            let shape = if let Some(shape) = &self.packed {
                shape
            } else {
                let ranges = self.has_range.then_some(self.bounds).into_iter().collect();
                single = crate::parser::PackedShape::member(ranges, self.two_state, None)
                    .expect("field width checked during layout")
                    .0;
                &single
            };
            return shapes.size_pattern(shape, value);
        }
        let Expression::ArrayLiteral(literal) = value else {
            return Ok(());
        };
        if !literal.assignment_pattern {
            return Ok(());
        }
        let span = literal.span;
        if self.packed.is_some() {
            return Err(error(
                "nested packed array field pattern requires an explicit value".into(),
                span,
            ));
        }
        let mut values = Vec::with_capacity(literal.elements.len());
        for item in std::mem::take(&mut literal.elements) {
            let ArrayLiteralElement::Value(v) = item else {
                return Err(error(
                    "replication in packed record patterns is unsupported".into(),
                    span,
                ));
            };
            values.push(v);
        }
        let mut packed = Vec::new();
        if let Some(rows) = rows {
            if literal.keys.is_some() || values.len() != rows.width() as usize {
                return Err(error(
                    format!(
                        "packed array pattern needs {} positional elements",
                        rows.width()
                    ),
                    span,
                ));
            }
            for mut elem in values {
                self.pattern(&mut elem, None, shapes)?;
                packed.push(ArrayLiteralElement::Value(self.cast(elem)));
            }
        } else {
            if self.members.is_empty() || self.union {
                return Err(error(
                    "field patterns need a packed struct destination".into(),
                    span,
                ));
            }
            let mut by_name = BTreeMap::new();
            let named = literal.keys.is_some();
            if let Some(keys) = literal.keys.take() {
                for (key, value) in Vec::from(keys).into_iter().zip(values.drain(..)) {
                    let at = value.span();
                    if by_name.insert(key.clone(), value).is_some() {
                        return Err(error(
                            format!("duplicate assignment pattern key `{key}`"),
                            at,
                        ));
                    }
                }
            } else if values.len() != self.members.len() {
                return Err(error(
                    format!("packed struct pattern needs {} fields", self.members.len()),
                    span,
                ));
            }
            let default = by_name.remove("default");
            let mut positional = values.into_iter();
            for field in &self.members {
                let mut expr = if named {
                    by_name.remove(&field.name).or_else(|| default.clone())
                } else {
                    positional.next()
                }
                .ok_or_else(|| error(format!("missing packed field `{}`", field.name), span))?;
                field.data.pattern(&mut expr, None, shapes)?;
                packed.push(ArrayLiteralElement::Value(field.data.cast(expr)));
            }
            if let Some((key, value)) = by_name.first_key_value() {
                return Err(error(format!("unknown packed field `{key}`"), value.span()));
            }
        }
        literal.elements = packed;
        literal.assignment_pattern = false;
        Ok(())
    }
}
