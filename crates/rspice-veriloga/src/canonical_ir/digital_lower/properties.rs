//! Map bounded concurrent assertions into their declaring instance. The
//! observer accepts only pure expressions over static single-bit signals.
use super::*;
use crate::ast::{ConcurrentAssertion, DigitalExpr, Identifier};
use crate::canonical_ir::digital_properties::{
    DigitalProperty, MAX_OPERATIONS, PropertyFailure, PropertyOp as Op, Sample,
};

type Error = DigitalLoweringDiagnostic;
struct Context<'a> {
    scope: &'a HashMap<&'a str, DigitalSignalId>,
    signals: &'a [DigitalSignal],
}

fn refuse(span: Span, reason: &str) -> Error {
    Error::refusal(format!("concurrent assertion: {reason}"), span.into())
}

fn bit(expr: &Expression) -> Option<bool> {
    let Expression::Number(n) = expr else {
        return None;
    };
    match n.raw.to_ascii_lowercase().as_str() {
        "0" | "1'b0" | "1'd0" | "1'h0" | "1'o0" => Some(false),
        "1" | "1'b1" | "1'd1" | "1'h1" | "1'o1" => Some(true),
        _ => None,
    }
}

impl Context<'_> {
    fn signal(&self, id: &Identifier) -> Result<DigitalSignalId, Error> {
        let s = self
            .scope
            .get(id.name.as_str())
            .and_then(|id| self.signals.get(usize::from(*id)))
            .ok_or_else(|| refuse(id.span, &format!("unknown signal `{}`", id.name)))?;
        if s.width != 1 || s.kind.is_real() || s.event || s.sv_layout.is_some() || s.local.is_some()
        {
            return Err(refuse(
                id.span,
                "only single-bit static integral signals are supported",
            ));
        }
        Ok(s.id)
    }

    fn logic(&self, expr: &Expression, out: &mut Vec<Op>, depth: usize) -> Result<(), Error> {
        if depth >= MAX_OPERATIONS || out.len() >= MAX_OPERATIONS {
            return Err(refuse(expr.span(), "expression exceeds 128 operations"));
        }
        let child = |e: &Expression, ops: &mut Vec<Op>| self.logic(e, ops, depth + 1);
        match expr {
            Expression::Identifier(id) => out.push(Op::Read(self.signal(id)?, Sample::Current)),
            Expression::SystemFunction(f) => {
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
                            .ok_or_else(|| {
                                refuse(n.span, "$past requires a depth from 1 through 4096")
                            })?;
                        Sample::Past(ticks)
                    }
                    _ => {
                        return Err(refuse(
                            f.span,
                            "unsupported sampled function or clock arguments",
                        ));
                    }
                };
                out.push(Op::Read(self.signal(id)?, sample));
            }
            Expression::Unary(u) if matches!(u.op, UnaryOp::Not | UnaryOp::BitNot) => {
                child(&u.operand, out)?;
                out.push(Op::Not);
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
                child(&b.left, out)?;
                child(&b.right, out)?;
                out.push(op);
                if b.op == BinaryOp::Ne {
                    out.push(Op::Not)
                }
            }
            Expression::Digital(DigitalExpr::CaseEquality(b)) => {
                child(&b.left, out)?;
                child(&b.right, out)?;
                out.push(Op::CaseEqual);
                if b.negate {
                    out.push(Op::Not)
                }
            }
            _ => out.push(Op::Constant(bit(expr).ok_or_else(|| {
                refuse(expr.span(), "expected a single-bit condition")
            })?)),
        }
        if out.len() > MAX_OPERATIONS {
            return Err(refuse(expr.span(), "expression exceeds 128 operations"));
        }
        Ok(())
    }

    fn disable(&self, expr: &Expression) -> Result<(DigitalSignalId, bool), Error> {
        match expr {
            Expression::Identifier(id) => Ok((self.signal(id)?, true)),
            Expression::Unary(u) if matches!(u.op, UnaryOp::Not | UnaryOp::BitNot) => {
                if let Expression::Identifier(id) = &*u.operand {
                    return Ok((self.signal(id)?, false));
                }
                Err(refuse(
                    expr.span(),
                    "disable iff requires a signal or its inverse",
                ))
            }
            _ => Err(refuse(
                expr.span(),
                "disable iff requires a signal or its inverse",
            )),
        }
    }

    fn failure(&self, stmt: &DigitalStatement) -> Result<PropertyFailure, Error> {
        match stmt {
            DigitalStatement::Null(_) => Ok(PropertyFailure::Silent),
            DigitalStatement::SystemTask(task) if task.name == "$error" => {
                let text = match task.args.as_slice() {
                    [] => "".into(),
                    [Expression::StringLit(lit)] if !lit.value.contains('%') => lit.value.clone(),
                    _ => {
                        return Err(refuse(
                            task.span,
                            "$error requires a plain message without format specifiers",
                        ));
                    }
                };
                Ok(PropertyFailure::Error(text))
            }
            DigitalStatement::BlockingAssign(assign)
                if assign.timing.is_none() && !assign.read_modify_write =>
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

pub(super) fn lower(
    decl: &ConcurrentAssertion,
    owner: DigitalScopeId,
    scope: &HashMap<&str, DigitalSignalId>,
    signals: &[DigitalSignal],
) -> Result<DigitalProperty, Error> {
    let context = Context { scope, signals };
    let clock = context.signal(&decl.clock)?;
    let mut antecedent = Vec::new();
    if let Some(expr) = &decl.antecedent {
        context.logic(expr, &mut antecedent, 0)?
    }
    let mut consequent = Vec::new();
    context.logic(&decl.consequent, &mut consequent, 0)?;
    let disable = decl
        .disable
        .as_ref()
        .map(|expr| context.disable(expr))
        .transpose()?;
    let failure = decl
        .failure
        .as_ref()
        .map(|s| context.failure(s))
        .transpose()?
        .unwrap_or_else(|| PropertyFailure::Error("".into()));
    Ok(DigitalProperty {
        scope: owner,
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
        failure,
        span: decl.span.into(),
        origin: None,
    })
}
