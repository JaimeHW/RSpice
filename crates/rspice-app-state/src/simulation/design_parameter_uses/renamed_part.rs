//! A part whose fields read a variable by another name.

use rspice_simulation_contract::variable_uses::renamed_in_expression;

use super::*;

/// `component` with every field that reads the variable `from` reading `to`,
/// or `None` where none does. Only what counts as a use of the name changes.
#[must_use]
pub fn renamed_part(component: &Component, from: &str, to: &str) -> Option<Component> {
    let mut renamed = component.clone();
    if let Some(value) = renamed_text(&component.value, reads_a_number(component), from, to) {
        renamed.value = value;
    }
    // From the last one on, so that the places of the ones before it hold.
    let entries = parameter_entries(&component.params)
        .map_while(Result::ok)
        .collect::<Vec<_>>();
    for entry in entries.into_iter().rev() {
        let Some(text) = entry.value else {
            continue;
        };
        let reads = names_in_parameter(component, entry.key, text)
            .iter()
            .any(|name| name.eq_ignore_ascii_case(from));
        if reads
            && let Some(value) = renamed_text(
                text,
                reads_a_whole_parameter(component, entry.key),
                from,
                to,
            )
        {
            let start = place_in(&component.params, text);
            renamed
                .params
                .replace_range(start..start + text.len(), &value);
        }
    }
    (renamed != *component).then_some(renamed)
}

/// `text` with the name changed in each of its expressions, found as
/// [`names_in`] finds them, or `None` where none reads it.
fn renamed_text(text: &str, whole: bool, from: &str, to: &str) -> Option<String> {
    let delimited = delimited_expressions(text);
    if delimited.is_empty() {
        return whole
            .then(|| renamed_in_expression(text, from, to))
            .flatten();
    }
    let mut renamed = None;
    for expression in delimited.into_iter().rev() {
        if let Some(after) = renamed_in_expression(expression, from, to) {
            let start = place_in(text, expression);
            renamed
                .get_or_insert_with(|| text.to_owned())
                .replace_range(start..start + expression.len(), &after);
        }
    }
    renamed
}

/// Where `part`, a slice of `whole`, starts in it.
fn place_in(whole: &str, part: &str) -> usize {
    part.as_ptr().addr() - whole.as_ptr().addr()
}
