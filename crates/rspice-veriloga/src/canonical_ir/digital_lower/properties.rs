//! Map bounded concurrent assertions into their declaring instance. The
//! observer accepts pure integral expressions over static signals.
use super::super::digital::DigitalScope;
use super::*;
use crate::ast::{ConcurrentAssertion, DigitalExpr, Identifier};
use crate::canonical_ir::digital_properties::{
    DigitalProperty, MAX_OPERATIONS, PropertyFailure, PropertyOp as Op, Sample,
};

type Error = DigitalLoweringDiagnostic;
struct Context<'a> {
    scope: &'a HashMap<&'a str, DigitalSignalId>,
    signals: &'a [DigitalSignal],
    owner: &'a DigitalScope,
    constants: &'a ResolvedConstants,
}

fn refuse(span: Span, reason: &str) -> Error {
    Error::refusal(format!("concurrent assertion: {reason}"), span.into())
}

fn bit(expr: &Expression) -> Option<bool> {
    let raw = match expr {
        Expression::Number(n) => &n.raw,
        Expression::Digital(DigitalExpr::FourState(n)) => &n.value.raw,
        _ => return None,
    };
    match raw.to_ascii_lowercase().as_str() {
        "'0" | "0" | "1'b0" | "1'd0" | "1'h0" | "1'o0" => Some(false),
        "'1" | "1" | "1'b1" | "1'd1" | "1'h1" | "1'o1" => Some(true),
        _ => None,
    }
}

// The sampled evaluator carries one bit. Logical operators consume truth
// values, but a decimal literal can widen a bitwise operation or sign-extend
// a comparison operand (IEEE 1800-2017 11.8.2).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Bit,
    ContextSized,
    Decimal,
}

impl Shape {
    fn compare(self, rhs: Self, span: Span) -> Result<(), Error> {
        if matches!(
            (self, rhs),
            (Self::Decimal, Self::ContextSized) | (Self::ContextSized, Self::Decimal)
        ) {
            return Err(refuse(
                span,
                "use a sized one-bit literal in this sampled comparison",
            ));
        }
        Ok(())
    }
}

impl Context<'_> {
    fn shape(&self, id: DigitalSignalId) -> Shape {
        if self.signals[usize::from(id)].signed {
            Shape::ContextSized
        } else {
            Shape::Bit
        }
    }

    fn word(&self, id: &Identifier) -> Result<DigitalSignalId, Error> {
        let s = self
            .scope
            .get(id.name.as_str())
            .and_then(|id| self.signals.get(usize::from(*id)))
            .ok_or_else(|| refuse(id.span, &format!("unknown signal `{}`", id.name)))?;
        if s.kind.is_real() || s.event || s.local.is_some() {
            return Err(refuse(id.span, "expected a static integral signal"));
        }
        Ok(s.id)
    }

    fn signal(&self, id: &Identifier) -> Result<DigitalSignalId, Error> {
        let s = &self.signals[usize::from(self.word(id)?)];
        if s.width != 1 || s.sv_layout.is_some() {
            return Err(refuse(
                id.span,
                "only single-bit static integral signals are supported",
            ));
        }
        Ok(s.id)
    }

    fn sample(&self, f: &crate::ast::SystemFunction) -> Result<(DigitalSignalId, Sample), Error> {
        let Some(Expression::Identifier(id)) = f.args.first() else {
            return Err(refuse(
                f.span,
                "expected a signal argument to a sampled value function",
            ));
        };
        let sample = match (f.name.as_str(), &f.args[1..]) {
            ("$rose", []) => Sample::Rose,
            ("$fell", []) => Sample::Fell,
            ("$stable", []) => Sample::Stable,
            ("$past", []) => Sample::Past(1),
            ("$past", [Expression::Number(n)]) => {
                let ticks = n
                    .raw
                    .replace('_', "")
                    .parse::<u16>()
                    .ok()
                    .filter(|v| (1..=crate::ast::MAX_PROPERTY_DELAY).contains(v))
                    .ok_or_else(|| refuse(n.span, "$past requires a depth from 1 through 4096"))?;
                Sample::Past(ticks)
            }
            _ => {
                return Err(refuse(
                    f.span,
                    "unsupported sampled function or clock arguments",
                ));
            }
        };
        Ok((self.word(id)?, sample))
    }

    fn past_comparison(&self, expr: &Expression) -> Result<Option<(Op, bool)>, Error> {
        let (lhs, rhs, exact, negate) = match expr {
            Expression::Binary(b) if matches!(b.op, BinaryOp::Eq | BinaryOp::Ne) => (
                b.left.as_ref(),
                b.right.as_ref(),
                false,
                b.op == BinaryOp::Ne,
            ),
            Expression::Digital(DigitalExpr::CaseEquality(b)) => {
                (b.left.as_ref(), b.right.as_ref(), true, b.negate)
            }
            _ => return Ok(None),
        };
        let (now, past) = match (lhs, rhs) {
            (Expression::Identifier(i), Expression::SystemFunction(f))
            | (Expression::SystemFunction(f), Expression::Identifier(i))
                if f.name == "$past" =>
            {
                (self.word(i)?, f)
            }
            _ => return Ok(None),
        };
        let (id, Sample::Past(depth)) = self.sample(past)? else {
            return Ok(None);
        };
        if [id, now].iter().all(|&id| {
            let s = &self.signals[usize::from(id)];
            s.width == 1 && s.sv_layout.is_none()
        }) {
            return Ok(None);
        }
        Ok(Some((
            Op::Read(id, Sample::EqualPast { now, depth, exact }),
            negate,
        )))
    }

    fn logic(&self, expr: &Expression, out: &mut Vec<Op>, depth: usize) -> Result<Shape, Error> {
        if depth >= MAX_OPERATIONS || out.len() >= MAX_OPERATIONS {
            return Err(refuse(expr.span(), "expression exceeds 128 operations"));
        }
        let child = |e: &Expression, ops: &mut Vec<Op>| self.logic(e, ops, depth + 1);
        if let Some((op, negate)) = self.past_comparison(expr)? {
            out.push(op);
            if negate {
                out.push(Op::Not);
            }
            if out.len() > MAX_OPERATIONS {
                return Err(refuse(expr.span(), "expression exceeds 128 operations"));
            }
            return Ok(Shape::Bit);
        }
        let shape = match expr {
            Expression::Identifier(id) => {
                let id = self.signal(id)?;
                out.push(Op::Read(id, Sample::Current));
                self.shape(id)
            }
            Expression::SystemFunction(f) => {
                let (id, sample) = self.sample(f)?;
                if matches!(sample, Sample::Past(_)) && self.signals[usize::from(id)].width != 1 {
                    return Err(refuse(
                        f.span,
                        "a vector $past must be compared to an integral signal",
                    ));
                }
                out.push(Op::Read(id, sample));
                if matches!(sample, Sample::Past(_)) {
                    self.shape(id)
                } else {
                    Shape::Bit
                }
            }
            Expression::Unary(u) if matches!(u.op, UnaryOp::Not | UnaryOp::BitNot) => {
                let operand = child(&u.operand, out)?;
                out.push(Op::Not);
                match u.op {
                    UnaryOp::BitNot if operand == Shape::Decimal => {
                        return Err(refuse(
                            u.span,
                            "sampled bitwise negation requires a one-bit operand",
                        ));
                    }
                    UnaryOp::BitNot => Shape::ContextSized,
                    _ => Shape::Bit,
                }
            }
            Expression::Binary(b) => {
                let op = match b.op {
                    BinaryOp::And | BinaryOp::BitAnd => Op::And,
                    BinaryOp::Or | BinaryOp::BitOr => Op::Or,
                    BinaryOp::Eq | BinaryOp::Ne => Op::Equal,
                    _ => {
                        return Err(refuse(
                            b.span,
                            "unsupported operator in a sampled expression",
                        ));
                    }
                };
                let left = child(&b.left, out)?;
                let right = child(&b.right, out)?;
                out.push(op);
                if b.op == BinaryOp::Ne {
                    out.push(Op::Not)
                }
                match b.op {
                    BinaryOp::BitAnd | BinaryOp::BitOr => {
                        if left == Shape::Decimal || right == Shape::Decimal {
                            return Err(refuse(
                                b.span,
                                "sampled bitwise operators require one-bit operands",
                            ));
                        }
                        Shape::ContextSized
                    }
                    BinaryOp::Eq | BinaryOp::Ne => {
                        left.compare(right, b.span)?;
                        Shape::Bit
                    }
                    _ => Shape::Bit,
                }
            }
            Expression::Digital(DigitalExpr::CaseEquality(b)) => {
                let left = child(&b.left, out)?;
                left.compare(child(&b.right, out)?, expr.span())?;
                out.push(Op::CaseEqual);
                if b.negate {
                    out.push(Op::Not)
                }
                Shape::Bit
            }
            _ => {
                out.push(Op::Constant(bit(expr).ok_or_else(|| {
                    refuse(expr.span(), "expected a single-bit condition")
                })?));
                if matches!(expr, Expression::Number(n) if matches!(n.raw.as_str(),"0"|"1")) {
                    Shape::Decimal
                } else if matches!(expr, Expression::Digital(DigitalExpr::FourState(n)) if n.value.is_unbased_fill())
                {
                    Shape::ContextSized
                } else {
                    Shape::Bit
                }
            }
        };
        if out.len() > MAX_OPERATIONS {
            return Err(refuse(expr.span(), "expression exceeds 128 operations"));
        }
        Ok(shape)
    }

    fn failure(&self, stmt: &DigitalStatement) -> Result<PropertyFailure, Error> {
        // An unnamed wrapper with one failure report does not create a
        // scope or require a procedural activation.
        let mut action = stmt;
        while let DigitalStatement::Block(block) = action
            && block.name.is_none()
            && block.variables.is_empty()
            && block.digital_variables.is_empty()
            && let [inner] = block.statements.as_slice()
        {
            action = inner;
        }
        match action {
            DigitalStatement::Null(_) => Ok(PropertyFailure::Silent),
            DigitalStatement::SystemTask(task) if task.name == "$error" => {
                use crate::canonical_ir::digital::DigitalTimeQuery;
                use crate::canonical_ir::digital_eval::DigitalScalar;
                use crate::canonical_ir::digital_properties::PropertyArgument as Arg;
                let mut args = Vec::with_capacity(task.args.len());
                for expr in &task.args {
                    let unsupported = || {
                        refuse(
                            expr.span(),
                            "$error action requires constants or a time query",
                        )
                    };
                    if let Expression::SystemFunction(f) = expr
                        && let Some(query) = DigitalTimeQuery::from_name(&f.name)
                    {
                        if !f.args.is_empty() {
                            return Err(unsupported());
                        }
                        args.push(Arg::Time(query));
                        continue;
                    }
                    let arg = match expr {
                        Expression::StringLit(s) => Arg::Literal(s.value.clone()),
                        Expression::NullArgument(_) => Arg::Empty,
                        _ => {
                            let (value, signed) = constants::constant_value(
                                expr,
                                self.constants,
                                self.owner.time_scale,
                                None,
                                super::Context::SELF_DETERMINED,
                                None,
                            )
                            .ok_or_else(unsupported)?;
                            match value {
                                DigitalScalar::FourState(v) => Arg::Bits(v, signed),
                                DigitalScalar::Integer(v) => Arg::Bits(
                                    FourStateValue::from_integer(32, i128::from(v)),
                                    signed,
                                ),
                                DigitalScalar::Real(v) if v.is_finite() => Arg::Real(v),
                                _ => return Err(unsupported()),
                            }
                        }
                    };
                    args.push(arg);
                }
                Ok(PropertyFailure::Error(args))
            }
            DigitalStatement::BlockingAssign(assign)
                if matches!(stmt, DigitalStatement::BlockingAssign(_))
                    && assign.timing.is_none()
                    && !assign.read_modify_write =>
            {
                if let DigitalLValue::Identifier { name, span } = &assign.target
                    && let Some(value) = bit(&assign.value)
                {
                    let id = self.signal(&Identifier {
                        name: name.clone(),
                        span: *span,
                    })?;
                    let s = &self.signals[usize::from(id)];
                    if !s.procedurally_assignable || s.input_variable {
                        return Err(refuse(*span, "action needs a writable variable"));
                    }
                    return Ok(PropertyFailure::Assign(id, value));
                }
                Err(refuse(
                    assign.span,
                    "action requires a single-bit variable and a literal 0 or 1",
                ))
            }
            _ => Err(refuse(
                stmt.span(),
                "expected $error or a single blocking assignment",
            )),
        }
    }
}

pub(super) fn inputs(decl: &ConcurrentAssertion) -> impl Iterator<Item = &Expression> {
    decl.disable
        .iter()
        .chain(&decl.antecedent)
        .chain(std::iter::once(&decl.consequent))
}

/// Preserve the bit-only fast path for common one-bit checks. Wider
/// predicates share the ordinary RTL lowering and evaluator, including
/// expression widths, enum and parameter values, indices and X semantics.
fn predicate(
    expr: &Expression,
    owner: &DigitalScope,
    scope: &HashMap<&str, DigitalSignalId>,
    signals: &mut Vec<DigitalSignal>,
    constants: &ResolvedConstants,
    scalar_error: Error,
) -> Result<super::super::digital::DigitalOverrideValue, Error> {
    let mut operations = 0;
    let mut unsupported = false;
    crate::ast::visit_expression(expr, &mut |arg| {
        operations += 1;
        if let Expression::SystemFunction(f) = arg {
            unsupported |= !matches!(
                f.name.as_str(),
                "$countones"
                    | "$countbits"
                    | "$isunknown"
                    | "$onehot"
                    | "$onehot0"
                    | "$signed"
                    | "$unsigned"
                    | "$bits"
                    | "$clog2"
            );
        }
    });
    if unsupported || operations > MAX_OPERATIONS {
        return Err(scalar_error);
    }
    let arrays = HashMap::new();
    let array_names = HashSet::new();
    let analog = HashMap::new();
    let mut probes = Vec::new();
    let mut lowerer = observation_lowerer(
        signals,
        &arrays,
        scope,
        &array_names,
        constants,
        &analog,
        &mut probes,
        owner.time_scale,
        &routines::NO_ROUTINES,
    );
    if lowerer.is_real_expression(expr) {
        return Err(refuse(
            expr.span(),
            "expected an integral sampled condition",
        ));
    }
    let value = lowerer.observed_value(expr, None, false, expr.span());
    if let Some(error) = lowerer.diagnostics.into_iter().next() {
        return Err(error);
    }
    let value = value.ok_or(scalar_error)?;
    if value.evaluator.function.values.len() > MAX_OPERATIONS {
        return Err(refuse(
            expr.span(),
            "sampled expression exceeds 128 operations",
        ));
    }
    if value.dependencies.iter().any(|&id| {
        let s = &signals[usize::from(id)];
        s.kind.is_real() || s.local.is_some() || s.event
    }) || super::super::digital_event_calls::dependencies(
        &value.evaluator.function,
        value.result,
        &[],
    )
    .as_ref()
        != Ok(&value.dependencies)
    {
        return Err(refuse(
            expr.span(),
            "expected a pure expression over static integral signals",
        ));
    }
    Ok(value)
}

pub(super) fn lower(
    decl: &ConcurrentAssertion,
    owner: &DigitalScope,
    scope: &HashMap<&str, DigitalSignalId>,
    signals: &mut Vec<DigitalSignal>,
    constants: &ResolvedConstants,
) -> Result<DigitalProperty, Error> {
    let context = Context {
        scope,
        signals,
        owner,
        constants,
    };
    let clock = context.signal(&decl.clock)?;
    let mut antecedent = Vec::new();
    let mut consequent = Vec::new();
    let mut predicates = Vec::new();
    for (expr, ops) in [
        (decl.antecedent.as_ref(), &mut antecedent),
        (Some(&decl.consequent), &mut consequent),
    ] {
        if let Some(expr) = expr
            && let Err(error) = context.logic(expr, ops, 0)
        {
            ops.clear();
            ops.push(Op::Expression(predicates.len() as u8));
            predicates.push((expr, error));
        }
    }
    let mut disable = Vec::new();
    if let Some(expr) = &decl.disable {
        context.logic(expr, &mut disable, 0)?;
        if disable
            .iter()
            .any(|op| matches!(op,Op::Read(_,sample) if *sample!=Sample::Current))
        {
            return Err(refuse(
                expr.span(),
                "disable iff requires live, unsampled operands",
            ));
        }
    }
    let failure = decl
        .failure
        .as_ref()
        .map(|s| context.failure(s))
        .transpose()?
        .unwrap_or_else(|| PropertyFailure::Error(Vec::new()));
    let expressions = predicates
        .into_iter()
        .map(|(expr, error)| predicate(expr, owner, scope, signals, constants, error))
        .collect::<Result<_, _>>()?;
    Ok(DigitalProperty {
        expressions,
        assumption: decl.assumption,
        scope: owner.id,
        label: decl.label.clone(),
        clock,
        edge: match decl.edge {
            EdgeKind::Posedge => DigitalEdge::Posedge,
            EdgeKind::Negedge => DigitalEdge::Negedge,
        },
        disable,
        antecedent,
        consequent,
        window: decl.window,
        repeat: decl.repeat,
        failure,
        span: decl.span.into(),
        origin: None,
    })
}
