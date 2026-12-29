//! Shared iterative traversal of expression syntax.
use super::*;

impl DigitalLValue {
    /// Visit the expressions that select parts of an assignment target,
    /// including fixed bounds and widths under nested concatenations.
    pub(crate) fn visit_selectors(&self, visit: &mut impl FnMut(&Expression)) {
        match self {
            Self::Identifier { .. } => {}
            Self::BitSelect { index, .. } => visit(index),
            Self::ArraySelect(select) => {
                for child in select.children() {
                    visit(child);
                }
            }
            Self::PartSelect { msb, lsb, .. } => {
                visit(msb);
                visit(lsb);
            }
            Self::IndexedPartSelect(select) => {
                for child in select.children() {
                    visit(child);
                }
            }
            Self::Concat { elements, .. } => {
                for element in elements {
                    element.visit_selectors(visit);
                }
            }
        }
    }
}

pub(crate) fn visit_expression<'a>(
    expression: &'a Expression,
    visit: &mut impl FnMut(&'a Expression),
) {
    visit_expression_while(expression, &mut |expr| {
        visit(expr);
        true
    });
}

/// As for `visit_expression`, but returning false prunes that node's children.
pub(crate) fn visit_expression_while<'a>(
    expression: &'a Expression,
    visit: &mut impl FnMut(&'a Expression) -> bool,
) {
    enum Pending<'a> {
        Expression(&'a Expression),
        Element(&'a ArrayLiteralElement),
    }
    let below = Pending::Expression;
    let mut pending = vec![Pending::Expression(expression)];
    while let Some(next) = pending.pop() {
        let expression = match next {
            Pending::Expression(expression) => expression,
            Pending::Element(ArrayLiteralElement::Value(expression)) => expression,
            Pending::Element(ArrayLiteralElement::Replication(replication)) => {
                pending.extend(replication.elements.iter().map(Pending::Element));
                &replication.count
            }
        };
        if !visit(expression) {
            continue;
        }
        let child = below;
        match expression {
            Expression::Binary(expr) => {
                pending.push(below(&expr.left));
                pending.push(below(&expr.right));
            }
            Expression::Unary(expr) => pending.push(below(&expr.operand)),
            Expression::Conditional(expr) => {
                pending.push(below(&expr.condition));
                pending.push(below(&expr.then_expr));
                pending.push(below(&expr.else_expr));
            }
            Expression::Call(expr) => pending.extend(expr.args.iter().map(child)),
            Expression::SystemFunction(expr) => pending.extend(expr.args.iter().map(child)),
            Expression::ArrayAccess(expr) => pending.extend(expr.children().map(child)),
            Expression::ArrayLiteral(expr) => {
                pending.extend(expr.elements.iter().map(Pending::Element))
            }
            Expression::AnalogOperator(AnalogOperator::Limit {
                proposed,
                candidate,
                type_metadata,
                ..
            }) => {
                pending.push(below(proposed));
                pending.push(below(candidate));
                if let Some(value) = type_metadata {
                    pending.push(below(value));
                }
            }
            Expression::NoiseSource(NoiseSource::White { power, .. }) => pending.push(below(power)),
            Expression::NoiseSource(NoiseSource::Flicker {
                power, exponent, ..
            }) => {
                pending.push(below(power));
                pending.push(below(exponent));
            }
            Expression::NoiseSource(NoiseSource::Table { data, .. }) => {
                pending.extend(data.iter().map(child))
            }
            Expression::Digital(expr) => pending.extend(expr.children().into_iter().map(child)),
            Expression::BranchAccess(BranchAccess::Nodes {
                pos_indices,
                neg_indices,
                ..
            }) => {
                pending.extend(pos_indices.iter().chain(neg_indices).map(child));
            }
            Expression::BranchAccess(BranchAccess::Branch { index, .. }) => {
                pending.extend(index.iter().map(|value| below(value)));
            }
            Expression::Number(_)
            | Expression::StringLit(_)
            | Expression::Identifier(_)
            | Expression::NullArgument(_)
            | Expression::AnalogOperator(AnalogOperator::LimiterArgument { .. }) => {}
        }
    }
}
