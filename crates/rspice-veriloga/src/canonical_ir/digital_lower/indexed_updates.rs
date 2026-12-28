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
        let read = target.read_expression();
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
            let mut left = self.expression(block, &read);
            // The lvalue strips the internal element cast. Restore it
            // on the captured read, so an invalid bit index reads zero.
            if let Expression::Digital(DigitalExpr::IntegralCast(cast)) = operand
                && matches!(cast.target, crate::ast::IntegralCastTarget::TwoStateElement)
            {
                left = self.convert_two_state(block, left);
            }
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
        self.write(block, &target, after, false);
        self.scopes.pop();
        if step.prefix { after } else { before }
    }

    pub(super) fn capture_selectors(&mut self, block: BlockId, target: &mut DigitalLValue) {
        match target {
            DigitalLValue::Identifier { .. } | DigitalLValue::PartSelect { .. } => {}
            DigitalLValue::BitSelect { index, .. } => self.capture_coordinate(block, index),
            DigitalLValue::ArraySelect(access) => {
                self.capture_coordinate(block, &mut access.index);
                for index in &mut access.additional_indices {
                    self.capture_coordinate(block, index);
                }
                if let PackedSelect::Bit(index) = &mut access.select {
                    self.capture_coordinate(block, index);
                }
            }
            DigitalLValue::IndexedPartSelect(select) => {
                for index in &mut select.indices {
                    self.capture_coordinate(block, index);
                }
                if let Some(member) = select.member.as_deref_mut()
                    && let crate::ast::IndexedPartOrigin::Dynamic(origin) = &mut member.offset
                {
                    self.capture_coordinate(block, origin);
                }
                self.capture_coordinate(block, &mut select.base);
            }
            DigitalLValue::Concat { elements, .. } => {
                for element in elements {
                    self.capture_selectors(block, element);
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

fn uncast(expr: &mut Expression) -> &mut Expression {
    if let Expression::Digital(DigitalExpr::IntegralCast(cast)) = expr {
        &mut cast.operand
    } else {
        expr
    }
}
