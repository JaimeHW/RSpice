//! Iterative operator typing and lowering, shared by constants and processes.
//!
//! Shape is computed bottom-up once, then width/sign context travels top-down.
//! The borrowed AST remains fixed throughout each walk; pointer keys identify
//! its nodes only within that walk and are never dereferenced or persisted.

mod membership;

use super::super::digital_value::{
    BitQuery, DigitalMathFunction, DigitalPureFunction, INLINE_VALUE_BITS,
};
use super::*;
use crate::ast::{ArrayQuery, DigitalExpr, IntegralCastTarget, PackedSelect};

#[derive(Clone, Copy)]
pub(crate) struct Shape {
    pub width: u32,
    pub signed: bool,
    pub real: bool,
    /// A shortreal result before assignment context propagates inward.
    pub short: bool,
}

impl Shape {
    pub(super) fn common(self, other: Self) -> Self {
        Self {
            width: self.width.max(other.width),
            signed: self.signed && other.signed,
            short: self.common_short(other),
            real: self.real || other.real,
        }
    }

    pub(super) fn comparison_mode(self) -> Mode {
        if self.real {
            value_mode(self)
        } else {
            Mode::Operand(Context {
                width: self.width,
                signed: self.signed,
            })
        }
    }

    fn common_short(self, other: Self) -> bool {
        let full_precision = |operand: Self| operand.real && !operand.short;
        (self.short || other.short) && !full_precision(self) && !full_precision(other)
    }
}

pub(super) fn children(expression: &Expression) -> Vec<&Expression> {
    match expression {
        Expression::Binary(value) => vec![&value.left, &value.right],
        Expression::Unary(value) => vec![&value.operand],
        Expression::Conditional(value) => {
            vec![&value.condition, &value.then_expr, &value.else_expr]
        }
        Expression::Digital(DigitalExpr::Xnor(value)) => vec![&value.left, &value.right],
        Expression::Digital(DigitalExpr::ArithmeticShiftRight(value)) => {
            vec![&value.left, &value.right]
        }
        Expression::Digital(
            DigitalExpr::CaseEquality(value) | DigitalExpr::WildcardEquality(value),
        ) => vec![&value.left, &value.right],
        Expression::Digital(digital @ (DigitalExpr::Inside(_) | DigitalExpr::ValueRange(_))) => {
            digital.children()
        }
        Expression::Digital(DigitalExpr::Reduction(value)) => vec![&value.operand],
        Expression::Digital(
            digital @ (DigitalExpr::IntegralCast(_) | DigitalExpr::EnumStep(_)),
        ) => digital.children(),
        Expression::ArrayAccess(value) => vec![&value.index],
        Expression::Digital(DigitalExpr::PartSelect(value)) => vec![&value.msb, &value.lsb],
        Expression::Digital(DigitalExpr::IndexedPartSelect(value)) => value.children(),
        Expression::Digital(DigitalExpr::ArraySelect(value)) => value.children(),
        Expression::ArrayLiteral(value) => {
            let mut children = Vec::new();
            let mut pending: Vec<_> = value.elements.iter().rev().collect();
            while let Some(element) = pending.pop() {
                match element {
                    ArrayLiteralElement::Value(value) => children.push(value),
                    ArrayLiteralElement::Replication(value) => {
                        children.push(&value.count);
                        pending.extend(value.elements.iter().rev());
                    }
                }
            }
            children
        }
        Expression::Call(value) => value.args.iter().collect(),
        Expression::SystemFunction(value) => value.args.iter().collect(),
        _ => Vec::new(),
    }
}

fn key(expression: &Expression) -> *const Expression {
    expression
}

/// Prepared information belongs to one immutable AST walk. Constant selectors
/// use already-prepared descendants, so a replication count containing another
/// replication cannot recursively re-enter type inference.
#[derive(Default)]
pub(super) struct Shapes {
    values: HashMap<*const Expression, Shape>,
    constants: HashMap<*const Expression, Option<i64>>,
    elements: HashMap<*const ArrayLiteralElement, Option<u32>>,
}

impl std::ops::Index<&*const Expression> for Shapes {
    type Output = Shape;
    fn index(&self, key: &*const Expression) -> &Shape {
        &self.values[key]
    }
}

impl Shapes {
    pub(super) fn get(&self, expression: &Expression) -> Shape {
        self[&key(expression)]
    }

    fn prepare_constant(&mut self, lowerer: &ProcessLowerer<'_>, expression: &Expression) {
        if self.constants.contains_key(&key(expression)) {
            return;
        }
        let value = constants::scoped_index(lowerer, expression, Some(self));
        self.constants.insert(key(expression), value);
    }

    pub(super) fn constant(&self, expression: &Expression) -> Option<i64> {
        self.constants[&key(expression)]
    }

    fn count(&self, expression: &Expression) -> Option<u32> {
        self.constant(expression)
            .and_then(|count| u32::try_from(count).ok())
    }

    /// An indexed part-select's width: a positive bounded constant.
    pub(super) fn indexed_width(&self, width: &Expression) -> Option<u32> {
        self.constant(width)
            .and_then(|width| u32::try_from(width).ok())
            .filter(|width| (1..=crate::semantic::MAX_DIGITAL_VECTOR_WIDTH).contains(width))
    }

    fn part_width(&self, msb: &Expression, lsb: &Expression) -> u32 {
        self.constant(msb)
            .zip(self.constant(lsb))
            .and_then(|(msb, lsb)| ProcessLowerer::bounded_part_width(msb, lsb))
            .unwrap_or(1)
    }

    pub(super) fn group_width(&self, elements: &[ArrayLiteralElement]) -> Option<u32> {
        elements.iter().try_fold(0u32, |sum, element| {
            sum.checked_add(self.elements[&(element as *const _)]?)
                .filter(|width| *width <= crate::semantic::MAX_DIGITAL_VECTOR_WIDTH)
        })
    }

    fn prepare_elements(
        &mut self,
        lowerer: &ProcessLowerer<'_>,
        elements: &[ArrayLiteralElement],
        pattern: bool,
    ) {
        let mut pending: Vec<_> = elements
            .iter()
            .rev()
            .map(|element| (element, false))
            .collect();
        while let Some((element, ready)) = pending.pop() {
            let width = match element {
                // An unsized pattern in an unevaluated function argument
                // supplies one element per value, regardless of literal width.
                ArrayLiteralElement::Value(_) if pattern => Some(1),
                ArrayLiteralElement::Value(value) => {
                    // Real expressions have no concatenation width. Zero is
                    // reserved for a valid, explicitly empty replication.
                    let shape = self.get(value);
                    (!shape.real).then_some(shape.width)
                }
                ArrayLiteralElement::Replication(value) => {
                    if !ready {
                        self.prepare_constant(lowerer, &value.count);
                        pending.push((element, true));
                        pending.extend(value.elements.iter().rev().map(|element| (element, false)));
                        continue;
                    }
                    self.group_width(&value.elements)
                        .filter(|width| *width > 0)
                        .zip(self.count(&value.count).filter(|&n| !pattern || n > 0))
                        .and_then(|(width, count)| width.checked_mul(count))
                        .filter(|width| *width <= crate::semantic::MAX_DIGITAL_VECTOR_WIDTH)
                }
            };
            self.elements.insert(element, width);
        }
    }
}

/// Compute the self-determined result before an assignment or a real
/// conversion supplies its context. Analog scalar lowering uses the same
/// operator widths and signs as digital processes and constant evaluation.
pub(crate) fn operator_shape(
    expression: &Expression,
    get: impl Fn(&Expression) -> Shape,
) -> Option<Shape> {
    Some(match expression {
        Expression::Digital(DigitalExpr::Xnor(value)) => {
            let left: Shape = get(&value.left);
            let right: Shape = get(&value.right);
            Shape {
                width: left.width.max(right.width),
                signed: left.signed && right.signed,
                short: false,
                real: false,
            }
        }
        Expression::Digital(DigitalExpr::ArithmeticShiftRight(value)) => Shape {
            short: false,
            real: false,
            ..get(&value.left)
        },
        Expression::Digital(DigitalExpr::ValueRange(range)) => {
            let mut shape = Shape {
                width: 0,
                signed: true,
                short: false,
                real: false,
            };
            for bound in range.lower.iter().chain(&range.upper) {
                shape = shape.common(get(bound));
            }
            shape
        }
        Expression::Digital(
            DigitalExpr::CaseEquality(_)
            | DigitalExpr::WildcardEquality(_)
            | DigitalExpr::Inside(_)
            | DigitalExpr::Reduction(_),
        ) => Shape {
            width: 1,
            signed: false,
            short: false,
            real: false,
        },
        Expression::Binary(value) => {
            let left: Shape = get(&value.left);
            let right: Shape = get(&value.right);
            let arithmetic = matches!(
                value.op,
                BinaryOp::Add
                    | BinaryOp::Sub
                    | BinaryOp::Mul
                    | BinaryOp::Div
                    | BinaryOp::Mod
                    | BinaryOp::Pow
            );
            let (width, signed) = match value.op {
                BinaryOp::CheckedValue
                | BinaryOp::DiscreteValue
                | BinaryOp::IntAdd
                | BinaryOp::IntSub
                | BinaryOp::IntMul
                | BinaryOp::IntDiv
                | BinaryOp::IntMod
                | BinaryOp::IntPow => (32, true),
                BinaryOp::And
                | BinaryOp::Or
                | BinaryOp::Eq
                | BinaryOp::Ne
                | BinaryOp::Lt
                | BinaryOp::Le
                | BinaryOp::Gt
                | BinaryOp::Ge => (1, false),
                BinaryOp::Shl | BinaryOp::Shr | BinaryOp::Pow => (left.width, left.signed),
                _ => (left.width.max(right.width), left.signed && right.signed),
            };
            Shape {
                width,
                signed,
                short: arithmetic && left.common_short(right),
                real: arithmetic && (left.real || right.real),
            }
        }
        Expression::Unary(value) => {
            let input: Shape = get(&value.operand);
            match value.op {
                UnaryOp::ToReal | UnaryOp::ArrayIndex { .. } => Shape {
                    width: 0,
                    signed: true,
                    short: false,
                    real: true,
                },
                UnaryOp::ToInteger => Shape {
                    width: 32,
                    signed: true,
                    short: false,
                    real: false,
                },
                UnaryOp::Not => Shape {
                    width: 1,
                    signed: false,
                    short: false,
                    real: false,
                },
                UnaryOp::BitNot => Shape {
                    short: false,
                    real: false,
                    ..input
                },
                UnaryOp::Pos | UnaryOp::Neg => input,
            }
        }
        Expression::Conditional(value) => get(&value.then_expr).common(get(&value.else_expr)),
        _ => return None,
    })
}

pub(super) fn shapes(lowerer: &ProcessLowerer<'_>, root: &Expression) -> Shapes {
    let mut result = Shapes::default();
    let mut pending = vec![(root, false)];
    while let Some((expression, ready)) = pending.pop() {
        if !ready {
            pending.push((expression, true));
            pending.extend(
                children(expression)
                    .into_iter()
                    .rev()
                    .map(|child| (child, false)),
            );
            continue;
        }
        match expression {
            Expression::SystemFunction(call)
                if call.name == crate::ast::BITS_TYPE || call.is_subarray() =>
            {
                let skip = usize::from(call.is_subarray());
                for bound in call.args.iter().skip(skip) {
                    result.prepare_constant(lowerer, bound);
                }
            }
            Expression::ArrayLiteral(value) => {
                result.prepare_elements(lowerer, &value.elements, value.assignment_pattern)
            }
            Expression::Digital(DigitalExpr::PartSelect(value)) => {
                result.prepare_constant(lowerer, &value.msb);
                result.prepare_constant(lowerer, &value.lsb);
            }
            Expression::Digital(DigitalExpr::IndexedPartSelect(value)) => {
                result.prepare_constant(lowerer, &value.width);
            }
            Expression::Digital(DigitalExpr::IntegralCast(cast)) => {
                if let IntegralCastTarget::Width(width) = &cast.target
                    && bits::named_cast(lowerer, width).is_none()
                {
                    result.prepare_constant(lowerer, width);
                }
            }
            Expression::Digital(DigitalExpr::ArraySelect(value)) => {
                if let PackedSelect::Part { msb, lsb } = &value.select {
                    result.prepare_constant(lowerer, msb);
                    result.prepare_constant(lowerer, lsb);
                }
            }
            _ => {}
        }
        let get = |expression: &Expression| result[&key(expression)];
        if let Some(shape) = operator_shape(expression, get) {
            result.values.insert(key(expression), shape);
            continue;
        }
        if lowerer.constant_expression
            && !lowerer.constants.layouts.is_empty()
            && let Some(shape) = bits::declared_shape(lowerer, expression)
        {
            result.values.insert(key(expression), shape);
            continue;
        }
        let shape = match expression {
            Expression::ArrayAccess(access) if lowerer.is_driver_array(&access.array) => {
                let driver = lowerer.driver_array.as_ref().expect("driver array").1;
                Shape {
                    width: driver.width(),
                    signed: driver.signed,
                    short: false,
                    real: driver.real,
                }
            }
            Expression::Digital(DigitalExpr::EnumStep(step)) => get(&step.current),
            Expression::Digital(DigitalExpr::IntegralCast(cast)) => {
                let operand = get(&cast.operand);
                let (width, signed) = match &cast.target {
                    IntegralCastTarget::Integral(ty) => {
                        (ty.atom_width().unwrap_or(1), ty.atom_width().is_some())
                    }
                    IntegralCastTarget::Integer => (32, true),
                    IntegralCastTarget::Time => (64, false),
                    IntegralCastTarget::TwoStateElement => (operand.width, false),
                    IntegralCastTarget::SignedMember => (operand.width, true),
                    IntegralCastTarget::RealMember => (0, true),
                    IntegralCastTarget::RecordField { width, signed, .. } => (*width, *signed),
                    IntegralCastTarget::Signing(signed) => (operand.width.max(1), *signed),
                    IntegralCastTarget::Width(width) => bits::named_cast(lowerer, width)
                        .map_or_else(
                            || (result.indexed_width(width).unwrap_or(1), operand.signed),
                            |(ty, _)| (ty.width, ty.signed),
                        ),
                };
                Shape {
                    width,
                    signed: cast.signing.map_or(signed, |s| s.is_signed()),
                    short: false,
                    real: expression.is_real_member(),
                }
            }
            Expression::ArrayLiteral(value) => Shape {
                width: result
                    .group_width(&value.elements)
                    .filter(|width| {
                        *width > 0
                            || matches!(
                                value.elements.as_slice(),
                                [ArrayLiteralElement::Replication(_)]
                            )
                    })
                    .unwrap_or(1),
                signed: false,
                short: false,
                real: false,
            },
            Expression::Digital(DigitalExpr::PartSelect(value)) => Shape {
                width: result.part_width(&value.msb, &value.lsb),
                signed: false,
                short: false,
                real: false,
            },
            // Section 5.5.1: a part-select is unsigned, whatever it selects.
            Expression::Digital(DigitalExpr::IndexedPartSelect(value)) => Shape {
                width: result.indexed_width(&value.width).unwrap_or(1),
                signed: false,
                short: false,
                real: false,
            },
            Expression::Digital(DigitalExpr::ArraySelect(value)) => {
                // A type query can consume a prefix of the unpacked
                // indices. The remaining axes still have this element type.
                if matches!(value.select, PackedSelect::Bit(_))
                    && lowerer.array_rank(&value.name) >= 2 + value.additional_indices.len()
                {
                    if let Some(local) = lowerer.frame_array(&value.name) {
                        Shape {
                            width: lowerer.local_width(local),
                            signed: lowerer.local_signed(local),
                            short: false,
                            real: lowerer.local_is_real(local),
                        }
                    } else if let Some(array) = lowerer.digital_array(&value.name) {
                        Shape {
                            width: lowerer.width_of(array.base),
                            signed: lowerer.signed_signal(array.base),
                            short: false,
                            real: lowerer.real_signal(array.base),
                        }
                    } else {
                        let (quantity, _, _) = lowerer
                            .analog_array(&value.name)
                            .expect("resolved analog array element");
                        Shape {
                            width: 32,
                            signed: true,
                            short: false,
                            real: quantity
                                == super::super::digital::DigitalAnalogQuantity::RealVariable,
                        }
                    }
                } else {
                    Shape {
                        width: match &value.select {
                            PackedSelect::Bit(_) => 1,
                            PackedSelect::Part { msb, lsb } => result.part_width(msb, lsb),
                        },
                        signed: false,
                        short: false,
                        real: false,
                    }
                }
            }
            Expression::Call(call)
                if lowerer.user_function(call).is_none()
                    && DigitalMathFunction::from_ams_name(&call.name).is_some() =>
            {
                match (
                    DigitalMathFunction::from_ams_name(&call.name),
                    call.args.as_slice(),
                ) {
                    (Some(DigitalMathFunction::Abs), [arg]) => get(arg),
                    (Some(DigitalMathFunction::Min | DigitalMathFunction::Max), [left, right])
                        if !get(left).real && !get(right).real =>
                    {
                        Shape {
                            width: get(left).width.max(get(right).width),
                            signed: get(left).signed && get(right).signed,
                            short: false,
                            real: false,
                        }
                    }
                    _ => Shape {
                        width: 0,
                        signed: true,
                        short: false,
                        real: true,
                    },
                }
            }
            Expression::SystemFunction(function) => system_function_shape(function, get)
                .unwrap_or_else(|| Shape {
                    width: lowerer.self_width_leaf(expression),
                    signed: lowerer.self_signed_leaf(expression),
                    short: false,
                    real: lowerer.is_real_expression_leaf(expression),
                }),
            Expression::Identifier(name)
                if !lowerer.constants.short_reals.is_empty()
                    && lowerer.constants.short_reals.contains(&name.name)
                    && lowerer.lookup_local(&name.name).is_none()
                    && !lowerer.index.contains_key(name.name.as_str()) =>
            {
                Shape {
                    width: 0,
                    signed: true,
                    real: true,
                    short: true,
                }
            }
            _ => Shape {
                width: lowerer.self_width_leaf(expression),
                signed: lowerer.self_signed_leaf(expression),
                short: false,
                real: lowerer.is_real_expression_leaf(expression),
            },
        };
        result.values.insert(key(expression), shape);
    }
    result
}

/// The self-determined shape of a system function call, for the calls this
/// module types itself; `None` leaves the leaf rules to answer.
///
/// IEEE 1364-2005 section 5.5.1 makes `$signed`/`$unsigned` return their
/// self-determined operand at its own width with the named signedness;
/// section 17.8 makes `$rtoi` a 32-bit signed integer and `$itor` a real;
/// section 17.11 makes `$clog2` an integer and the math functions real; and
/// every host-called function returns a 32-bit integer, signed except
/// `$urandom`/`$urandom_range` (1800 section 18.13) and `$fopen`.
fn system_function_shape(
    function: &crate::ast::SystemFunction,
    argument: impl Fn(&Expression) -> Shape,
) -> Option<Shape> {
    use super::super::digital::DigitalSystemCallKind;
    let integer = |signed| Shape {
        width: 32,
        signed,
        short: false,
        real: false,
    };
    let real = Shape {
        width: 0,
        signed: true,
        short: false,
        real: true,
    };
    Some(match function.name.as_str() {
        crate::ast::PACKED_AXIS_INDEX => Shape {
            width: 64,
            signed: false,
            short: false,
            real: false,
        },
        crate::ast::PACKED_ROW_INDEX => {
            let operand = argument(function.args.first()?);
            // Reserve the sign and subtraction carry, then enough bits
            // for a full-width stride plus any start-of-slice adjustment.
            let extra = 3 + crate::semantic::MAX_DIGITAL_VECTOR_WIDTH.ilog2();
            Shape {
                width: operand.width.max(64).saturating_add(extra),
                signed: true,
                short: false,
                real: false,
            }
        }
        _ if function.expression_step().is_some() => argument(function.args.first()?),
        "$signed" | "$unsigned" => {
            let operand = argument(function.args.first()?);
            Shape {
                width: operand.width,
                signed: function.name == "$signed",
                short: false,
                real: false,
            }
        }
        // This marker annotates an unevaluated selection with its axes.
        // In a conditional, the selected value still determines width and sign.
        crate::ast::PACKED_SUBARRAY | crate::ast::PARAMETER_SUBARRAY => {
            argument(function.args.first()?)
        }
        // The static `$bits` query and driver array `$size` return integers.
        "$rtoi" | "$clog2" | "$size" | "$bits" | crate::ast::BITS_TYPE => integer(true),
        name if ArrayQuery::from_name(name).is_some() => integer(true),
        "$countones" | "$countbits" => integer(true),
        "$isunknown" | "$onehot" | "$onehot0" => Shape {
            width: 1,
            signed: false,
            short: false,
            real: false,
        },
        "$itor" => real,
        "$bitstoshortreal" => Shape {
            short: true,
            ..real
        },
        "$shortrealtobits" => integer(false),
        crate::analog_tasks::CDS_GET_ANALOG_VALUE => real,
        name if DigitalMathFunction::from_name(name).is_some() => real,
        name => match DigitalSystemCallKind::from_name(name) {
            Some(kind) if kind.is_function() => integer(kind.result_signed()),
            _ => return None,
        },
    })
}

pub(super) fn shape(lowerer: &ProcessLowerer<'_>, expression: &Expression) -> Shape {
    shapes(lowerer, expression)[&key(expression)]
}

#[derive(Clone, Copy)]
pub(super) enum Mode {
    Bits(Context),
    /// Propagate width and enclosing signedness before evaluating an operand,
    /// then extend self-determined leaves to that common context.
    Operand(Context),
    Real,
    ShortReal,
    Condition,
}

#[derive(Clone, Copy)]
enum BinaryDomain {
    Integral,
    RealComparison,
    Real,
    ShortReal,
}

enum Operation {
    Resize(Context),
    ToTwoState,
    ToReal(bool),
    Truth,
    RealTruth,
    Unary(UnaryOp, Context, bool),
    Binary(BinaryOp, Context, bool, BinaryDomain),
    Xnor(Context),
    ArithmeticShift(Context),
    CaseEquality(bool, bool),
    WildcardEquality(Context, bool),
    Reduction(crate::ast::ReductionOp),
    PackedMath(DigitalMathFunction, Context),
    BitsToReal,
    RealToBits,
    BitsToShortReal,
    ShortRealToBits(Option<bool>),
    /// A section 17.11.2 math function over real operands.
    Math(DigitalMathFunction),
    /// `$rtoi`: truncate toward zero, then take the 32-bit integer.
    RealToIntegerTruncated,
    /// Round half away from zero, then take the specified integer width.
    RealToInteger(u32),
    /// `$clog2` of a self-determined operand.
    Clog2,
}

enum Work<'a> {
    Expression(BlockId, &'a Expression, Mode),
    Apply(BlockId, Operation),
    BitQuery(BlockId, BitQuery, usize),
    EnumStep(BlockId, &'a crate::ast::EnumStepExpr, usize),
    Dimension(BlockId, &'a crate::ast::SystemFunction, ArrayQuery),
    Elements(BlockId, &'a [ArrayLiteralElement], u32),
    Element(BlockId, &'a ArrayLiteralElement),
    Concat(BlockId, usize, u32),
    ArrayRead(BlockId, &'a SmolStr, Span, bool),
    /// `drivers[i]` of a nettype resolution function's driver array, with
    /// the index already lowered (IEEE 1800-2017 section 6.6.7).
    ResolverDriver(BlockId, bool),
    ArrayOffset(BlockId, Vec<(i64, i64)>, Vec<bool>),
    /// Packed select, declared range, index signedness and result domain.
    BitSelect(BlockId, ValueId, VectorBounds, bool, bool),
    ArraySelect(BlockId, &'a crate::ast::ArraySelectExpr, VectorBounds, u32),
    /// Input, its authored range, base signedness, width, `+:`.
    IndexedSelect(
        BlockId,
        ValueId,
        VectorBounds,
        bool,
        u32,
        &'a crate::ast::IndexedPartSelectExpr,
    ),
    /// An array element read, then its indexed part.
    IndexedArraySelect(
        BlockId,
        &'a crate::ast::IndexedPartSelectExpr,
        VectorBounds,
        u32,
    ),
    LogicalLeft(BlockId, LogicalOp, &'a Expression),
    LogicalRight(LogicalFrame),
    Membership(BlockId, Shape, &'a [Expression], Option<ValueId>),
    Member(BlockId, Shape, &'a Expression, ValueId),
    Conditional(BlockId, &'a crate::ast::ConditionalExpr, ConditionalDomain),
    Then(ConditionalFrame, &'a Expression),
    Else(ConditionalFrame, ValueId, ValueId),
}

fn push_unary<'a>(
    pending: &mut Vec<Work<'a>>,
    block: BlockId,
    operation: Operation,
    child: &'a Expression,
    mode: Mode,
) {
    pending.push(Work::Apply(block, operation));
    pending.push(Work::Expression(block, child, mode));
}

pub(super) fn lower(
    lowerer: &mut ProcessLowerer<'_>,
    block: BlockId,
    root: &Expression,
    mode: Mode,
) -> ValueId {
    let shapes = shapes(lowerer, root);
    lower_prepared(lowerer, block, root, mode, &shapes)
}

pub(super) fn lower_prepared(
    lowerer: &mut ProcessLowerer<'_>,
    block: BlockId,
    root: &Expression,
    mode: Mode,
    shapes: &Shapes,
) -> ValueId {
    let mut pending = vec![Work::Expression(block, root, mode)];
    let mut values = Vec::new();
    while let Some(work) = pending.pop() {
        let (block, expression, mode) = match work {
            Work::Expression(block, expression, mode) => (block, expression, mode),
            Work::Apply(block, operation) => {
                let value = apply(lowerer, block, operation, &mut values);
                values.push(value);
                continue;
            }
            Work::Dimension(block, call, query) => {
                let index = values.pop().expect("dimension expression");
                values.push(bits::lower_dimensions(
                    lowerer,
                    shapes,
                    block,
                    call,
                    query,
                    Some(index),
                ));
                continue;
            }
            Work::EnumStep(block, step, start) => {
                let args = values.split_off(start);
                values.push(lowerer.builder.push(
                    block,
                    CfgValueType::FourState {
                        width: shapes.get(&step.current).width,
                    },
                    CfgValueKind::DigitalPure {
                        function: DigitalPureFunction::EnumStep {
                            table: step.table.clone(),
                            previous: step.previous,
                        },
                        args,
                    },
                ));
                continue;
            }
            Work::BitQuery(block, query, start) => {
                let mut args = values.split_off(start);
                // The common `$countbits(v, '1)` form shares the countones
                // inline kernel. Only discard a literal, never an expression
                // that could have effects.
                let query = if query == BitQuery::CountBits
                    && args.len() == 2
                    && matches!(lowerer.builder.kind_of(args[1]),
                        Some(CfgValueKind::FourStateConstant(value)) if value.bit(0) == FourStateBit::One)
                {
                    args.truncate(1);
                    BitQuery::CountOnes
                } else {
                    query
                };
                values.push(lowerer.builder.push(
                    block,
                    CfgValueType::FourState {
                        width: query.width(),
                    },
                    CfgValueKind::DigitalPure {
                        function: DigitalPureFunction::BitQuery(query),
                        args,
                    },
                ));
                continue;
            }
            Work::Elements(block, elements, count) => {
                pending.push(Work::Concat(block, values.len(), count));
                pending.extend(
                    elements
                        .iter()
                        .rev()
                        .map(|element| Work::Element(block, element)),
                );
                continue;
            }
            Work::Element(block, element) => {
                match element {
                    ArrayLiteralElement::Value(value) => {
                        if shapes.get(value).width == 0
                            && let Expression::ArrayLiteral(literal) = value
                            && let [ArrayLiteralElement::Replication(replication)] =
                                literal.elements.as_slice()
                        {
                            // The parser represents {0{...}} as an expression
                            // inside its surrounding concatenation. It has no
                            // result bits, but its operands still execute.
                            pending.push(Work::Elements(block, &replication.elements, 0));
                        } else {
                            pending.push(Work::Expression(
                                block,
                                value,
                                Mode::Bits(Context::SELF_DETERMINED),
                            ));
                        }
                    }
                    ArrayLiteralElement::Replication(value) => pending.push(Work::Elements(
                        block,
                        &value.elements,
                        shapes.count(&value.count).expect("validated count"),
                    )),
                }
                continue;
            }
            Work::Concat(block, start, count) => {
                let parts = values.split_off(start);
                // VAMS 4.2.13 evaluates the operands once, even for a zero
                // replication. Only the resulting bit pattern is repeated.
                if count != 0 {
                    let unit = parts
                        .iter()
                        .map(|part| lowerer.value_width(*part))
                        .sum::<u32>();
                    let width = unit * count;
                    let kind = if count > 1 && width > INLINE_VALUE_BITS {
                        let value = match parts.as_slice() {
                            [part] => *part,
                            _ => lowerer.builder.push(
                                block,
                                CfgValueType::FourState { width: unit },
                                CfgValueKind::DigitalConcat { parts },
                            ),
                        };
                        CfgValueKind::DigitalPure {
                            function: DigitalPureFunction::Replicate { width },
                            args: vec![value],
                        }
                    } else {
                        let parts = if count == 1 {
                            parts
                        } else {
                            parts.repeat(count as usize)
                        };
                        CfgValueKind::DigitalConcat { parts }
                    };
                    values.push(lowerer.builder.push(
                        block,
                        CfgValueType::FourState { width },
                        kind,
                    ));
                }
                continue;
            }
            Work::ArrayOffset(block, dimensions, signed) => {
                let coordinates = values.split_off(values.len() - signed.len());
                values.push(lowerer.builder.push(
                    block,
                    CfgValueType::FourState { width: 64 },
                    CfgValueKind::DigitalArrayOffset {
                        dimensions,
                        indices: coordinates.into_iter().zip(signed).collect(),
                    },
                ));
                continue;
            }
            Work::ArrayRead(block, name, span, signed) => {
                let index = values.pop().expect("array index");
                values.push(if let Some(local) = lowerer.frame_array(name) {
                    lowerer.read_frame_array(block, local, index, signed)
                } else if lowerer.digital_array(name).is_some() {
                    lowerer.digital_array_read_value(block, name, index, signed)
                } else {
                    lowerer.analog_array_read_value(block, name, span, index, signed)
                });
                continue;
            }
            Work::ResolverDriver(block, signed) => {
                let index = values.pop().expect("driver index");
                values.push(
                    lowerer.builder.push(
                        block,
                        lowerer
                            .driver_array
                            .as_ref()
                            .expect("driver array")
                            .1
                            .value_type(),
                        CfgValueKind::DigitalResolverDriver { index, signed },
                    ),
                );
                continue;
            }
            Work::IndexedSelect(block, input, range, signed, width, select) => {
                let base = values.pop().expect("indexed part base");
                let origin =
                    select.lowered_origin(|_| values.pop().expect("packed subarray origin"));
                let input = if select.member.as_ref().is_some_and(|m| m.coerce) {
                    lowerer.convert_two_state(block, input)
                } else {
                    input
                };
                values.push(
                    lowerer.builder.push(
                        block,
                        CfgValueType::FourState { width },
                        CfgValueKind::DigitalIndexedPartSelect {
                            input,
                            base,
                            signed,
                            bounds: select
                                .member
                                .as_ref()
                                .map_or((range.msb, range.lsb), |m| m.bounds),
                            width,
                            ascending: select.ascending,
                            origin,
                        },
                    ),
                );
                continue;
            }
            Work::IndexedArraySelect(block, select, range, width) => {
                let input = values.pop().expect("array word");
                let signed = shapes.get(&select.base).signed;
                pending.push(Work::IndexedSelect(
                    block, input, range, signed, width, select,
                ));
                pending.push(Work::Expression(
                    block,
                    &select.base,
                    value_mode(shapes.get(&select.base)),
                ));
                if let Some(origin) = select.dynamic_origin() {
                    pending.push(Work::Expression(
                        block,
                        origin,
                        value_mode(shapes.get(origin)),
                    ));
                }
                continue;
            }
            Work::BitSelect(block, input, range, signed, two_state) => {
                let index = values.pop().expect("bit index");
                let bit = lowerer.builder.push(
                    block,
                    CfgValueType::FourState { width: 1 },
                    CfgValueKind::DigitalBitSelect {
                        input,
                        index,
                        signed,
                        bounds: (range.msb, range.lsb),
                    },
                );
                // 1800-2017 11.5.1: an invalid single-bit select on a
                // two-state object is zero even in a four-state context.
                // Do not apply this rule to a part-select.
                values.push(if two_state {
                    lowerer.convert_two_state(block, bit)
                } else {
                    bit
                });
                continue;
            }
            Work::ArraySelect(block, access, range, width) => {
                let input = values.pop().expect("array word");
                match &access.select {
                    PackedSelect::Bit(bit) => {
                        pending.push(Work::BitSelect(
                            block,
                            input,
                            range,
                            shapes.get(bit).signed,
                            lowerer.two_state_name(&access.name),
                        ));
                        pending.push(Work::Expression(block, bit, value_mode(shapes.get(bit))));
                    }
                    PackedSelect::Part { msb, lsb } => values.push(part_read(
                        lowerer,
                        block,
                        input,
                        range,
                        msb,
                        lsb,
                        access.span,
                        shapes,
                        width,
                    )),
                }
                continue;
            }
            Work::Membership(block, shape, items, selector) => {
                let previous = values
                    .pop()
                    .expect("membership selector or previous comparison");
                if let Some(value) = membership::schedule(
                    lowerer,
                    &mut pending,
                    block,
                    shape,
                    items,
                    selector,
                    previous,
                ) {
                    values.push(value);
                }
                continue;
            }
            Work::Member(block, shape, label, selector) => {
                let value = membership::finish(lowerer, block, shape, label, selector, &mut values);
                values.push(value);
                continue;
            }
            Work::LogicalLeft(block, op, right) => {
                let left = values.pop().expect("logical left operand");
                let frame = LogicalFrame::start(lowerer, block, op, left);
                let right_block = frame.right_block;
                pending.push(Work::LogicalRight(frame));
                pending.push(Work::Expression(right_block, right, Mode::Condition));
                continue;
            }
            Work::LogicalRight(frame) => {
                let right = values.pop().expect("logical right operand");
                values.push(frame.finish(lowerer, right));
                continue;
            }
            Work::Conditional(block, conditional, domain) => {
                let condition = values.pop().expect("conditional condition");
                let frame = ConditionalFrame::start(lowerer, block, condition, domain);
                let then_block = frame.then_block;
                pending.push(Work::Then(frame, &conditional.else_expr));
                pending.push(Work::Expression(
                    then_block,
                    &conditional.then_expr,
                    domain_mode(domain),
                ));
                continue;
            }
            Work::Then(frame, else_expression) => {
                let then_value = values.pop().expect("conditional first arm");
                let mut then_at_else = then_value;
                frame.finish_then(lowerer, std::slice::from_mut(&mut then_at_else));
                let block = frame.else_block;
                let mode = domain_mode(frame.domain);
                pending.push(Work::Else(frame, then_value, then_at_else));
                pending.push(Work::Expression(block, else_expression, mode));
                continue;
            }
            Work::Else(frame, then_value, then_at_else) => {
                let else_value = values.pop().expect("conditional second arm");
                values.push(frame.finish(lowerer, then_value, then_at_else, else_value));
                continue;
            }
        };
        let shape = shapes[&key(expression)];
        match mode {
            Mode::Operand(context) => {
                pending.push(Work::Apply(block, Operation::Resize(context)));
                pending.push(Work::Expression(block, expression, Mode::Bits(context)));
                continue;
            }
            Mode::Condition => {
                pending.push(Work::Apply(
                    block,
                    if shape.real {
                        Operation::RealTruth
                    } else {
                        Operation::Truth
                    },
                ));
                pending.push(Work::Expression(block, expression, value_mode(shape)));
                continue;
            }
            Mode::ShortReal if !shape.real => {
                // Convert the self-determined integer only once, at the real boundary.
                pending.push(Work::Apply(block, Operation::BitsToShortReal));
                push_unary(
                    &mut pending,
                    block,
                    Operation::ShortRealToBits(Some(shape.signed)),
                    expression,
                    Mode::Bits(Context::SELF_DETERMINED),
                );
                continue;
            }
            Mode::Real if !shape.real => {
                pending.push(Work::Apply(block, Operation::ToReal(shape.signed)));
                pending.push(Work::Expression(
                    block,
                    expression,
                    Mode::Bits(Context::SELF_DETERMINED),
                ));
                continue;
            }
            Mode::Bits(context) if shape.real => {
                lowerer.error(
                    "a real value has no four-state form here: Verilog-AMS LRM 2.4 section 3.7 \
                     converts one to bits with the explicit `$realtobits`, and this position needs \
                     bits",
                    expression.span(),
                );
                values.push(lowerer.unknown(context.width.max(1)));
                continue;
            }
            _ => {}
        }
        let real = matches!(mode, Mode::Real | Mode::ShortReal);
        let context = match mode {
            Mode::Bits(context) => Context {
                width: shape.width.max(context.width),
                signed: shape.signed && context.signed,
            },
            Mode::Real | Mode::ShortReal => Context::SELF_DETERMINED,
            _ => unreachable!(),
        };
        // Push right before left: stack execution preserves source order.
        match expression {
            Expression::ArrayLiteral(value) => {
                if value.assignment_pattern {
                    lowerer.invalid(
                        "an assignment pattern needs a packed destination",
                        value.span,
                    );
                    values.push(lowerer.unknown(1));
                } else if shapes
                    .group_width(&value.elements)
                    .is_none_or(|width| width == 0)
                {
                    lowerer.invalid(
                        "a concatenation requires integral operands, a positive bounded width and non-negative constant replication counts",
                        value.span);
                    values.push(lowerer.unknown(1));
                } else {
                    pending.push(Work::Elements(block, &value.elements, 1));
                }
            }
            // `drivers[i]` inside a nettype's resolution function: the
            // value of one driver of the net being resolved, which the
            // kernel answers at the index asked for (section 6.6.7).
            Expression::ArrayAccess(access) if lowerer.is_driver_array(&access.array) => {
                pending.push(Work::ResolverDriver(
                    block,
                    shapes.get(&access.index).signed,
                ));
                pending.push(Work::Expression(
                    block,
                    &access.index,
                    value_mode(shapes.get(&access.index)),
                ));
            }
            Expression::ArrayAccess(access) => {
                if lowerer.frame_array(&access.array).is_some()
                    || lowerer.digital_array(&access.array).is_some()
                    || lowerer.analog_array(&access.array).is_some()
                {
                    pending.push(Work::ArrayRead(
                        block,
                        &access.array,
                        access.span,
                        shapes.get(&access.index).signed,
                    ));
                } else if let Some(input) =
                    lowerer.packed_named_value(block, &access.array, access.span)
                {
                    pending.push(Work::BitSelect(
                        block,
                        input,
                        lowerer.declared_range_of(&access.array),
                        shapes.get(&access.index).signed,
                        lowerer.two_state_name(&access.array),
                    ));
                } else {
                    values.push(lowerer.unknown(1));
                    continue;
                }
                pending.push(Work::Expression(
                    block,
                    &access.index,
                    value_mode(shapes.get(&access.index)),
                ));
            }
            Expression::Digital(DigitalExpr::PartSelect(select)) => {
                let value = if let Some(input) =
                    lowerer.packed_named_value(block, &select.name, select.span)
                {
                    part_read(
                        lowerer,
                        block,
                        input,
                        lowerer.declared_range_of(&select.name),
                        &select.msb,
                        &select.lsb,
                        select.span,
                        shapes,
                        context.width,
                    )
                } else {
                    lowerer.unknown(1)
                };
                values.push(value);
            }
            // IEEE 1364-2005 section 5.2.1: `width` bits from a run-time base.
            Expression::Digital(DigitalExpr::IndexedPartSelect(select)) => {
                let Some(width) = shapes.indexed_width(&select.width) else {
                    lowerer.error(
                        "the width of an indexed part-select must be a positive constant expression",
                        select.width.span(),
                    );
                    values.push(lowerer.unknown(1));
                    continue;
                };
                if select.indices.is_empty() {
                    let Some(input) = lowerer.packed_named_value(block, &select.name, select.span)
                    else {
                        values.push(lowerer.unknown(width));
                        continue;
                    };
                    pending.push(Work::IndexedSelect(
                        block,
                        input,
                        lowerer.declared_range_of(&select.name),
                        shapes.get(&select.base).signed,
                        width,
                        select,
                    ));
                    pending.push(Work::Expression(
                        block,
                        &select.base,
                        value_mode(shapes.get(&select.base)),
                    ));
                    if let Some(origin) = select.dynamic_origin() {
                        pending.push(Work::Expression(
                            block,
                            origin,
                            value_mode(shapes.get(origin)),
                        ));
                    }
                    continue;
                }
                let rank = lowerer.array_rank(&select.name);
                let array = lowerer.digital_array(&select.name).filter(|array| {
                    rank == select.indices.len() && !lowerer.real_signal(array.base)
                });
                let range = array
                    .map(|a| lowerer.signals[usize::from(a.base)].declared_range())
                    .or_else(|| {
                        lowerer
                            .frame_array(&select.name)
                            .filter(|id| {
                                rank == select.indices.len() && !lowerer.local_is_real(*id)
                            })
                            .map(|_| lowerer.declared_range_of(&select.name))
                    });
                let Some(range) = range else {
                    lowerer.error(
                        "an indexed part-select after array coordinates requires every unpacked \
                         coordinate of an integral discrete array",
                        select.span,
                    );
                    values.push(lowerer.unknown(width));
                    continue;
                };
                pending.push(Work::IndexedArraySelect(block, select, range, width));
                pending.push(Work::ArrayRead(
                    block,
                    &select.name,
                    select.span,
                    rank == 1 && shapes.get(&select.indices[0]).signed,
                ));
                if rank > 1 {
                    let dimensions = lowerer
                        .array_dimensions(&select.name)
                        .expect("resolved array")
                        .to_vec();
                    let signed = select
                        .indices
                        .iter()
                        .map(|index| shapes.get(index).signed)
                        .collect();
                    pending.push(Work::ArrayOffset(block, dimensions, signed));
                }
                pending.extend(
                    select
                        .indices
                        .iter()
                        .rev()
                        .map(|index| Work::Expression(block, index, value_mode(shapes.get(index)))),
                );
            }
            Expression::Digital(DigitalExpr::ArraySelect(access)) => {
                let rank = lowerer.array_rank(&access.name);
                let Some((indices, packed)) = access.split(rank) else {
                    lowerer.error(
                        "array subscript count does not match its declaration",
                        access.span,
                    );
                    values.push(lowerer.unknown(1));
                    continue;
                };
                let range = if let Some(driver) = lowerer.driver_shape(&access.name) {
                    if !driver.packed || driver.real || packed.is_none() {
                        lowerer.error("a packed driver select needs vector elements", access.span);
                        values.push(lowerer.unknown(1));
                        continue;
                    }
                    driver.bounds
                } else if let Some(id) = lowerer.frame_array(&access.name) {
                    if packed.is_some() && lowerer.local_is_real(id) {
                        lowerer.error(
                            "packed selection requires integral array elements",
                            access.span,
                        );
                        values.push(lowerer.unknown(1));
                        continue;
                    }
                    lowerer.declared_range_of(&access.name)
                } else if let Some(array) = lowerer.digital_array(&access.name) {
                    if packed.is_some() && lowerer.real_signal(array.base) {
                        lowerer.error(
                            "packed selection requires integral array elements",
                            access.span,
                        );
                        values.push(lowerer.unknown(1));
                        continue;
                    }
                    lowerer.signals[usize::from(array.base)].declared_range()
                } else if lowerer
                    .analog_array(&access.name)
                    .is_some_and(|(quantity, _, _)| {
                        packed.is_none()
                            || quantity
                                == super::super::digital::DigitalAnalogQuantity::IntegerVariable
                    })
                {
                    INTEGER_BOUNDS
                } else {
                    lowerer.error("selection requires a supported unpacked array", access.span);
                    values.push(lowerer.unknown(1));
                    continue;
                };
                if packed.is_some() {
                    pending.push(Work::ArraySelect(block, access, range, context.width));
                }
                let signed = rank == 1 && shapes.get(indices[0]).signed;
                pending.push(if lowerer.is_driver_array(&access.name) {
                    Work::ResolverDriver(block, signed)
                } else {
                    Work::ArrayRead(block, &access.name, access.span, signed)
                });
                if rank > 1 {
                    let dimensions = lowerer
                        .array_dimensions(&access.name)
                        .expect("resolved array")
                        .to_vec();
                    let signed = indices
                        .iter()
                        .map(|index| shapes.get(index).signed)
                        .collect();
                    pending.push(Work::ArrayOffset(block, dimensions, signed));
                }
                pending.extend(
                    indices
                        .into_iter()
                        .rev()
                        .map(|index| Work::Expression(block, index, value_mode(shapes.get(index)))),
                );
            }
            Expression::Conditional(value) => {
                let domain = if real {
                    ConditionalDomain::Real {
                        short: matches!(mode, Mode::ShortReal),
                    }
                } else {
                    ConditionalDomain::FourState(context)
                };
                pending.push(Work::Conditional(block, value, domain));
                pending.push(Work::Expression(block, &value.condition, Mode::Condition));
            }
            Expression::Call(call)
                if lowerer.user_function(call).is_none()
                    && DigitalMathFunction::from_ams_name(&call.name).is_some() =>
            {
                let math = DigitalMathFunction::from_ams_name(&call.name)
                    .expect("matched AMS math function");
                if call.args.len() != math.arity() {
                    lowerer.error(
                        format!("`{}` takes {} argument(s)", call.name, math.arity()),
                        call.span,
                    );
                    values.push(lowerer.real_constant(0.0));
                    continue;
                }
                let op = if real {
                    Operation::Math(math)
                } else {
                    Operation::PackedMath(math, context)
                };
                pending.push(Work::Apply(block, op));
                let mode = if real {
                    Mode::Real
                } else {
                    Mode::Operand(context)
                };
                for argument in call.args.iter().rev() {
                    pending.push(Work::Expression(block, argument, mode));
                }
            }
            Expression::SystemFunction(call)
                if matches!(call.name.as_str(), "$bits" | crate::ast::BITS_TYPE) =>
            {
                values.push(bits::lower(lowerer, shapes, call));
            }
            // `$size(drivers)` and `drivers.size()`, inside a nettype's
            // resolution function: how many drivers the net being resolved
            // has, and the bound of a `foreach` over them.
            Expression::SystemFunction(function) if lowerer.driver_array_count(function) => {
                values.push(lowerer.builder.push(
                    block,
                    // A count is an `int` (sections 7.5.2 and 20.7), which this
                    // IR carries the way it carries every integral value:
                    // a 32-bit signed four-state word, as `$driver_count`
                    // is carried.
                    CfgValueType::FourState { width: 32 },
                    CfgValueKind::DigitalResolverDriverCount,
                ));
            }
            Expression::SystemFunction(call) if ArrayQuery::from_name(&call.name).is_some() => {
                let query = ArrayQuery::from_name(&call.name).expect("matched dimension query");
                if let Some(dimension) = call.args.get(1) {
                    pending.push(Work::Dimension(block, call, query));
                    pending.push(Work::Expression(
                        block,
                        dimension,
                        Mode::Bits(Context::SELF_DETERMINED),
                    ));
                } else {
                    values.push(bits::lower_dimensions(
                        lowerer, shapes, block, call, query, None,
                    ));
                }
            }
            // The whole array has no value of its own: section 6.6.7 gives
            // the function the driver values to read, not an array to pass
            // on, copy or assign.
            Expression::Identifier(identifier) if lowerer.is_driver_array(&identifier.name) => {
                lowerer.error(
                    format!(
                        "`{}` is the driver array of a nettype's resolution function, which can \
                         only be indexed (`{0}[i]`), iterated (`foreach ({0}[i])`) or asked for \
                         its size (`{0}.size()`); the array itself has no value (IEEE 1800-2017 \
                         section 6.6.7)",
                        identifier.name
                    ),
                    identifier.span,
                );
                values.push(lowerer.real_constant(0.0));
            }
            Expression::SystemFunction(call) if call.expression_step().is_some() => {
                let step = call.expression_step().expect("matched expression step");
                values.push(lowerer.expression_step(block, step, &call.args[0], shape));
            }
            Expression::SystemFunction(function) if function.name == "$bitstoshortreal" && real => {
                let [argument] = function.args.as_slice() else {
                    lowerer.invalid("$bitstoshortreal takes one argument", function.span);
                    values.push(lowerer.real_constant(0.0));
                    continue;
                };
                let input = shapes.get(argument);
                pending.push(Work::Apply(block, Operation::BitsToShortReal));
                if input.real {
                    push_unary(
                        &mut pending,
                        block,
                        Operation::RealToInteger(32),
                        argument,
                        value_mode(input),
                    );
                } else {
                    pending.push(Work::Expression(
                        block,
                        argument,
                        Mode::Operand(Context {
                            width: 32,
                            signed: input.signed,
                        }),
                    ));
                }
            }
            Expression::SystemFunction(function)
                if function.name == "$shortrealtobits" && !real =>
            {
                if let [argument] = function.args.as_slice() {
                    let input = shapes.get(argument);
                    push_unary(
                        &mut pending,
                        block,
                        Operation::ShortRealToBits((!input.real).then_some(input.signed)),
                        argument,
                        value_mode(input),
                    );
                } else {
                    lowerer.invalid("$shortrealtobits takes one argument", function.span);
                    values.push(lowerer.unknown(32));
                }
            }
            Expression::SystemFunction(function) if function.name == "$bitstoreal" && real => {
                if let Some(input) = function.args.first() {
                    push_unary(
                        &mut pending,
                        block,
                        Operation::BitsToReal,
                        input,
                        Mode::Operand(Context {
                            width: REAL_BIT_PATTERN_WIDTH,
                            // The pattern fixes the width. The argument's sign
                            // still controls extension and arithmetic shifts.
                            signed: shapes.get(input).signed,
                        }),
                    );
                } else {
                    values.push(lowerer.real_constant(0.0));
                }
            }
            Expression::SystemFunction(function) if function.name == "$realtobits" && !real => {
                if let Some(input) = function.args.first() {
                    push_unary(
                        &mut pending,
                        block,
                        Operation::RealToBits,
                        input,
                        Mode::Real,
                    );
                } else {
                    values.push(lowerer.unknown(REAL_BIT_PATTERN_WIDTH));
                }
            }
            Expression::SystemFunction(function)
                if function.name == crate::ast::PACKED_AXIS_INDEX =>
            {
                // Keep the index self-determined. Reject an unknown or invalid
                // coordinate before multiplying by this axis's stride.
                if let [
                    argument,
                    Expression::Number(left),
                    Expression::Number(right),
                ] = function.args.as_slice()
                    && let (Ok(left), Ok(right)) =
                        (left.raw.parse::<i64>(), right.raw.parse::<i64>())
                    && !shapes.get(argument).real
                {
                    pending.push(Work::ArrayOffset(
                        block,
                        vec![(left, right)],
                        vec![shapes.get(argument).signed],
                    ));
                    pending.push(Work::Expression(
                        block,
                        argument,
                        Mode::Bits(Context::SELF_DETERMINED),
                    ));
                } else {
                    lowerer.error("a packed coordinate must be integral", function.span);
                    values.push(lowerer.unknown(64));
                }
            }
            Expression::SystemFunction(function)
                if function.name == crate::ast::PACKED_ROW_INDEX =>
            {
                if let [argument] = function.args.as_slice()
                    && !shapes.get(argument).real
                    && shape.width <= crate::semantic::MAX_DIGITAL_VECTOR_WIDTH
                {
                    pending.push(Work::Apply(
                        block,
                        Operation::Resize(Context {
                            width: shape.width,
                            signed: shapes.get(argument).signed,
                        }),
                    ));
                    pending.push(Work::Expression(
                        block,
                        argument,
                        Mode::Bits(Context::SELF_DETERMINED),
                    ));
                } else {
                    lowerer.error("a packed row index must be integral and leave room for signed row address arithmetic",function.span);
                    values.push(lowerer.unknown(1));
                }
            }
            // IEEE 1364-2005 section 5.5.1: the operand is self-determined and
            // keeps its bits; only the signedness the shape reports changes,
            // and the enclosing operator extends by it.
            Expression::SystemFunction(function)
                if matches!(function.name.as_str(), "$signed" | "$unsigned") =>
            {
                match function.args.as_slice() {
                    [argument] if !shapes.get(argument).real => pending.push(Work::Expression(
                        block,
                        argument,
                        Mode::Bits(Context::SELF_DETERMINED),
                    )),
                    _ => {
                        lowerer.invalid(
                            format!("`{}` takes one integral argument", function.name),
                            function.span,
                        );
                        values.push(lowerer.unknown(1));
                    }
                }
            }
            Expression::SystemFunction(function) if function.name == "$itor" && real => {
                match function.args.as_slice() {
                    // IEEE 1364-2005 section 17.8: the argument is an
                    // integer, so a real one converts as an assignment to an
                    // `integer` does (section 4.8.2), rounded half away from
                    // zero to 32 bits, before it converts back.
                    [argument] if shapes.get(argument).real => {
                        pending.push(Work::Apply(block, Operation::ToReal(true)));
                        push_unary(
                            &mut pending,
                            block,
                            Operation::RealToInteger(32),
                            argument,
                            Mode::Real,
                        );
                    }
                    [argument] => pending.push(Work::Expression(block, argument, Mode::Real)),
                    _ => values.push(lowerer.real_constant(0.0)),
                }
            }
            Expression::SystemFunction(function) if function.name == "$rtoi" && !real => {
                match function.args.as_slice() {
                    [argument] => push_unary(
                        &mut pending,
                        block,
                        Operation::RealToIntegerTruncated,
                        argument,
                        Mode::Real,
                    ),
                    _ => values.push(lowerer.unknown(32)),
                }
            }
            Expression::SystemFunction(call) if BitQuery::from_name(&call.name).is_some() => {
                let query = BitQuery::from_name(&call.name).expect("matched bit query");
                if !query.accepts(call.args.len())
                    || call.args.iter().any(|arg| shapes.get(arg).real)
                {
                    let detail = if query == BitQuery::CountBits {
                        "requires an integral bit vector and at least one integral control"
                    } else {
                        "requires one integral bit vector"
                    };
                    lowerer.error(format!("`{}` {detail}", call.name), call.span);
                    values.push(lowerer.unknown(query.width()));
                    continue;
                }
                pending.push(Work::BitQuery(block, query, values.len()));
                for argument in call.args.iter().rev() {
                    pending.push(Work::Expression(
                        block,
                        argument,
                        Mode::Bits(Context::SELF_DETERMINED),
                    ));
                }
            }
            Expression::SystemFunction(function) if function.name == "$clog2" && !real => {
                match function.args.as_slice() {
                    [argument] if !shapes.get(argument).real => push_unary(
                        &mut pending,
                        block,
                        Operation::Clog2,
                        argument,
                        Mode::Bits(Context::SELF_DETERMINED),
                    ),
                    _ => {
                        lowerer.error("`$clog2` takes one integral argument", function.span);
                        values.push(lowerer.unknown(32));
                    }
                }
            }
            Expression::SystemFunction(function)
                if real && DigitalMathFunction::from_name(&function.name).is_some() =>
            {
                let math =
                    DigitalMathFunction::from_name(&function.name).expect("matched math function");
                if function.args.len() != math.arity() {
                    lowerer.error(
                        format!("`{}` takes {} argument(s)", function.name, math.arity()),
                        function.span,
                    );
                    values.push(lowerer.real_constant(0.0));
                } else {
                    pending.push(Work::Apply(block, Operation::Math(math)));
                    for argument in function.args.iter().rev() {
                        pending.push(Work::Expression(block, argument, Mode::Real));
                    }
                }
            }
            Expression::SystemFunction(function)
                if super::super::digital::DigitalSystemCallKind::from_name(&function.name)
                    .is_some_and(|kind| kind.is_function()) =>
            {
                values.push(lowerer.system_function_value(block, function));
            }
            Expression::Unary(value) => {
                if value.op == UnaryOp::ToInteger {
                    lowerer.invariant(
                        "analog integer conversion reached four-state lowering",
                        value.span,
                    );
                    values.push(lowerer.unknown(context.width.max(1)));
                    continue;
                }
                let child_shape = shapes[&key(&value.operand)];
                let child_mode = if real {
                    mode
                } else if value.op == UnaryOp::Not {
                    if child_shape.real {
                        Mode::Condition
                    } else {
                        Mode::Bits(Context::SELF_DETERMINED)
                    }
                } else {
                    Mode::Operand(context)
                };
                push_unary(
                    &mut pending,
                    block,
                    Operation::Unary(value.op, context, real),
                    &value.operand,
                    child_mode,
                );
            }
            Expression::Binary(value) if matches!(value.op, BinaryOp::And | BinaryOp::Or) => {
                // VAMS-2023 4.2.3: only a definite controlling left operand
                // skips the right side. An X/Z truth value still needs it.
                // Stateful analog operators are rejected by digital analysis;
                // continuous probes are reads and can be skipped.
                let op = if value.op == BinaryOp::And {
                    LogicalOp::And
                } else {
                    LogicalOp::Or
                };
                pending.push(Work::LogicalLeft(block, op, &value.right));
                pending.push(Work::Expression(block, &value.left, Mode::Condition));
            }
            Expression::Binary(value) => {
                if matches!(
                    value.op,
                    BinaryOp::CheckedValue
                        | BinaryOp::DiscreteValue
                        | BinaryOp::IntAdd
                        | BinaryOp::IntSub
                        | BinaryOp::IntMul
                        | BinaryOp::IntDiv
                        | BinaryOp::IntMod
                        | BinaryOp::IntPow
                ) {
                    lowerer.invariant(
                        "an internal analog integer operator cannot appear in a digital process",
                        value.span,
                    );
                    values.push(lowerer.unknown(context.width.max(1)));
                    continue;
                }
                let left = shapes[&key(&value.left)];
                let right = shapes[&key(&value.right)];
                let real_compare = real_compare_op(value.op).is_some() && (left.real || right.real);
                let (left_mode, right_mode, operation_context) = if real || real_compare {
                    let child_mode = if real {
                        mode
                    } else if left.common_short(right) {
                        Mode::ShortReal
                    } else {
                        Mode::Real
                    };
                    (child_mode, child_mode, context)
                } else {
                    match value.op {
                        BinaryOp::And | BinaryOp::Or => {
                            unreachable!("logical control-flow lowering")
                        }
                        BinaryOp::Eq
                        | BinaryOp::Ne
                        | BinaryOp::Lt
                        | BinaryOp::Le
                        | BinaryOp::Gt
                        | BinaryOp::Ge => {
                            // The comparison supplies its own shared operand context.
                            let comparison = Context {
                                width: left.width.max(right.width),
                                signed: left.signed && right.signed,
                            };
                            (
                                Mode::Operand(comparison),
                                Mode::Operand(comparison),
                                comparison,
                            )
                        }
                        BinaryOp::Shl | BinaryOp::Shr | BinaryOp::Pow => (
                            Mode::Operand(context),
                            Mode::Bits(Context::SELF_DETERMINED),
                            context,
                        ),
                        _ => (Mode::Operand(context), Mode::Operand(context), context),
                    }
                };
                pending.push(Work::Apply(
                    block,
                    Operation::Binary(
                        value.op,
                        operation_context,
                        right.signed,
                        if real_compare {
                            BinaryDomain::RealComparison
                        } else if matches!(mode, Mode::ShortReal) {
                            BinaryDomain::ShortReal
                        } else if real {
                            BinaryDomain::Real
                        } else {
                            BinaryDomain::Integral
                        },
                    ),
                ));
                pending.push(Work::Expression(block, &value.right, right_mode));
                pending.push(Work::Expression(block, &value.left, left_mode));
            }
            Expression::Digital(DigitalExpr::Xnor(value)) => {
                pending.push(Work::Apply(block, Operation::Xnor(context)));
                pending.push(Work::Expression(
                    block,
                    &value.right,
                    Mode::Operand(context),
                ));
                pending.push(Work::Expression(block, &value.left, Mode::Operand(context)));
            }
            Expression::Digital(DigitalExpr::ArithmeticShiftRight(value)) => {
                pending.push(Work::Apply(block, Operation::ArithmeticShift(context)));
                pending.push(Work::Expression(
                    block,
                    &value.right,
                    Mode::Bits(Context::SELF_DETERMINED),
                ));
                pending.push(Work::Expression(block, &value.left, Mode::Operand(context)));
            }
            Expression::Digital(DigitalExpr::Inside(set)) => {
                let shape = set
                    .items
                    .iter()
                    .fold(shapes.get(&set.value), |shape, item| {
                        shape.common(shapes.get(item))
                    });
                pending.push(Work::Membership(block, shape, &set.items, None));
                pending.push(Work::Expression(block, &set.value, shape.comparison_mode()));
            }
            Expression::Digital(DigitalExpr::ValueRange(range)) => {
                lowerer.error(
                    "an inside range must be part of a membership list",
                    range.span,
                );
                values.push(lowerer.unknown(1));
            }
            Expression::Digital(
                DigitalExpr::CaseEquality(value) | DigitalExpr::WildcardEquality(value),
            ) => {
                let left = shapes[&key(&value.left)];
                let right = shapes[&key(&value.right)];
                let wildcard = matches!(
                    expression,
                    Expression::Digital(DigitalExpr::WildcardEquality(_))
                );
                if left.real || right.real {
                    let operator = match (wildcard, value.negate) {
                        (false, true) => "!==",
                        (false, false) => "===",
                        (true, true) => "!=?",
                        (true, false) => "==?",
                    };
                    lowerer.error(format!("{operator} cannot compare real operands. Use == or != to compare numeric values or wreal4state X/Z tags"), value.span);
                    values.push(lowerer.unknown(1));
                    continue;
                }
                let context = Context {
                    width: left.width.max(right.width),
                    signed: left.signed && right.signed,
                };
                pending.push(Work::Apply(
                    block,
                    if wildcard {
                        Operation::WildcardEquality(context, value.negate)
                    } else {
                        Operation::CaseEquality(context.signed, value.negate)
                    },
                ));
                pending.push(Work::Expression(
                    block,
                    &value.right,
                    Mode::Operand(context),
                ));
                pending.push(Work::Expression(block, &value.left, Mode::Operand(context)));
            }
            Expression::Digital(DigitalExpr::EnumStep(step)) => {
                pending.push(Work::EnumStep(block, step, values.len()));
                for arg in [&step.count, &step.current] {
                    pending.push(Work::Expression(
                        block,
                        arg,
                        Mode::Bits(Context::SELF_DETERMINED),
                    ));
                }
            }
            Expression::Digital(DigitalExpr::IntegralCast(cast)) => {
                if matches!(cast.target, IntegralCastTarget::RealMember) {
                    push_unary(
                        &mut pending,
                        block,
                        Operation::BitsToReal,
                        &cast.operand,
                        Mode::Operand(Context {
                            width: REAL_BIT_PATTERN_WIDTH,
                            signed: false,
                        }),
                    );
                    continue;
                }
                let operand = shapes.get(&cast.operand);
                let named = match &cast.target {
                    IntegralCastTarget::Width(width) => bits::named_cast(lowerer, width),
                    _ => None,
                };
                if let IntegralCastTarget::Width(width) = &cast.target {
                    if named.is_none()
                        && (shapes.get(width).real || shapes.indexed_width(width).is_none())
                    {
                        lowerer.error(
                            format!(
                                "cast size must be a constant integer from 1 through {}",
                                crate::semantic::MAX_DIGITAL_VECTOR_WIDTH
                            ),
                            width.span(),
                        );
                        values.push(lowerer.unknown(1));
                        continue;
                    }
                }
                if operand.real
                    && named.is_none()
                    && matches!(
                        cast.target,
                        IntegralCastTarget::Signing(_) | IntegralCastTarget::Width(_)
                    )
                {
                    lowerer.error(
                        "signing and size casts require an integral operand",
                        cast.span,
                    );
                    values.push(lowerer.unknown(shape.width));
                    continue;
                }
                if matches!(cast.target, IntegralCastTarget::Integral(ty) if ty.is_two_state())
                    || matches!(
                        cast.target,
                        IntegralCastTarget::TwoStateElement
                            | IntegralCastTarget::RecordField {
                                two_state: true,
                                ..
                            }
                    )
                    || named.is_some_and(|(_, ty)| ty.is_two_state())
                {
                    pending.push(Work::Apply(block, Operation::ToTwoState));
                }
                // A type or size cast is an assignment context. Its width
                // flows into arithmetic, but the expression's own signedness
                // determines extension. No outer context enters the cast.
                let mode = if operand.real {
                    pending.push(Work::Apply(block, Operation::RealToInteger(shape.width)));
                    value_mode(operand)
                } else if matches!(cast.target, IntegralCastTarget::Signing(_)) {
                    Mode::Bits(Context::SELF_DETERMINED)
                } else {
                    Mode::Operand(Context {
                        width: shape.width,
                        signed: operand.signed,
                    })
                };
                pending.push(Work::Expression(block, &cast.operand, mode));
            }
            Expression::Digital(DigitalExpr::Reduction(value)) => {
                push_unary(
                    &mut pending,
                    block,
                    Operation::Reduction(value.op),
                    &value.operand,
                    Mode::Bits(Context::SELF_DETERMINED),
                );
            }
            // A call in the other domain converts through the leaf below.
            Expression::Call(call)
                if lowerer
                    .user_function(call)
                    .and_then(|function| function.result)
                    .is_some_and(|result| result.real == real) =>
            {
                values.push(lowerer.function_call_value(block, call));
            }
            // Parameter initializers and hierarchical calls can reach this
            // pass before a local semantic signature has been available.
            Expression::Call(call)
                if !call.resolved_builtin
                    && lowerer.user_routine(&call.name).is_some_and(|r| {
                        r.kind == super::super::digital::DigitalRoutineKind::VoidFunction
                    }) =>
            {
                lowerer.error("a void function has no expression value", call.span);
                values.push(if real {
                    lowerer.real_constant(0.0)
                } else {
                    lowerer.unknown(1)
                });
            }
            _ => values.push(if real {
                lowerer.real_expression_leaf(block, expression)
            } else {
                lowerer.sized_leaf(block, expression, context)
            }),
        }
    }
    debug_assert_eq!(values.len(), 1);
    values.pop().expect("expression result")
}

pub(super) fn value_mode(shape: Shape) -> Mode {
    if shape.short {
        Mode::ShortReal
    } else if shape.real {
        Mode::Real
    } else {
        Mode::Bits(Context::SELF_DETERMINED)
    }
}

#[allow(clippy::too_many_arguments)]
fn part_read(
    lowerer: &mut ProcessLowerer<'_>,
    block: BlockId,
    input: ValueId,
    range: VectorBounds,
    msb: &Expression,
    lsb: &Expression,
    span: Span,
    shapes: &Shapes,
    context_width: u32,
) -> ValueId {
    let high = shapes.constant(msb);
    let low = shapes.constant(lsb);
    let (Some(msb), Some(lsb)) = (high, low) else {
        if lowerer.unknown_part(msb, high, lsb, low) {
            return lowerer.unknown(context_width.max(1));
        }
        lowerer.error("a bit or part select must have constant bounds representable as signed 64-bit integers", span);
        return lowerer.unknown(1);
    };
    let Some(selected) = lowerer.validate_part_bounds(VectorBounds { msb, lsb }, range, span)
    else {
        return lowerer.unknown(1);
    };
    let width = selected.width();
    let (Some(msb), Some(lsb)) = (
        range.checked_position_of(selected.msb),
        range.checked_position_of(selected.lsb),
    ) else {
        return lowerer.unknown(width);
    };
    lowerer.builder.push(
        block,
        CfgValueType::FourState { width },
        CfgValueKind::DigitalPartSelect {
            input,
            msb,
            lsb,
            resize: false,
        },
    )
}

fn shortreal_to_bits(
    lowerer: &mut ProcessLowerer<'_>,
    block: BlockId,
    input: ValueId,
    integer_signed: Option<bool>,
) -> ValueId {
    lowerer.builder.push(
        block,
        CfgValueType::FourState { width: 32 },
        CfgValueKind::DigitalPure {
            function: DigitalPureFunction::ShortRealToBits { integer_signed },
            args: vec![input],
        },
    )
}

fn bits_to_shortreal(lowerer: &mut ProcessLowerer<'_>, block: BlockId, input: ValueId) -> ValueId {
    lowerer.builder.push(
        block,
        CfgValueType::Real,
        CfgValueKind::DigitalPure {
            function: DigitalPureFunction::BitsToShortReal,
            args: vec![input],
        },
    )
}

fn apply(
    lowerer: &mut ProcessLowerer<'_>,
    block: BlockId,
    operation: Operation,
    values: &mut Vec<ValueId>,
) -> ValueId {
    let right = values.pop().expect("operand result");
    let bits = |width| CfgValueType::FourState { width };
    let (ty, kind) = match operation {
        Operation::Resize(context) => {
            return lowerer.resize(block, right, context.width, context.signed);
        }
        Operation::ToTwoState => return lowerer.convert_two_state(block, right),
        Operation::ToReal(signed) => (
            CfgValueType::Real,
            CfgValueKind::DigitalIntegerToReal {
                input: right,
                signed,
            },
        ),
        Operation::Truth => return lowerer.truth_value(block, right),
        Operation::RealTruth => {
            let zero = lowerer.real_constant(0.0);
            (
                bits(1),
                CfgValueKind::DigitalRealCompare {
                    op: RealCompareOp::Ne,
                    left: right,
                    right: zero,
                },
            )
        }
        Operation::Unary(op, context, real) => match op {
            UnaryOp::ArrayIndex { lower, len } => {
                let Some(upper) = lower.checked_add(i64::from(len) - 1).filter(|_| {
                    len > 0 && u64::from(len) <= crate::semantic::max_array_elements() as u64
                }) else {
                    lowerer.error(
                        "invalid internal array coordinate bounds",
                        crate::source::Span::dummy(),
                    );
                    return lowerer.real_constant(f64::NAN);
                };
                let input = lowerer.builder.push(
                    block,
                    bits(64),
                    CfgValueKind::DigitalArrayOffset {
                        dimensions: vec![(lower, upper)],
                        indices: vec![(right, context.signed)],
                    },
                );
                (
                    CfgValueType::Real,
                    CfgValueKind::DigitalIntegerToReal {
                        input,
                        signed: false,
                    },
                )
            }

            UnaryOp::Pos | UnaryOp::ToReal => return right,
            UnaryOp::Not => (bits(1), CfgValueKind::DigitalLogicalNot { input: right }),
            UnaryOp::BitNot => (
                bits(context.width),
                CfgValueKind::DigitalBitwiseNot { input: right },
            ),
            UnaryOp::Neg if real => (
                CfgValueType::Real,
                CfgValueKind::DigitalRealNegate { input: right },
            ),
            UnaryOp::Neg => {
                let zero = lowerer.builder.push_leaf(
                    bits(context.width),
                    CfgValueKind::FourStateConstant(FourStateValue::zero(context.width)),
                );
                (
                    bits(context.width),
                    CfgValueKind::DigitalArithmetic {
                        op: ArithmeticOp::Sub,
                        left: zero,
                        right,
                        signed: context.signed,
                    },
                )
            }
            UnaryOp::ToInteger => unreachable!("refused before operand lowering"),
        },
        Operation::Binary(op, context, right_signed, domain) => {
            let left = values.pop().expect("left operand");
            if matches!(domain, BinaryDomain::RealComparison) {
                (
                    bits(1),
                    CfgValueKind::DigitalRealCompare {
                        op: real_compare_op(op).expect("comparison"),
                        left,
                        right,
                    },
                )
            } else if matches!(domain, BinaryDomain::Real | BinaryDomain::ShortReal) {
                let op = match op {
                    BinaryOp::Add => RealArithmeticOp::Add,
                    BinaryOp::Sub => RealArithmeticOp::Sub,
                    BinaryOp::Mul => RealArithmeticOp::Mul,
                    BinaryOp::Div => RealArithmeticOp::Div,
                    BinaryOp::Mod => RealArithmeticOp::Mod,
                    BinaryOp::Pow => RealArithmeticOp::Pow,
                    _ => unreachable!("real arithmetic classified"),
                };
                (
                    CfgValueType::Real,
                    if matches!(domain, BinaryDomain::ShortReal) {
                        CfgValueKind::DigitalPure {
                            function: DigitalPureFunction::ShortRealArithmetic(op),
                            args: vec![left, right],
                        }
                    } else {
                        CfgValueKind::DigitalRealArithmetic { op, left, right }
                    },
                )
            } else {
                let kind = match op {
                    BinaryOp::Add
                    | BinaryOp::Sub
                    | BinaryOp::Mul
                    | BinaryOp::Div
                    | BinaryOp::Mod => CfgValueKind::DigitalArithmetic {
                        op: match op {
                            BinaryOp::Add => ArithmeticOp::Add,
                            BinaryOp::Sub => ArithmeticOp::Sub,
                            BinaryOp::Mul => ArithmeticOp::Mul,
                            BinaryOp::Div => ArithmeticOp::Div,
                            _ => ArithmeticOp::Mod,
                        },
                        left,
                        right,
                        signed: context.signed,
                    },
                    BinaryOp::BitAnd | BinaryOp::BitOr | BinaryOp::BitXor => {
                        CfgValueKind::DigitalBitwise {
                            op: match op {
                                BinaryOp::BitAnd => BitwiseOp::And,
                                BinaryOp::BitOr => BitwiseOp::Or,
                                _ => BitwiseOp::Xor,
                            },
                            left,
                            right,
                        }
                    }
                    BinaryOp::And | BinaryOp::Or => unreachable!("logical control-flow lowering"),
                    BinaryOp::Eq | BinaryOp::Ne => {
                        return lowerer.builder.push(
                            block,
                            bits(1),
                            CfgValueKind::DigitalEquality {
                                left,
                                right,
                                negate: op == BinaryOp::Ne,
                                signed: context.signed,
                            },
                        );
                    }
                    BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
                        return lowerer.builder.push(
                            block,
                            bits(1),
                            CfgValueKind::DigitalRelational {
                                op: match op {
                                    BinaryOp::Lt => RelationalOp::Lt,
                                    BinaryOp::Le => RelationalOp::Le,
                                    BinaryOp::Gt => RelationalOp::Gt,
                                    _ => RelationalOp::Ge,
                                },
                                left,
                                right,
                                signed: context.signed,
                            },
                        );
                    }
                    BinaryOp::Shl | BinaryOp::Shr => CfgValueKind::DigitalShift {
                        op: if op == BinaryOp::Shl {
                            ShiftOp::Left
                        } else {
                            ShiftOp::Right
                        },
                        value: left,
                        count: right,
                    },
                    BinaryOp::Pow => CfgValueKind::DigitalPower {
                        base: left,
                        exponent: right,
                        base_signed: context.signed,
                        exponent_signed: right_signed,
                    },
                    _ => unreachable!("internal analog operator refused"),
                };
                (bits(context.width), kind)
            }
        }
        Operation::Xnor(context) => {
            let left = values.pop().expect("left operand");
            (
                bits(context.width),
                CfgValueKind::DigitalBitwise {
                    op: BitwiseOp::Xnor,
                    left,
                    right,
                },
            )
        }
        Operation::ArithmeticShift(context) => {
            let value = values.pop().expect("shift input");
            (
                bits(context.width),
                CfgValueKind::DigitalShift {
                    op: if context.signed {
                        ShiftOp::ArithmeticRight
                    } else {
                        ShiftOp::Right
                    },
                    value,
                    count: right,
                },
            )
        }
        Operation::WildcardEquality(context, negate) => {
            let left = values.pop().expect("wildcard selector");
            return membership::wildcard(lowerer, block, context, left, right, negate);
        }
        Operation::CaseEquality(signed, negate) => {
            let selector = values.pop().expect("case selector");
            let matched = lowerer.builder.push(
                block,
                bits(1),
                CfgValueKind::DigitalCaseMatch {
                    selector,
                    label: right,
                    kind: DigitalCaseMatch::Exact,
                    signed,
                },
            );
            if !negate {
                return matched;
            }
            (bits(1), CfgValueKind::DigitalLogicalNot { input: matched })
        }
        Operation::Reduction(op) => return lowerer.reduce_value(block, op, right),
        Operation::PackedMath(math, context) => {
            // Bind each argument once so an effectful call is never repeated.
            // A four-state comparison and select also retain the X/Z rules
            // for the equivalent conditional expression (LRM 2.4 §4.3.1).
            let (op, left, then_value) = match math {
                DigitalMathFunction::Abs => {
                    let zero = lowerer.builder.push_leaf(
                        bits(context.width),
                        CfgValueKind::FourStateConstant(FourStateValue::zero(context.width)),
                    );
                    let negative = lowerer.builder.push(
                        block,
                        bits(context.width),
                        CfgValueKind::DigitalArithmetic {
                            op: ArithmeticOp::Sub,
                            left: zero,
                            right,
                            signed: context.signed,
                        },
                    );
                    (RelationalOp::Gt, zero, negative)
                }
                DigitalMathFunction::Min | DigitalMathFunction::Max => {
                    let left = values.pop().expect("left math argument");
                    (
                        if matches!(math, DigitalMathFunction::Min) {
                            RelationalOp::Lt
                        } else {
                            RelationalOp::Gt
                        },
                        left,
                        left,
                    )
                }
                _ => unreachable!("real function follows its own math path"),
            };
            let condition = lowerer.builder.push(
                block,
                bits(1),
                CfgValueKind::DigitalRelational {
                    op,
                    left,
                    right,
                    signed: context.signed,
                },
            );
            (
                bits(context.width),
                CfgValueKind::DigitalSelect {
                    condition,
                    then_value,
                    else_value: right,
                },
            )
        }
        Operation::ShortRealToBits(signed) => {
            return shortreal_to_bits(lowerer, block, right, signed);
        }
        Operation::BitsToShortReal => return bits_to_shortreal(lowerer, block, right),
        Operation::BitsToReal => (
            CfgValueType::Real,
            CfgValueKind::DigitalBitsToReal { input: right },
        ),
        Operation::RealToBits => (
            bits(REAL_BIT_PATTERN_WIDTH),
            CfgValueKind::DigitalRealToBits { input: right },
        ),
        Operation::Math(math) => {
            let args = if math.arity() == 2 {
                let left = values.pop().expect("left math argument");
                vec![left, right]
            } else {
                vec![right]
            };
            (
                CfgValueType::Real,
                CfgValueKind::DigitalPure {
                    function: super::super::digital_value::DigitalPureFunction::Math(math),
                    args,
                },
            )
        }
        Operation::RealToIntegerTruncated => {
            let truncated = lowerer.builder.push(
                block,
                CfgValueType::Real,
                CfgValueKind::DigitalPure {
                    function: super::super::digital_value::DigitalPureFunction::Math(
                        DigitalMathFunction::Truncate,
                    ),
                    args: vec![right],
                },
            );
            (
                bits(32),
                CfgValueKind::DigitalRealToInteger {
                    input: truncated,
                    width: 32,
                },
            )
        }
        Operation::RealToInteger(width) => (
            bits(width),
            CfgValueKind::DigitalRealToInteger {
                input: right,
                width,
            },
        ),
        Operation::Clog2 => (
            bits(32),
            CfgValueKind::DigitalPure {
                function: super::super::digital_value::DigitalPureFunction::Clog2,
                args: vec![right],
            },
        ),
    };
    lowerer.builder.push(block, ty, kind)
}

// Conditional continuations keep arm evaluation lazy without recursive lowering.
// ProcessBuilder follows continue_at redirects when an arm creates nested CFG.
struct ConditionalFrame {
    block: BlockId,
    condition: ValueId,
    is_false: ValueId,
    is_true: ValueId,
    then_block: BlockId,
    else_block: BlockId,
    join: BlockId,
    domain: ConditionalDomain,
}

fn domain_mode(domain: ConditionalDomain) -> Mode {
    match domain {
        ConditionalDomain::Real { short: true } => Mode::ShortReal,
        ConditionalDomain::Real { short: false } => Mode::Real,
        ConditionalDomain::FourState(context) => Mode::Operand(context),
    }
}

impl ConditionalFrame {
    fn start(
        lowerer: &mut ProcessLowerer<'_>,
        block: BlockId,
        condition: ValueId,
        domain: ConditionalDomain,
    ) -> Self {
        let bits = CfgValueType::FourState { width: 1 };
        let zero = lowerer.builder.push_leaf(
            bits,
            CfgValueKind::FourStateConstant(FourStateValue::from_u64(1, 0)),
        );
        let one = lowerer.builder.push_leaf(
            bits,
            CfgValueKind::FourStateConstant(FourStateValue::from_u64(1, 1)),
        );
        let is_false = lowerer.builder.push(
            block,
            bits,
            CfgValueKind::DigitalCaseMatch {
                selector: condition,
                label: zero,
                kind: DigitalCaseMatch::Exact,
                signed: false,
            },
        );
        let is_true = lowerer.builder.push(
            block,
            bits,
            CfgValueKind::DigitalCaseMatch {
                selector: condition,
                label: one,
                kind: DigitalCaseMatch::Exact,
                signed: false,
            },
        );
        let then_block = lowerer.builder.create_block();
        let else_block = lowerer.builder.create_block();
        let join = lowerer.builder.create_block();
        lowerer.builder.set_terminator(
            block,
            CfgTerminator::Branch {
                condition: is_false,
                then_target: else_block,
                then_args: Vec::new(),
                else_target: then_block,
                else_args: Vec::new(),
            },
        );
        lowerer.builder.seal_block(then_block);
        Self {
            block,
            condition,
            is_false,
            is_true,
            then_block,
            else_block,
            join,
            domain,
        }
    }

    fn finish_then(&self, lowerer: &mut ProcessLowerer<'_>, then_at_else: &mut [ValueId]) {
        lowerer.builder.set_terminator(
            self.then_block,
            CfgTerminator::Branch {
                condition: self.is_true,
                then_target: self.join,
                then_args: Vec::new(),
                else_target: self.else_block,
                else_args: Vec::new(),
            },
        );
        // A false condition skips the first arm. Only an ambiguous condition
        // carries its actual value to the second arm. A real merge also
        // needs both operands to distinguish matching Z from conflicting
        // real-net states. Ordinary ambiguous numeric reals still yield zero.
        let placeholder = match self.domain {
            ConditionalDomain::Real { .. } => lowerer.real_constant(0.0),
            ConditionalDomain::FourState(context) => lowerer.unknown(context.width),
        };
        for value in then_at_else {
            *value = lowerer.builder.merge_values(
                self.else_block,
                &[(self.block, placeholder), (self.then_block, *value)],
            );
        }
        lowerer.builder.seal_block(self.else_block);
    }

    fn finish(
        self,
        lowerer: &mut ProcessLowerer<'_>,
        then_value: ValueId,
        then_at_else: ValueId,
        else_value: ValueId,
    ) -> ValueId {
        let mut result = [self.select(lowerer, self.condition, then_at_else, else_value)];
        self.join(lowerer, &[then_value], &mut result);
        result[0]
    }

    fn select(
        &self,
        lowerer: &mut ProcessLowerer<'_>,
        condition: ValueId,
        then_value: ValueId,
        else_value: ValueId,
    ) -> ValueId {
        let (ty, kind) = match self.domain {
            ConditionalDomain::Real { .. } => (
                CfgValueType::Real,
                CfgValueKind::DigitalRealSelect {
                    condition,
                    then_value,
                    else_value,
                },
            ),
            ConditionalDomain::FourState(context) => (
                CfgValueType::FourState {
                    width: context.width,
                },
                CfgValueKind::DigitalSelect {
                    condition,
                    then_value,
                    else_value,
                },
            ),
        };
        lowerer.builder.push(self.else_block, ty, kind)
    }

    fn join(
        self,
        lowerer: &mut ProcessLowerer<'_>,
        then_values: &[ValueId],
        results: &mut [ValueId],
    ) {
        debug_assert_eq!(then_values.len(), results.len());
        lowerer.builder.set_terminator(
            self.else_block,
            CfgTerminator::Jump {
                target: self.join,
                args: Vec::new(),
            },
        );
        for (&then_value, result) in then_values.iter().zip(results) {
            *result = lowerer.builder.merge_values(
                self.join,
                &[(self.then_block, then_value), (self.else_block, *result)],
            );
        }
        lowerer.builder.seal_block(self.join);
        lowerer.builder.continue_at(self.block, self.join);
    }

    // IEEE 1800-2017 11.4.11 compares each outer element by logical
    // equality. If the element is itself an array, a single differing
    // word defaults the entire row. A known false predicate bypasses this.
    fn finish_array(
        self,
        lowerer: &mut ProcessLowerer<'_>,
        then_values: &[ValueId],
        then_at_else: &[ValueId],
        results: &mut [ValueId],
        stride: usize,
        default: ValueId,
    ) {
        let flag = CfgValueType::FourState { width: 1 };
        let block = self.else_block;
        for (a, b) in then_at_else
            .chunks_exact(stride)
            .zip(results.chunks_exact_mut(stride))
        {
            let mut matches = None;
            for (&left, &right) in a.iter().zip(b.iter()) {
                let compare = match self.domain {
                    ConditionalDomain::Real { .. } => CfgValueKind::DigitalRealCompare {
                        op: RealCompareOp::Eq,
                        left,
                        right,
                    },
                    ConditionalDomain::FourState(_) => CfgValueKind::DigitalEquality {
                        left,
                        right,
                        negate: false,
                        signed: false,
                    },
                };
                let same = lowerer.builder.push(block, flag, compare);
                matches = Some(match matches {
                    None => same,
                    Some(previous) => lowerer.builder.push(
                        block,
                        flag,
                        CfgValueKind::DigitalBitwise {
                            op: BitwiseOp::And,
                            left: previous,
                            right: same,
                        },
                    ),
                });
            }
            let keep = lowerer.builder.push(
                block,
                flag,
                CfgValueKind::DigitalBitwise {
                    op: BitwiseOp::Or,
                    left: self.is_false,
                    right: matches.expect("nonempty array element"),
                },
            );
            for value in b {
                *value = self.select(lowerer, keep, *value, default);
            }
        }
        self.join(lowerer, then_values, results);
    }
}

// Use a single control-flow split for each array conditional. Distributing
// the predicate over element reads would repeat side effects and change
// evaluation order for X/Z predicates. Nested choices use an explicit stack.
pub(super) fn conditional_array(
    lowerer: &mut ProcessLowerer<'_>,
    block: BlockId,
    name: &str,
    target: &crate::array_values::ArrayType,
    value: &Expression,
) -> Result<Vec<ValueId>, String> {
    use crate::array_values::ElementType;
    let domain = match target.element {
        ElementType::Integral { width, signed } => {
            ConditionalDomain::FourState(Context { width, signed })
        }
        ElementType::Real => ConditionalDomain::Real { short: false },
        ElementType::String => return Err("conditional string arrays are unsupported".into()),
    };
    let stride = target.layout.axes()[0].stride();
    let default = match domain {
        ConditionalDomain::Real { .. } => lowerer.real_constant(0.0),
        ConditionalDomain::FourState(context) if lowerer.two_state_name(name) => {
            lowerer.builder.push_leaf(
                CfgValueType::FourState {
                    width: context.width,
                },
                CfgValueKind::FourStateConstant(FourStateValue::from_u64(context.width, 0)),
            )
        }
        ConditionalDomain::FourState(context) => lowerer.unknown(context.width),
    };
    enum Work<'a> {
        Operand(BlockId, &'a Expression),
        Then(ConditionalFrame, &'a Expression),
        Else(ConditionalFrame, Vec<ValueId>, Vec<ValueId>),
    }
    let mut work = vec![Work::Operand(block, value)];
    let mut values = Vec::new();
    while let Some(item) = work.pop() {
        match item {
            Work::Operand(block, Expression::Conditional(choice)) => {
                let condition = lowerer.condition(block, &choice.condition);
                let frame = ConditionalFrame::start(lowerer, block, condition, domain);
                let next = frame.then_block;
                work.push(Work::Then(frame, &choice.else_expr));
                work.push(Work::Operand(next, &choice.then_expr));
            }
            Work::Operand(block, expression) => {
                values = lowerer.array_operand(block, name, target, expression, true)?;
            }
            Work::Then(frame, alternate) => {
                let mut at_else = values.clone();
                frame.finish_then(lowerer, &mut at_else);
                let next = frame.else_block;
                work.push(Work::Else(frame, std::mem::take(&mut values), at_else));
                work.push(Work::Operand(next, alternate));
            }
            Work::Else(frame, then_values, at_else) => {
                frame.finish_array(
                    lowerer,
                    &then_values,
                    &at_else,
                    &mut values,
                    stride,
                    default,
                );
            }
        }
    }
    Ok(values)
}

// A logical RHS is evaluated only if the left truth value is not the known
// controlling value. Its own nested CFG and sample barriers may redirect
// right_block; ProcessBuilder resolves that continuation for the join.
struct LogicalFrame {
    block: BlockId,
    op: LogicalOp,
    left: ValueId,
    controlling: ValueId,
    right_block: BlockId,
    join: BlockId,
}

impl LogicalFrame {
    fn start(
        lowerer: &mut ProcessLowerer<'_>,
        block: BlockId,
        op: LogicalOp,
        left: ValueId,
    ) -> Self {
        let bits = CfgValueType::FourState { width: 1 };
        let controlling = lowerer.builder.push_leaf(
            bits,
            CfgValueKind::FourStateConstant(FourStateValue::from_u64(
                1,
                u64::from(op == LogicalOp::Or),
            )),
        );
        let skip = lowerer.builder.push(
            block,
            bits,
            CfgValueKind::DigitalCaseMatch {
                selector: left,
                label: controlling,
                kind: DigitalCaseMatch::Exact,
                signed: false,
            },
        );
        let right_block = lowerer.builder.create_block();
        let join = lowerer.builder.create_block();
        lowerer.builder.set_terminator(
            block,
            CfgTerminator::Branch {
                condition: skip,
                then_target: join,
                then_args: Vec::new(),
                else_target: right_block,
                else_args: Vec::new(),
            },
        );
        lowerer.builder.seal_block(right_block);
        Self {
            block,
            op,
            left,
            controlling,
            right_block,
            join,
        }
    }

    fn finish(self, lowerer: &mut ProcessLowerer<'_>, right: ValueId) -> ValueId {
        let evaluated = lowerer.builder.push(
            self.right_block,
            CfgValueType::FourState { width: 1 },
            CfgValueKind::DigitalLogical {
                op: self.op,
                left: self.left,
                right,
            },
        );
        lowerer.builder.set_terminator(
            self.right_block,
            CfgTerminator::Jump {
                target: self.join,
                args: Vec::new(),
            },
        );
        let result = lowerer.builder.merge_values(
            self.join,
            &[
                (self.block, self.controlling),
                (self.right_block, evaluated),
            ],
        );
        lowerer.builder.seal_block(self.join);
        lowerer.builder.continue_at(self.block, self.join);
        result
    }
}
