//! Capture a read-modify-write destination before evaluating the operator.
//! These temporary SSA variables exist only while lowering one statement.
//! They do not create signals, drivers, frame slots or new activation points.
use super::*;
use crate::ast::{DigitalExpr, Identifier, PackedSelect};

impl ProcessLowerer<'_> {
    pub(super) fn indexed_update(&mut self, block: BlockId, assign: &DigitalAssign) {
        debug_assert!(assign.timing.is_none());
        let mut target = assign.target.clone();
        let mut expression = assign.value.clone();
        // A two-state member in a four-state container converts the final
        // result after the update, as well as the selected bit on read.
        let operator = uncast(&mut expression);
        let left = match operator {
            Expression::Binary(binary) => &mut binary.left,
            Expression::Digital(DigitalExpr::ArithmeticShiftRight(shift)) => &mut shift.left,
            _ => {
                self.invariant("an update requires a binary operator", assign.span);
                return;
            }
        };
        self.scopes.push(Vec::new());
        self.capture_selectors(block, &mut target);
        *uncast(left) = target.read_expression();
        let value = if self.lvalue_is_real(&target) {
            self.real_expression(block, &expression)
        } else {
            let width = self.lvalue_width(&target);
            self.assigned_value(block, &expression, width)
        };
        self.write(block, &target, value, false);
        self.scopes.pop();
    }

    /// SV 11.4.2. Both forms update the same variable. Only the value
    /// passed on to the enclosing expression differs. Evaluate all indices
    /// before reading the old value, once, even across an inlined call.
    pub(super) fn expression_step(
        &mut self,
        block: BlockId,
        step: crate::ast::ExpressionStep,
        operand: &Expression,
        shape: expressions::Shape,
    ) -> ValueId {
        if self.calls.observing || self.calls.stack.is_empty() {
            self.error(
                "an increment or decrement requires a procedural context",
                operand.span(),
            );
            return self.unknown(shape.width.max(1));
        }
        let Some(mut target) = crate::semantic::digital_routines::expression_as_lvalue(operand)
        else {
            self.error("an increment or decrement needs a variable", operand.span());
            return self.unknown(shape.width.max(1));
        };
        self.scopes.push(Vec::new());
        self.capture_selectors(block, &mut target);
        let read = target.read_with_view(operand);
        let (before, after) = if shape.real {
            let left = self.real_expression(block, &read);
            let right = self.real_constant(1.0);
            let op = if step.increment {
                RealArithmeticOp::Add
            } else {
                RealArithmeticOp::Sub
            };
            let next = self.builder.push(
                block,
                CfgValueType::Real,
                CfgValueKind::DigitalRealArithmetic { op, left, right },
            );
            (left, next)
        } else {
            let width = shape.width;
            let left = self.expression(block, &read);
            let right = self.builder.push_leaf(
                CfgValueType::FourState { width },
                CfgValueKind::FourStateConstant(FourStateValue::from_u64(width, 1)),
            );
            let op = if step.increment {
                ArithmeticOp::Add
            } else {
                ArithmeticOp::Sub
            };
            let next = self.builder.push(
                block,
                CfgValueType::FourState { width },
                CfgValueKind::DigitalArithmetic {
                    op,
                    left,
                    right,
                    signed: shape.signed,
                },
            );
            (left, next)
        };
        self.write_storage_view(block, &target, after, operand.is_real_member());
        self.scopes.pop();
        if step.prefix { after } else { before }
    }

    /// A real record member is numeric until the final store into the record.
    pub(super) fn write_storage_view(
        &mut self,
        block: BlockId,
        target: &DigitalLValue,
        value: ValueId,
        real_member: bool,
    ) {
        let stored = if real_member {
            self.builder.push(
                block,
                CfgValueType::FourState {
                    width: REAL_BIT_PATTERN_WIDTH,
                },
                CfgValueKind::DigitalRealToBits { input: value },
            )
        } else {
            value
        };
        self.write(block, target, stored, false);
    }

    pub(super) fn capture_selectors(&mut self, block: BlockId, target: &mut DigitalLValue) {
        Self::visit_selectors(target, &mut |index| self.capture_coordinate(block, index));
    }

    /// For output and inout, retain live index terms even when flattening has
    /// merged them with an update, as in a[i][j++]. Keep conditional and
    /// short-circuit operands together so unchosen calls remain unexecuted.
    pub(super) fn capture_output_selectors(&mut self, block: BlockId, target: &mut DigitalLValue) {
        Self::visit_selectors(target, &mut |index| {
            let mut pending = vec![index];
            while let Some(expr) = pending.pop() {
                let split = match &*expr {
                    Expression::Binary(b) => !matches!(b.op, BinaryOp::And | BinaryOp::Or),
                    Expression::SystemFunction(f) => matches!(
                        f.name.as_str(),
                        crate::ast::PACKED_AXIS_INDEX | crate::ast::PACKED_ROW_INDEX
                    ),
                    Expression::Unary(_) | Expression::Digital(DigitalExpr::IntegralCast(_)) => {
                        true
                    }
                    _ => false,
                };
                if !split {
                    if selector_may_have_effects(expr) {
                        self.capture_coordinate(block, expr);
                    }
                    continue;
                }
                match expr {
                    Expression::Binary(b) => {
                        pending.push(&mut b.right);
                        pending.push(&mut b.left);
                    }
                    Expression::SystemFunction(f) => pending.extend(f.args.first_mut()),
                    Expression::Unary(u) => pending.push(&mut u.operand),
                    Expression::Digital(DigitalExpr::IntegralCast(cast)) => {
                        pending.push(&mut cast.operand)
                    }
                    _ => unreachable!(),
                }
            }
        });
    }

    fn visit_selectors(target: &mut DigitalLValue, visit: &mut impl FnMut(&mut Expression)) {
        match target {
            DigitalLValue::Identifier { .. } | DigitalLValue::PartSelect { .. } => {}
            DigitalLValue::BitSelect { index, .. } => visit(index),
            DigitalLValue::ArraySelect(access) => {
                visit(&mut access.index);
                for index in &mut access.additional_indices {
                    visit(index);
                }
                if let PackedSelect::Bit(index) = &mut access.select {
                    visit(index);
                }
            }
            DigitalLValue::IndexedPartSelect(select) => {
                for index in &mut select.indices {
                    visit(index);
                }
                if let Some(member) = select.member.as_deref_mut()
                    && let crate::ast::IndexedPartOrigin::Dynamic { expr: origin, .. } =
                        &mut member.offset
                {
                    visit(origin);
                }
                visit(&mut select.base);
            }
            DigitalLValue::Concat { elements, .. } => {
                for element in elements {
                    Self::visit_selectors(element, visit);
                }
            }
        }
    }

    fn capture_coordinate(&mut self, block: BlockId, index: &mut Expression) {
        if matches!(
            index,
            Expression::Number(_) | Expression::Digital(DigitalExpr::FourState(_))
        ) {
            return;
        }
        let span = index.span();
        // Source identifiers cannot contain NUL. A nested call or a user
        // declaration must never shadow the captured coordinate.
        let name: SmolStr = format!("\0index{}", self.locals.len()).into();
        let shapes = expressions::shapes(self, index);
        let shape = shapes.get(index);
        let mode = expressions::value_mode(shape);
        let value = expressions::lower_prepared(self, block, index, mode, &shapes);
        if shape.real {
            self.declare_real_local(block, Some(name.clone()), span, Some(value));
        } else {
            let bounds = VectorBounds {
                msb: i64::from(self.value_width(value)) - 1,
                lsb: 0,
            };
            self.declare_local(
                block,
                Some(name.clone()),
                routines::RoutineShape::bits(bounds, shape.signed, false),
                span,
                Some(value),
            );
        }
        *index = Expression::Identifier(Identifier { name, span });
    }
}

pub(super) fn selector_may_have_effects(argument: &Expression) -> bool {
    let mut effects = false;
    crate::ast::visit_expression(argument, &mut |expr| match expr {
        Expression::Call(_) => effects = true,
        // Prefix and postfix updates are impure system-function nodes.
        Expression::SystemFunction(call) if call.digital_pure_arity().is_none() => effects = true,
        _ => {}
    });
    effects
}

fn uncast(expr: &mut Expression) -> &mut Expression {
    if let Expression::Digital(DigitalExpr::IntegralCast(cast)) = expr {
        &mut cast.operand
    } else {
        expr
    }
}
