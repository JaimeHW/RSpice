//! Checked source coordinates for continuous array reads and writes.
use super::*;
use crate::canonical_ir::digital_lower::ElaborationDependencies;

impl SemanticAnalyzer {
    /// An escaped identifier may itself be a cell label, e.g. `\a[0] `.
    /// Keep the declaration and all parameter bindings unchanged. Give only
    /// the conflicting array's cells a space before the first subscript.
    pub(super) fn prepare_array_storage_names(&mut self, module: &Module) {
        self.escaped_cells.clone_from(&module.escaped_cell_names);
        // A generated scope may have qualified a declaration since parsing.
        if !self.escaped_cells.is_empty() {
            self.escaped_cells.extend(
                module
                    .variables
                    .iter()
                    .flat_map(|decl| &decl.items)
                    .filter(|item| item.name.ends_with(']'))
                    .map(|item| item.name.clone()),
            );
        }
    }

    pub(super) fn array_name_conflicts(&self, name: &str) -> bool {
        if self.escaped_cells.is_empty() {
            return false;
        }
        // A single prefix lookup keeps storage linear in the authored
        // names, even for a deeply subscripted escaped identifier.
        let prefix = SmolStr::from(format!("{name}["));
        self.escaped_cells
            .range(prefix.clone()..)
            .next()
            .is_some_and(|candidate| candidate.starts_with(prefix.as_str()))
    }

    pub(super) fn array_storage_name(&self, name: &SmolStr) -> SmolStr {
        if self.array_name_conflicts(name) {
            format!("{name} ").into()
        } else {
            name.clone()
        }
    }

    pub(super) fn array_element_owner<'a>(&self, element: &'a str) -> Option<&'a str> {
        if self.escaped_cells.contains(element) {
            return None;
        }
        element.rmatch_indices('[').find_map(|(position, _)| {
            let storage = &element[..position];
            let base = storage.trim_end();
            self.arrays.contains_key(base).then_some(base)
        })
    }

    pub(super) fn analog_array_value_type(
        &self,
        name: &str,
        module: &AnalyzedModule,
    ) -> Option<crate::array_values::ArrayType> {
        use crate::array_values::{ArrayType, ElementType};
        let name = self.resolve_substituted_name(&name.into());
        let array = self.arrays.get(&name)?;
        let dimensions = if array.declared_dimensions.is_empty() {
            vec![(array.lower, array.lower.checked_add(array.len as i64 - 1)?)]
        } else {
            array.declared_dimensions.clone()
        };
        let mut element = match module.variables.get(array.base)?.var_type {
            VarType::Real => ElementType::Real,
            VarType::Integer => ElementType::Integral {
                width: 32,
                signed: true,
            },
            VarType::String => ElementType::String,
        };
        if let Some(signal) = module
            .digital
            .signals
            .iter()
            .find(|signal| signal.name == name)
        {
            element = if signal.class.is_real() {
                ElementType::Real
            } else {
                ElementType::Integral {
                    width: signal.width,
                    signed: signal.signedness.is_signed(),
                }
            };
        }
        Some(ArrayType {
            layout: crate::array_index::UnpackedArrayLayout::new(
                &dimensions,
                crate::semantic::max_array_elements(),
            )
            .ok()?,
            element,
        })
    }

    pub(super) fn analyze_whole_array_assignment(
        &mut self,
        assign: &AssignmentStmt,
        module: &mut AnalyzedModule,
        sink: &mut Vec<AnalyzedStatement>,
    ) -> CompileResult<bool> {
        let LValue::Variable { name, span } = &assign.target else {
            return Ok(false);
        };
        let name = self.resolve_substituted_name(name);
        let Some(array) = self.arrays.get(&name).cloned() else {
            return Ok(false);
        };
        if self
            .symbols
            .lookup(&name)
            .is_some_and(|symbol| symbol.kind == SymbolKind::Parameter)
        {
            return Err(self.array_coordinate_error(&name, "is a read-only parameter", *span));
        }
        let target = self
            .analog_array_value_type(&name, module)
            .ok_or_else(|| self.array_coordinate_error(&name, "has no array-value type", *span))?;
        let mut counts = Vec::new();
        let elements = crate::array_values::assignment_elements(
            &assign.value,
            &target,
            |name| self.analog_array_value_type(name, module),
            |expression| {
                counts.push(expression.clone());
                self.array_pattern_count(expression)
            },
        )
        .map_err(|detail| self.array_coordinate_error(&name, &detail, assign.value.span()))?;
        self.protect_array_pattern_counts(&counts, module, assign.span)?;
        let var_type = module.variables[array.base].var_type;
        let mut captured = Vec::with_capacity(elements.len());
        // Capture every RHS before modifying any destination, including self
        // permutations and expressions with function output/inout effects. A
        // whole array copies cell to cell: its cells are the destination's
        // own or none of them.
        let copied = matches!(assign.value, Expression::Identifier(_));
        for expression in elements {
            if copied {
                captured.push(expression);
                continue;
            }
            let temp = self.temporary_name("$rspice$array_value$");
            self.register_function_temp(module, temp.clone(), var_type, *span)?;
            self.analyze_assignment(
                &AssignmentStmt {
                    target: LValue::Variable {
                        name: temp.clone(),
                        span: *span,
                    },
                    value: expression,
                    span: assign.span,
                },
                module,
                sink,
            )?;
            captured.push(Expression::Identifier(Identifier {
                name: temp,
                span: *span,
            }));
        }
        let group = self
            .assignment_events
            .has_counter(&name)
            .then(|| self.next_analog_site().0);
        for (ordinal, value) in captured.into_iter().enumerate() {
            let slot = target
                .layout
                .declaration_slot(ordinal)
                .expect("array assignment element");
            let previous = self.occurrence_source;
            self.occurrence_source =
                group.map(|group| crate::analog_occurrences::AnalogOccurrenceSource {
                    group,
                    member: ordinal as u32,
                });
            let result = self.analyze_assignment(
                &AssignmentStmt {
                    target: function_arrays::array_cell(&name, &array, slot, *span),
                    value,
                    span: assign.span,
                },
                module,
                sink,
            );
            self.occurrence_source = previous;
            result?;
        }
        Ok(true)
    }

    pub(super) fn array_coordinate_error(
        &self,
        name: &str,
        detail: &str,
        span: Span,
    ) -> CompileError {
        CompileError::Semantic(SemanticError::new(
            SemanticErrorKind::InvalidExpression(format!("array '{name}' {detail}")),
            span,
        ))
    }

    pub(super) fn array_element_name(name: &str, array: &AnalyzedArray, index: i64) -> SmolStr {
        if array.dimensions.is_empty() {
            return format!("{name}[{index}]").into();
        }
        let shape = crate::array_index::UnpackedArrayLayout::new(
            &array.dimensions,
            crate::semantic::max_array_elements(),
        )
        .expect("validated array shape");
        crate::array_index::element_name(name, &shape, index as usize).into()
    }

    pub(super) fn array_initializer_values<'a>(
        &mut self,
        item: &'a VariableItem,
        module: &mut AnalyzedModule,
    ) -> CompileResult<Vec<(usize, &'a Expression)>> {
        let mut bounds = Vec::with_capacity(item.dimensions.len());
        for dimension in &item.dimensions {
            let mut axis = Vec::with_capacity(2);
            for expression in [&dimension.start, &dimension.end] {
                let expression = constant_dependencies::bound_expression(self, expression)
                    .ok_or_else(|| {
                        self.array_coordinate_error(
                            &item.name,
                            "requires constant bounds",
                            item.span,
                        )
                    })?;
                let value = crate::canonical_ir::digital_lower::elaboration_constant(
                    &expression,
                    &self.digital_selector_constants,
                    self.current_time_scale,
                )
                .and_then(|value| match value {
                    crate::numeric_literal::NumericLiteralValue::Integer(value) => Some(value),
                    crate::numeric_literal::NumericLiteralValue::Real(value) => {
                        ConstantValue::Real(value).as_exact_i64()
                    }
                })
                .ok_or_else(|| {
                    self.array_coordinate_error(&item.name, "requires integer bounds", item.span)
                })?;
                axis.push(value);
            }
            bounds.push((axis[0], axis[1]));
        }
        let shape = crate::array_index::UnpackedArrayLayout::new(
            &bounds,
            crate::semantic::max_array_elements(),
        )
        .map_err(|_| {
            self.array_coordinate_error(&item.name, "has an invalid initializer shape", item.span)
        })?;
        let initializer = item.init.as_ref().expect("array initializer");
        let mut counts = Vec::new();
        let elements =
            crate::array_values::initializer_elements(initializer, &shape, |expression| {
                counts.push(expression.clone());
                self.array_pattern_count(expression)
            })
            .map_err(|reason| {
                self.array_coordinate_error(&item.name, &reason, initializer.span())
            })?;
        self.protect_array_pattern_counts(&counts, module, initializer.span())?;
        Ok(elements
            .into_iter()
            .enumerate()
            .map(|(ordinal, expression)| {
                (
                    shape.declaration_slot(ordinal).expect("array element"),
                    expression,
                )
            })
            .collect())
    }

    pub(super) fn array_pattern_count(&self, expression: &Expression) -> Option<i64> {
        let expression = constant_dependencies::bound_expression(self, expression)?;
        self.declared_array_pattern_count(&expression)
    }

    pub(super) fn declared_array_pattern_count(&self, expression: &Expression) -> Option<i64> {
        match crate::canonical_ir::digital_lower::elaboration_constant(
            expression,
            &self.digital_selector_constants,
            self.current_time_scale,
        )? {
            crate::numeric_literal::NumericLiteralValue::Integer(value) => Some(value),
            crate::numeric_literal::NumericLiteralValue::Real(_) => None,
        }
    }

    fn protect_array_pattern_counts(
        &self,
        counts: &[Expression],
        module: &mut AnalyzedModule,
        span: Span,
    ) -> CompileResult<()> {
        if let Some((dependencies, span)) = self.array_pattern_dependencies(counts, span)? {
            constant_dependencies::protect(module, &dependencies, span)?;
        }
        Ok(())
    }

    /// The parameters the replication counts of one pattern read.
    pub(super) fn array_pattern_dependencies(
        &self,
        counts: &[Expression],
        span: Span,
    ) -> CompileResult<Option<(ElaborationDependencies, Span)>> {
        if counts.is_empty() {
            return Ok(None);
        }
        crate::canonical_ir::digital_lower::expression_dependencies(
            &self.digital_selector_constants,
            self.current_time_scale,
            counts,
        )
        .map(|dependencies| Some((dependencies, span)))
        .map_err(|detail| self.array_coordinate_error("assignment pattern", &detail, span))
    }

    pub(super) fn lower_array_coordinates(
        &mut self,
        name: &str,
        dimensions: &[(i64, i64)],
        indices: &[&Expression],
        span: Span,
    ) -> CompileResult<Expression> {
        let shape = crate::array_index::UnpackedArrayLayout::new(
            dimensions,
            crate::semantic::max_array_elements(),
        )
        .map_err(|_| self.array_coordinate_error(name, "has an invalid coordinate layout", span))?;
        if indices.len() != dimensions.len() {
            return Err(self.array_coordinate_error(
                name,
                &format!("requires {} unpacked indices", dimensions.len()),
                span,
            ));
        }
        let mut offset = None;
        for (axis, index) in shape.axes().iter().zip(indices) {
            let index = self.lower_packed_selector(index)?;
            let lower = axis.left.min(axis.right);
            let coordinate = if let Some(index) = self.constant_array_index(&index, name)? {
                let value =
                    crate::array_index::checked_integer_array_slot(index, 0, axis.len(), lower)
                        .map_err(|_| {
                            self.array_coordinate_error(
                                name,
                                &format!(
                                    "index {index} is outside [{lower}:{}]",
                                    axis.left.max(axis.right)
                                ),
                                span,
                            )
                        })?;
                Self::number_expr(value as f64, span)
            } else {
                Expression::Unary(UnaryExpr {
                    op: UnaryOp::ArrayIndex {
                        lower,
                        len: axis.len() as u32,
                    },
                    operand: Box::new(index),
                    span,
                })
            };
            let term = if axis.stride() == 1 {
                coordinate
            } else {
                Self::binary_expr(
                    BinaryOp::Mul,
                    coordinate,
                    Self::number_expr(axis.stride() as f64, span),
                )
            };
            offset = Some(match offset {
                Some(left) => Self::binary_expr(BinaryOp::Add, left, term),
                None => term,
            });
        }
        Ok(offset.expect("nonempty array rank"))
    }

    pub(super) fn lower_shaped_array_read(
        &mut self,
        select: &ArraySelectExpr,
    ) -> CompileResult<Option<Expression>> {
        if self.is_symbolic_array(&select.name) {
            let PackedSelect::Bit(last) = &select.select else {
                return Err(self.array_coordinate_error(
                    &select.name,
                    "takes one index for each dimension",
                    select.span,
                ));
            };
            let indices: Vec<_> = std::iter::once(select.index.as_ref())
                .chain(&select.additional_indices)
                .chain([last.as_ref()])
                .collect();
            return self
                .lower_symbolic_array_read(&select.name, &indices, select.span)
                .map(Some);
        }
        let name = self.resolve_substituted_name(&select.name);
        let dimensions = self
            .arrays
            .get(&name)
            .map(|array| array.dimensions.clone())
            .filter(|dimensions| !dimensions.is_empty())
            .or_else(|| {
                self.discrete_projection
                    .dimensions(&name)
                    .map(<[_]>::to_vec)
            });
        let Some(dimensions) = dimensions else {
            if !select.additional_indices.is_empty() {
                return Err(self.array_coordinate_error(
                    &name,
                    "has too many subscripts",
                    select.span,
                ));
            }
            return Ok(None);
        };
        let Some((indices, packed)) = select.split(dimensions.len()) else {
            return Err(self.array_coordinate_error(
                &name,
                &format!(
                    "requires {} unpacked indices before an optional packed selection",
                    dimensions.len()
                ),
                select.span,
            ));
        };
        let offset = self.lower_array_coordinates(&name, &dimensions, &indices, select.span)?;
        if let Some(packed) = packed {
            return self
                .lower_normalized_packed_analog_read(&name, Some(&offset), packed, select.span)
                .map(Some);
        }
        self.lower_expression(&Expression::ArrayAccess(ArrayAccessExpr {
            normalized: true,
            array: name,
            index: Box::new(offset),
            packed: None,
            discrete_validity: None,
            span: select.span,
        }))
        .map(Some)
    }
}
