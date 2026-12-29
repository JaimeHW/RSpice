//! Static expression domains for array query selectors and shift counts.
//! Resolve only on demand, independently of process and constant evaluation.
use super::*;

pub(super) fn two_state_object(lowerer: &ProcessLowerer<'_>, name: &str) -> bool {
    if lowerer.lookup_local(name).is_none() {
        if let Some(layout) = lowerer.constants.layouts.get(name) {
            return layout.two_state;
        }
        if let Some((_, ty)) = lowerer.constants.bits.get(name) {
            return ty.two_state;
        }
    }
    lowerer.two_state_name(name)
}

// Only the domain of an unevaluated selector or shift count matters.
// Check the type, never its current value (including a known 4-state
// constant). Do not traverse the indices of a read or arguments of a call.
pub(super) fn two_state_control(
    lowerer: &ProcessLowerer<'_>,
    shapes: &Shapes,
    control: &Expression,
) -> bool {
    use crate::ast::IntegralCastTarget as Cast;

    let named = |name: &str| two_state_object(lowerer, name);
    let mut current = Some(control);
    let mut pending = Vec::new();
    while let Some(expr) = current.take().or_else(|| pending.pop()) {
        if shapes.get(expr).real {
            continue;
        }
        let known = match expr {
            Expression::Number(_) | Expression::StringLit(_) => true,
            Expression::Identifier(id) => named(&id.name),
            Expression::ArrayAccess(a) => named(&a.array),
            Expression::Call(call) => lowerer
                .user_function(call)
                .and_then(|sig| sig.result)
                .is_some_and(|ty| ty.two_state),
            Expression::SystemFunction(call) => match call.name.as_str() {
                "$signed" | "$unsigned" => {
                    current = call.args.first();
                    continue;
                }
                "$realtobits" | "$shortrealtobits" => true,
                name => crate::canonical_ir::digital_value::BitQuery::from_name(name).is_some(),
            },
            Expression::Digital(DigitalExpr::FourState(lit)) => !lit.value.has_unknown_bits(),
            Expression::Digital(DigitalExpr::PartSelect(s)) => named(&s.name),
            Expression::Digital(DigitalExpr::ArraySelect(s)) => named(&s.name),
            Expression::Digital(DigitalExpr::IndexedPartSelect(s)) => {
                s.member.as_ref().is_some_and(|m| m.coerce) || named(&s.name)
            }
            Expression::Digital(DigitalExpr::IntegralCast(cast)) => match &cast.target {
                Cast::Integral(ty) => ty.is_two_state(),
                Cast::TwoStateElement | Cast::RealMember => true,
                Cast::RecordField { two_state, .. } => *two_state,
                Cast::Time | Cast::Integer => false,
                Cast::Signing(_) | Cast::SignedMember | Cast::Width(_) => {
                    if let Cast::Width(ty) = &cast.target
                        && let Some((layout, _)) = named_cast_layout(lowerer, ty)
                    {
                        layout.two_state
                    } else {
                        current = Some(&cast.operand);
                        continue;
                    }
                }
            },
            Expression::Digital(DigitalExpr::CaseEquality(_)) => true,
            Expression::Digital(DigitalExpr::WildcardEquality(eq)) => {
                current = Some(&eq.left);
                continue;
            }
            Expression::Binary(op) => {
                if matches!(op.op, BinaryOp::Div | BinaryOp::Mod | BinaryOp::Pow) {
                    return false;
                }
                current = Some(&op.left);
                pending.push(op.right.as_ref());
                continue;
            }
            Expression::Unary(op) => {
                current = Some(&op.operand);
                continue;
            }
            Expression::Conditional(cond) => {
                current = Some(&cond.condition);
                pending.push(cond.then_expr.as_ref());
                pending.push(cond.else_expr.as_ref());
                continue;
            }
            Expression::Digital(DigitalExpr::EnumStep(step)) => {
                current = Some(&step.current);
                continue;
            }
            Expression::ArrayLiteral(_)
            | Expression::Digital(
                DigitalExpr::Xnor(_)
                | DigitalExpr::ArithmeticShiftRight(_)
                | DigitalExpr::Reduction(_),
            ) => {
                pending.extend(expressions::children(expr));
                continue;
            }
            _ => false,
        };
        if !known {
            return false;
        }
    }
    true
}
