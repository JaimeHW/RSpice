//! Preserve packed constant calculations at a real conversion boundary.
//!
//! Numeric parameter references remain symbolic. Immutable exact parameters
//! can close a default or a packed operand at a known real conversion boundary.

use super::*;
use crate::canonical_ir::digital_lower::{self, ExpressionShape as Shape};

/// Only values that have no numeric parameter slot may participate here.
/// Numeric parameters stay symbolic even if their current defaults are known.
#[derive(Default)]
pub(super) struct ExactParameterConstants {
    indices: HashMap<SmolStr, usize>,
    source: DigitalConstants,
}

impl ExactParameterConstants {
    /// Exact parameters have no mutable runtime slot. Their supplied state is
    /// fixed by source elaboration just like their value. Numeric queries must
    /// remain symbolic and continue to use the device's given-state ABI.
    pub(super) fn is_given(&self, name: &str) -> Option<bool> {
        self.get(name).map(|parameter| parameter.is_given)
    }

    fn get(&self, name: &str) -> Option<&ParameterDecl> {
        self.indices.get(name).map(|&i| &self.source.definitions[i])
    }

    pub(super) fn source(&self) -> &DigitalConstants {
        &self.source
    }

    pub(super) fn retain(&mut self, declaration: &ParameterDecl, default: Option<&Expression>) {
        let Some(value @ Expression::Digital(DigitalExpr::FourState(_))) = default else {
            return;
        };
        if !declaration.dimensions.is_empty() || declaration.param_type == ParamType::String {
            return;
        }
        self.retain_literal(declaration, value);
    }

    /// A local literal cannot be overridden, even when its analog prologue
    /// uses a binary64 variable. Public numeric parameters never enter here.
    pub(super) fn retain_local_literal(&mut self, declaration: &ParameterDecl, value: &Expression) {
        if !declaration.dimensions.is_empty() || declaration.param_type == ParamType::String {
            return;
        }
        if matches!(
            value,
            Expression::Number(_) | Expression::Digital(DigitalExpr::FourState(_))
        ) {
            self.retain_literal(declaration, value);
        }
    }

    fn retain_literal(&mut self, declaration: &ParameterDecl, value: &Expression) {
        let mut declaration = declaration.clone();
        declaration.default = Some(value.clone());
        self.indices
            .insert(declaration.name.clone(), self.source.definitions.len());
        self.source.definitions.push(declaration);
    }
}

const REAL: Shape = Shape {
    width: 0,
    signed: true,
    short: false,
    real: true,
};

fn integral((width, signed): (u32, bool)) -> Shape {
    Shape {
        width,
        signed,
        short: false,
        real: false,
    }
}

type ShapeTable = HashMap<*const Expression, Shape>;

fn key(value: &Expression) -> *const Expression {
    value
}

impl SemanticAnalyzer {
    /// A default may close over immutable elaboration parameters, but must not
    /// capture a numeric parameter whose runtime value can still be changed.
    pub(super) fn parameter_operand_is_closed(&self, expression: &Expression) -> bool {
        let mut closed = true;
        flow_probes::visit_expression(expression, &mut |value| {
            let name = match value {
                Expression::Identifier(value) => Some(&value.name),
                Expression::ArrayAccess(value) => Some(&value.array),
                Expression::Digital(value) => value.base_name(),
                _ => None,
            };
            if let Some(name) = name {
                // A same-named argument or block variable shadows the module
                // constant. Its value is known only after substitution.
                closed &= self.exact_parameter_constants.indices.contains_key(name)
                    && self.substitution(name).is_none();
            }
        });
        closed
    }

    pub(super) fn fold_real_parameter_operands(
        &self,
        parameter: &ParameterDecl,
        expression: &Expression,
    ) -> Option<Expression> {
        self.size_real_operands(
            expression,
            parameter
                .type_is_explicit
                .then_some(match parameter.param_type {
                    ParamType::Real => REAL,
                    _ => integral((32, true)),
                }),
        )
    }

    pub(super) fn size_analog_operands(
        &self,
        expression: &Expression,
        target: ValueType,
    ) -> Option<Expression> {
        let context = match target {
            ValueType::Real => Some(REAL),
            ValueType::Integer => Some(integral((32, true))),
            _ => None,
        };
        self.size_real_operands(expression, context)
    }

    /// A packed sum in an integer assignment inherits the destination width.
    /// The same sum at a real conversion is self-determined, so resolve it
    /// before analog lowering folds the arithmetic into signed i32 values.
    fn size_real_operands(
        &self,
        expression: &Expression,
        target: Option<Shape>,
    ) -> Option<Expression> {
        if !matches!(
            expression,
            Expression::Identifier(_)
                | Expression::Binary(_)
                | Expression::Unary(_)
                | Expression::Conditional(_)
                | Expression::Call(_)
                | Expression::SystemFunction(_)
                | Expression::Digital(
                    DigitalExpr::Xnor(_)
                        | DigitalExpr::ArithmeticShiftRight(_)
                        | DigitalExpr::Reduction(_)
                )
        ) {
            return None;
        }
        if !self.has_packed_operand(expression) {
            return None;
        }
        let mut rewritten = expression.clone();
        let shapes = self.analog_shapes([&rewritten]);
        self.apply_operand_sizes(&mut rewritten, target, &shapes)
            .then_some(rewritten)
    }

    fn has_packed_operand(&self, expression: &Expression) -> bool {
        let mut packed = false;
        flow_probes::visit_expression(expression, &mut |value| {
            packed |= self.packed_operand(value);
        });
        packed
    }

    /// In a numeric case there is one comparison context for the selector
    /// and all labels. Determine it before capturing the selector or lowering
    /// the first guard. This walk does not execute any label effects.
    pub(super) fn size_case_operands(
        &self,
        case: &CaseStmt,
    ) -> Option<std::vec::IntoIter<Expression>> {
        let operands =
            std::iter::once(&case.expr).chain(case.items.iter().flat_map(|item| &item.matches));
        if !operands.clone().any(|e| self.has_packed_operand(e)) {
            return None;
        }
        let mut values: Vec<_> = operands.cloned().collect();
        let shapes = self.analog_shapes(&values);
        let mut context = integral((0, true));
        for value in &values {
            let shape = shapes[&key(value)];
            if shape.real {
                context = REAL;
                break;
            }
            context.width = context.width.max(shape.width);
            context.signed &= shape.signed;
        }
        for value in &mut values {
            self.apply_operand_sizes(value, Some(context), &shapes);
        }
        Some(values.into_iter())
    }

    fn analog_shapes<'a>(&self, operands: impl IntoIterator<Item = &'a Expression>) -> ShapeTable {
        let mut nodes = Vec::new();
        for operand in operands {
            flow_probes::visit_expression(operand, &mut |value| nodes.push(value));
        }
        let mut shapes = HashMap::with_capacity(nodes.len());
        for value in nodes.into_iter().rev() {
            let shape = digital_lower::operator_shape(value, |operand| shapes[&key(operand)])
                .unwrap_or_else(|| {
                    match value {
                        // A packed parameter may have a nominal real type in
                        // the analog symbol table. Its immutable assignment
                        // still has the declared width and signedness.
                        Expression::Identifier(id) if self.substitution(&id.name).is_none() => {
                            if let Some(Expression::Digital(DigitalExpr::FourState(lit))) = self
                                .exact_parameter_constants
                                .get(&id.name)
                                .and_then(|p| p.default.as_ref())
                            {
                                return integral((lit.value.width(), lit.value.signed));
                            }
                        }
                        Expression::Number(number) => {
                            if let Some(bits) = explicit_integer_shape(value) {
                                return integral(bits);
                            }
                            if !number.raw.contains('\'')
                                && Self::integer_literal_value(number).is_none()
                            {
                                return REAL;
                            }
                        }
                        Expression::Digital(DigitalExpr::FourState(lit)) => {
                            return integral((lit.value.width(), lit.value.signed));
                        }
                        _ => {}
                    }
                    // Parameters are installed in declaration order. Read
                    // their effective type, including one inferred from a
                    // default, just as for live signals. Table 7-1
                    // projects bit groupings to zero-extended integers, and
                    // RSpice exposes wider groupings as real.
                    let value = if let Expression::Identifier(id) = value {
                        self.substitution(&id.name).unwrap_or(value)
                    } else {
                        value
                    };
                    if matches!(
                        self.infer_type(value),
                        Ok(ValueType::Real | ValueType::NatureAccess)
                    ) {
                        REAL
                    } else {
                        integral((32, true))
                    }
                });
            shapes.insert(key(value), shape);
        }
        shapes
    }

    fn apply_operand_sizes(
        &self,
        root: &mut Expression,
        target: Option<Shape>,
        shapes: &ShapeTable,
    ) -> bool {
        let get = |value: &Expression| shapes[&key(value)];
        let mut changed = false;
        let mut pending = vec![(root, target, None)];
        while let Some((node, context, reinterpret)) = pending.pop() {
            let shape = get(node);
            let boundary = context.is_some_and(|c| c.real) && !shape.real;
            // A reduction always reads the operand at its own width. Folding
            // before the signed i32 rewrite keeps its sign extension out of
            // the bit count, including in guards and integer assignments.
            let reduction = matches!(node, Expression::Digital(DigitalExpr::Reduction(_)));
            if (boundary || reduction) && self.fold_closed_operand(node, boundary) {
                changed = true;
                continue;
            }

            // A live condition, variable or packed signal keeps the expression
            // executable. Propagate its enclosing integral context down through
            // every arithmetic operation, including both arms of a conditional.
            let digital = matches!(
                node,
                Expression::Digital(DigitalExpr::Xnor(_) | DigitalExpr::ArithmeticShiftRight(_))
            );
            // Guards, logical operands, shift counts and other expressions
            // without an assignment context still have their own width.
            // Leave literals without a numeric context intact. A discrete
            // comparison still needs the original fill, X and Z bits.
            let self_determined = digital
                || matches!(
                    node,
                    Expression::Binary(_) | Expression::Unary(_) | Expression::Conditional(_)
                );
            let sized = context
                .or_else(|| self_determined.then_some(shape))
                .filter(|_| !shape.real)
                .map(|parent| {
                    integral((shape.width.max(parent.width), shape.signed && parent.signed))
                })
                .filter(|context| (1..=32).contains(&context.width));
            let narrow = sized.filter(|bits| bits.width < 32);
            let node = if reinterpret.is_some_and(unsigned_word)
                || (boundary
                    && shape.width == 32
                    && !shape.signed
                    && (digital
                        || matches!(
                            node,
                            Expression::Binary(_)
                                | Expression::Unary(_)
                                | Expression::Conditional(_)
                        )))
            {
                changed = true;
                unsigned_to_real(node)
            } else if let Some(bits) = reinterpret {
                changed = true;
                narrow_integer(node, bits)
            } else {
                node
            };
            let node = if let Expression::Number(number) = node
                && !shape.signed
                && shape.width == 32
                && let Some(value) = Self::integer_literal_value(number)
                && value > i64::from(i32::MAX)
                && sized.is_some()
            {
                // Retain the bits in the signed runtime lane. The boundary
                // above restores their unsigned magnitude exactly once.
                changed = true;
                *node = exact_integer_expression(i64::from(value as i32), number.span);
                node
            } else if matches!(node, Expression::Number(_))
                && shape.signed
                && !shape.real
                && (1..32).contains(&shape.width)
                && context.is_some_and(|c| !c.signed && !c.real)
            {
                // A negative based literal is stored sign extended. Its
                // original width, not the wider context, selects its bits
                // before extension in an unsigned comparison or operation.
                changed = true;
                narrow_integer(node, integral((shape.width, false)))
            } else if let Some(bits) = narrow
                && (digital
                    || matches!(
                        node,
                        Expression::Binary(_)
                            | Expression::Unary(_)
                            | Expression::Number(_)
                            | Expression::Identifier(_)
                    ))
            {
                changed = true;
                narrow_integer(node, bits)
            } else {
                node
            };
            let unsigned_division = sized.is_some_and(unsigned_word)
                && matches!(node, Expression::Binary(b) if matches!(b.op, BinaryOp::Div | BinaryOp::Mod));
            let node = if unsigned_division {
                changed = true;
                unsigned_quotient_or_remainder(node)
            } else {
                node
            };
            // Unsigned >>> is logical even when bit 31 is set in the
            // signed runtime lane. Keep the original boxed operands.
            if sized.is_some_and(unsigned_word)
                && matches!(
                    node,
                    Expression::Digital(DigitalExpr::ArithmeticShiftRight(_))
                )
            {
                let Expression::Digital(DigitalExpr::ArithmeticShiftRight(shift)) =
                    std::mem::replace(node, exact_integer_expression(0, node.span()))
                else {
                    unreachable!()
                };
                *node = Expression::Binary(BinaryExpr {
                    op: BinaryOp::Shr,
                    left: shift.left,
                    right: shift.right,
                    span: shift.span,
                });
                changed = true;
            }
            match node {
                Expression::Digital(DigitalExpr::Reduction(value)) => {
                    // AND tests for -1, parity counts bits. Extend a narrow
                    // operand with its sign bit for the former and zeros for
                    // the latter, without changing how the operand is sized.
                    let bits = get(&value.operand);
                    let signed = matches!(value.op, ReductionOp::And | ReductionOp::Nand);
                    let extend = (!bits.real && (1..32).contains(&bits.width))
                        .then_some(integral((bits.width, signed)));
                    pending.push((&mut *value.operand, Some(bits), extend));
                }
                Expression::Digital(DigitalExpr::Xnor(value)) => {
                    pending.push((&mut *value.left, sized, None));
                    pending.push((&mut *value.right, sized, None));
                }
                Expression::Digital(DigitalExpr::ArithmeticShiftRight(value)) => {
                    pending.push((&mut *value.left, sized, None));
                    pending.push((&mut *value.right, None, None));
                }
                Expression::Binary(binary) => {
                    let left = get(&binary.left);
                    let right = get(&binary.right);
                    let comparison = matches!(
                        binary.op,
                        BinaryOp::Eq
                            | BinaryOp::Ne
                            | BinaryOp::Lt
                            | BinaryOp::Le
                            | BinaryOp::Gt
                            | BinaryOp::Ge
                    );
                    let c = if left.real || right.real {
                        Some(REAL)
                    } else if comparison {
                        // The one-bit comparison result never sizes its operands.
                        Some(integral((
                            left.width.max(right.width),
                            left.signed && right.signed,
                        )))
                    } else if matches!(binary.op, BinaryOp::And | BinaryOp::Or) {
                        None
                    } else {
                        sized
                    };
                    let magnitude = unsigned_division
                        || (comparison
                            && c.is_some_and(unsigned_word)
                            && !matches!(binary.op, BinaryOp::Eq | BinaryOp::Ne));
                    // Logical right shift discards sign extension outside
                    // the operand's effective width, even for signed inputs.
                    let lhs_width = if binary.op == BinaryOp::Shr {
                        narrow
                            .filter(|bits| bits.signed)
                            .map(|bits| integral((bits.width, false)))
                    } else {
                        magnitude.then_some(integral((32, false)))
                    };
                    pending.push((&mut *binary.left, c, lhs_width));
                    pending.push((
                        &mut *binary.right,
                        if matches!(binary.op, BinaryOp::Shl | BinaryOp::Shr | BinaryOp::Pow) {
                            None
                        } else {
                            c
                        },
                        magnitude.then_some(integral((32, false))),
                    ));
                }
                Expression::Unary(unary) => {
                    let c = match unary.op {
                        UnaryOp::ToReal => Some(REAL),
                        UnaryOp::Pos | UnaryOp::Neg | UnaryOp::BitNot => sized,
                        _ => None,
                    };
                    pending.push((&mut *unary.operand, c, None));
                }
                Expression::Conditional(conditional) => {
                    let c = if shape.real { Some(REAL) } else { sized };
                    pending.push((&mut *conditional.condition, None, None));
                    pending.push((&mut *conditional.then_expr, c, None));
                    pending.push((&mut *conditional.else_expr, c, None));
                }
                Expression::Call(call) => {
                    // A user function sizes each input when binding it to
                    // the formal. An integer input can widen a packed sum.
                    if self.user_function_for_call(call).is_none() {
                        let target = shape.real.then_some(REAL);
                        for (index, arg) in call.args.iter_mut().enumerate() {
                            // A brace list in a coefficient position is an
                            // unpacked vector, even without the apostrophe.
                            // Only the individual coefficients convert to real.
                            let coefficient = matches!(index, 1 | 2)
                                && matches!(arg, Expression::ArrayLiteral(_))
                                && filter_vector_roles(&call.name.to_ascii_lowercase()).is_some();
                            match (coefficient, arg) {
                                (true, Expression::ArrayLiteral(vector)) => {
                                    filter_operands(&mut vector.elements, &mut |child, target| {
                                        pending.push((child, target, None))
                                    });
                                }
                                (_, value) => pending.push((value, target, None)),
                            }
                        }
                    }
                }
                Expression::SystemFunction(function) => {
                    let target = (matches!(function.name.as_str(), "$itor" | "$rtoi")
                        || Self::analog_math_name(function).is_some())
                    .then_some(REAL);
                    for arg in &mut function.args {
                        pending.push((arg, target, None));
                    }
                }
                _ => {
                    flow_probes::for_child_mut(node, &mut |child| pending.push((child, None, None)))
                }
            }
        }
        changed
    }

    fn packed_operand(&self, value: &Expression) -> bool {
        match value {
            Expression::Identifier(id) => self
                .exact_parameter_constants
                .indices
                .contains_key(&id.name),
            Expression::Digital(_) => true,
            Expression::ArrayLiteral(array) => !array.assignment_pattern,
            Expression::Number(number) => number.raw.contains('\''),
            _ => false,
        }
    }

    fn fold_closed_operand(&self, operand: &mut Expression, real: bool) -> bool {
        if !self.parameter_operand_is_closed(operand) {
            return false;
        }
        // User functions and operator calls must pass through ordinary
        // analog validation, including on the unselected side of a guard.
        let mut executable = false;
        let mut packed = false;
        flow_probes::visit_expression(operand, &mut |node| {
            packed |= self.packed_operand(node);
            executable |= matches!(
                node,
                Expression::Call(_)
                    | Expression::AnalogOperator(_)
                    | Expression::BranchAccess(_)
                    | Expression::NoiseSource(_)
                    | Expression::SystemFunction(_)
            );
        });
        if executable || !packed {
            return false;
        }
        let Some(crate::numeric_literal::NumericLiteralValue::Integer(value)) =
            digital_lower::elaboration_constant(
                operand,
                self.exact_parameter_constants.source(),
                self.current_time_scale,
            )
        else {
            return false;
        };
        if !real {
            *operand = exact_integer_expression(value, operand.span());
            return true;
        }
        let Some(value) = crate::numeric_literal::exact_integer_as_f64(value) else {
            return false;
        };
        *operand = Self::number_expr(value, operand.span());
        true
    }
}

/// A replication count keeps its integer type even in a real vector.
fn filter_operands<'a>(
    elements: &'a mut [ArrayLiteralElement],
    visit: &mut impl FnMut(&'a mut Expression, Option<Shape>),
) {
    for element in elements {
        match element {
            ArrayLiteralElement::Value(value) => visit(value, Some(REAL)),
            ArrayLiteralElement::Replication(replication) => {
                visit(&mut replication.count, None);
                filter_operands(&mut replication.elements, visit);
            }
        }
    }
}

/// The analog integer ABI is signed i32. Mask to the requested width and
/// reconstruct a signed result by toggling and subtracting the sign bit.
/// Return the original node so the traversal can continue into its children.
fn narrow_integer(value: &mut Expression, bits: Shape) -> &mut Expression {
    let span = value.span();
    let wrap = |value: &mut Expression, op, rhs| {
        let left = std::mem::replace(value, exact_integer_expression(0, span));
        *value = SemanticAnalyzer::binary_expr(op, left, exact_integer_expression(rhs, span));
    };
    let mut inner = value;
    if bits.signed {
        let sign = 1_i64 << (bits.width - 1);
        wrap(inner, BinaryOp::Sub, sign);
        inner = left(inner);
        wrap(inner, BinaryOp::BitXor, sign);
        inner = left(inner);
    }
    wrap(inner, BinaryOp::BitAnd, (1_i64 << bits.width) - 1);
    left(inner)
}

fn left(value: &mut Expression) -> &mut Expression {
    let Expression::Binary(binary) = value else {
        unreachable!()
    };
    &mut binary.left
}

/// Flip the high bit in the signed ABI and add its bias back in real
/// arithmetic. The source operand is still evaluated exactly once.
fn unsigned_to_real(value: &mut Expression) -> &mut Expression {
    let span = value.span();
    let original = std::mem::replace(value, exact_integer_expression(0, span));
    let biased = SemanticAnalyzer::binary_expr(
        BinaryOp::BitXor,
        original,
        exact_integer_expression(i64::from(i32::MIN), span),
    );
    // The XOR produces a signed runtime lane. A conditional arm, case
    // comparison or captured operand can acquire its own assignment and
    // be sized again. Preserve that signedness across the real conversion
    // so the second pass cannot add another unsigned bias.
    let signed = Expression::Unary(UnaryExpr {
        op: UnaryOp::ToInteger,
        operand: Box::new(biased),
        span,
    });
    *value = SemanticAnalyzer::binary_expr(
        BinaryOp::Add,
        signed,
        SemanticAnalyzer::number_expr(-f64::from(i32::MIN), span),
    );
    let Expression::Unary(signed) = left(value) else {
        unreachable!()
    };
    left(&mut signed.operand)
}

fn unsigned_word(shape: Shape) -> bool {
    !shape.real && shape.width == 32 && !shape.signed
}

/// The signed integer lane already wraps add, subtract and multiply with
/// the correct low bits. Division and remainder instead need both operands'
/// magnitudes. Evaluate each once, then bias the result back into i32. A
/// nonintegral quotient of two u32s is at least 1/divisor from an integer,
/// well above the binary64 rounding error of <= 2^-21/divisor.
fn unsigned_quotient_or_remainder(node: &mut Expression) -> &mut Expression {
    let span = node.span();
    let original = std::mem::replace(node, exact_integer_expression(0, span));
    let quotient = matches!(&original, Expression::Binary(b) if b.op == BinaryOp::Div);
    let value = if quotient {
        Expression::Call(CallExpr {
            name: "floor".into(),
            args: vec![original],
            resolved_builtin: true,
            span,
        })
    } else {
        original
    };
    let biased = SemanticAnalyzer::binary_expr(
        BinaryOp::Sub,
        value,
        SemanticAnalyzer::number_expr(-f64::from(i32::MIN), span),
    );
    *node = SemanticAnalyzer::binary_expr(
        BinaryOp::BitXor,
        Expression::Unary(UnaryExpr {
            op: UnaryOp::ToInteger,
            operand: Box::new(biased),
            span,
        }),
        exact_integer_expression(i64::from(i32::MIN), span),
    );
    let Expression::Unary(integer) = left(node) else {
        unreachable!()
    };
    let inner = left(&mut integer.operand);
    if quotient {
        let Expression::Call(floor) = inner else {
            unreachable!()
        };
        &mut floor.args[0]
    } else {
        inner
    }
}
