//! PSpice's digital output variable `D( )` on output cards.
//!
//! `D(QA)` is the value of digital node `QA` in a transient analysis, `D(*)`
//! that of every digital node, and `D(alias(*))` that of every one outside a
//! subcircuit (PSpice Reference Guide, `.PROBE`, "DC Sweep and transient
//! analysis output variables"). `D` is no function of an expression language,
//! so a deck's own `.FUNC D(x)` keeps the name.

use super::expr::{Expr, OutputExpression, ParamContext};
use super::output_symbols::{OutputOperandKind, OutputRequest};
use crate::abort_signal::AbortSignal;

/// What one `D( )` operand names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)]
pub enum DigitalOutput<'a> {
    /// `D(QA)`: one digital node.
    Node(&'a str),
    /// `D(*)`: every digital node.
    Every,
    /// `D(alias(*))`: every digital node outside a subcircuit.
    OutsideSubcircuits,
}

/// Read `operand` as a complete `D( )` operand; `None` for any other text,
/// a `D( )` whose argument is not a name among them.
#[doc(hidden)]
pub fn digital_output(operand: &str) -> Option<DigitalOutput<'_>> {
    let argument = operand
        .trim()
        .strip_prefix(['D', 'd'])?
        .trim_start()
        .strip_prefix('(')?
        .strip_suffix(')')?
        .trim();
    if argument == "*" {
        return Some(DigitalOutput::Every);
    }
    let compact = argument.split_whitespace().collect::<String>();
    if compact.eq_ignore_ascii_case("alias(*)") {
        return Some(DigitalOutput::OutsideSubcircuits);
    }
    is_event_name(argument).then_some(DigitalOutput::Node(argument))
}

/// A single node or bus can be read by an output or assertion operand.
pub(super) fn is_event_name(argument: &str) -> bool {
    !argument.is_empty()
        && !argument.contains(|character: char| {
            character.is_whitespace() || "(),'\"{}*?".contains(character)
        })
}

/// The `D(name)` spelling of a digital node.
#[doc(hidden)]
pub fn digital_output_name(node: &str) -> String {
    format!("D({node})")
}

impl OutputRequest {
    /// The digital nodes this card's operands read through `D( )`, each with
    /// the operand's position on the card, in card order, inside an expression
    /// or a function it calls as well. The wildcards name no node and are left
    /// out.
    #[doc(hidden)]
    pub fn digital_nodes(
        &self,
        params: &ParamContext,
        abort: &dyn AbortSignal,
    ) -> Vec<(usize, String)> {
        let mut nodes = Vec::new();
        if params.has_function("D") {
            return nodes;
        }
        for (operand, kind) in self.operand_kinds().iter().enumerate() {
            let OutputOperandKind::Expression { body } = kind else {
                continue;
            };
            if let Some(output) = digital_output(body) {
                if let DigitalOutput::Node(name) = output {
                    nodes.push((operand, name.to_string()));
                }
                continue;
            }
            // Most cards print voltages alone; only a call can hold a `D( )`.
            if params.function_count() == 0 && !body.contains(['D', 'd']) {
                continue;
            }
            let Ok(expression) = OutputExpression::parse(body, params, abort) else {
                continue;
            };
            expression.any_node(|node| {
                if let Expr::FnCall { name, args } = node
                    && name.eq_ignore_ascii_case("D")
                {
                    match args.as_slice() {
                        [Expr::Param(node)] => nodes.push((operand, node.clone())),
                        [Expr::Number(node)] if node.fract() == 0.0 => {
                            nodes.push((operand, format!("{node:.0}")));
                        }
                        _ => {}
                    }
                }
                false
            });
        }
        nodes
    }

    /// This card with each `D(*)` and `D(alias(*))` replaced by one
    /// `D(name)` for each node `selected` gives it, or `None` for a card
    /// that holds neither.
    #[doc(hidden)]
    pub fn with_digital_wildcards_named(
        &self,
        params: &ParamContext,
        mut selected: impl FnMut(DigitalOutput<'_>) -> Vec<String>,
    ) -> Option<Self> {
        let wildcard = |kind: &OutputOperandKind| match kind {
            OutputOperandKind::Expression { body } => match digital_output(body)? {
                DigitalOutput::Node(_) => None,
                DigitalOutput::Every => Some(DigitalOutput::Every),
                DigitalOutput::OutsideSubcircuits => Some(DigitalOutput::OutsideSubcircuits),
            },
            OutputOperandKind::Probe(_) => None,
        };
        if params.has_function("D")
            || !self
                .operand_kinds
                .iter()
                .any(|kind| wildcard(kind).is_some())
        {
            return None;
        }
        let mut named = self.clone();
        named.operands.clear();
        named.operand_kinds.clear();
        for (authored, kind) in self.operands.iter().zip(&self.operand_kinds) {
            let Some(wildcard) = wildcard(kind) else {
                named.operands.push(authored.clone());
                named.operand_kinds.push(kind.clone());
                continue;
            };
            for node in selected(wildcard) {
                let body = digital_output_name(&node);
                named.operands.push(body.clone());
                named
                    .operand_kinds
                    .push(OutputOperandKind::Expression { body });
            }
        }
        Some(named)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_digital_operand_is_one_node_or_one_of_the_two_wildcards() {
        assert_eq!(digital_output("D(QA)"), Some(DigitalOutput::Node("QA")));
        assert_eq!(
            digital_output("d ( X1.q )"),
            Some(DigitalOutput::Node("X1.q"))
        );
        assert_eq!(
            digital_output("D($D_HI)"),
            Some(DigitalOutput::Node("$D_HI"))
        );
        assert_eq!(digital_output("D(*)"), Some(DigitalOutput::Every));
        assert_eq!(
            digital_output("D(Alias( * ))"),
            Some(DigitalOutput::OutsideSubcircuits)
        );
        for other in ["D()", "D(V(out))", "D(a,b)", "D(q)*2", "DB(q)", "V(q)", "D"] {
            assert_eq!(digital_output(other), None, "{other}");
        }
    }
}
