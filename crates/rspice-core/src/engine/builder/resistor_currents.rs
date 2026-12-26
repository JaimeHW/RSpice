//! LTspice and QSPICE read a resistor's current, `I(R1)`, in behavioral,
//! switch-control and state-machine expressions. A resistor read that way is
//! built in branch form, so its current is a solution variable the expression
//! binds to. Xyce has no such lead current, and its dialect keeps refusing it.

use super::*;

/// Every current read by a solution-dependent expression, before any
/// terminal is split or expression references are bound to matrix rows.
pub(super) fn current_reads(
    elements: &mut [Element],
    profile: crate::netlist::SpiceInputProfile,
) -> HashSet<String> {
    // LTspice reads an S switch backwards in expressions. Apply that
    // source convention here, leaving the physical branch, saved current
    // and power orientation independent of whether a reader exists.
    let reversed = if profile == crate::netlist::SpiceInputProfile::Ltspice {
        elements
            .iter()
            .filter(|element| matches!(element.kind, ElementKind::VSwitch { .. }))
            .map(|element| element.name.to_ascii_uppercase())
            .collect()
    } else {
        HashSet::new()
    };
    let mut operands = HashSet::new();
    let mut read = |text: &mut String| current_operands(text, &mut operands, &reversed);
    for element in elements {
        match &mut element.kind {
            ElementKind::Resistor {
                value_expr: Some(expression),
                ..
            }
            | ElementKind::Capacitor {
                value_expr: Some(expression),
                ..
            }
            | ElementKind::BehavioralCurrent { expression, .. }
            | ElementKind::BehavioralVoltage { expression, .. }
            | ElementKind::GenericSwitch {
                control_expression: expression,
                ..
            } => read(expression),
            // A flattened special function keeps only its noise densities here.
            ElementKind::SpecialFunction {
                deferred_params, ..
            } => {
                for (_, expression) in deferred_params {
                    read(expression);
                }
            }
            ElementKind::StateMachine(machine) => {
                for text in machine
                    .rules
                    .iter_mut()
                    .map(|rule| &mut rule.condition)
                    .chain(machine.outputs.iter_mut())
                {
                    read(text);
                }
            }
            _ => {}
        }
    }
    operands
}

/// Adds the upper-case name of every single-operand `I(name)` in `text`.
fn current_operands(text: &mut String, operands: &mut HashSet<String>, reversed: &HashSet<String>) {
    let continues_name =
        |c: char| c.is_alphanumeric() || matches!(c, '_' | '.' | '#' | ':' | '$' | '§');
    let mut previous = None;
    let mut translated = String::new();
    let mut copied = 0;
    for (index, c) in text.char_indices() {
        if c.eq_ignore_ascii_case(&'I') && !previous.is_some_and(continues_name) {
            let rest = text[index + 1..].trim_start();
            if let Some(inside) = rest.strip_prefix('(')
                && let Some(end) = inside.find(')')
            {
                let name = inside[..end].trim();
                if !name.is_empty() && !name.contains([',', '(']) {
                    let name = name.to_ascii_uppercase();
                    if !reversed.is_empty() && reversed.contains(&name) {
                        let after = text.len() - inside.len() + end + 1;
                        translated.push_str(&text[copied..index]);
                        translated.push_str("(-");
                        translated.push_str(&text[index..after]);
                        translated.push(')');
                        copied = after;
                    }
                    operands.insert(name);
                }
            }
        }
        previous = Some(c);
    }
    if copied != 0 {
        translated.push_str(&text[copied..]);
        *text = translated;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_operand_current_reads_are_found_outside_longer_names() {
        let mut operands = HashSet::new();
        current_operands(
            &mut "I(r1)*1k + i( X1.RA ) - maxi(R2) + I(a,b) + ii(R3)".to_owned(),
            &mut operands,
            &HashSet::new(),
        );
        let mut found = operands.into_iter().collect::<Vec<_>>();
        found.sort();
        assert_eq!(found, ["R1", "X1.RA"]);
    }
}
