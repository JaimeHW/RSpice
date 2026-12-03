//! An expression another workspace sends to the open test as an output:
//! Results' Add measurement, the calculator, a trace's menu, and the
//! Simulate dock's measurement form.

use crate::state::{SavedOutput, SavedOutputCompatibility, SimulationPage};
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::{SimulateFeature, record_plan_refusal};
use crate::workbench::state::Workspace;

use super::drafts;
use super::workflows::commit_plan_change;

/// The longest name a test gives an output, in bytes.
const NAME_LIMIT: usize = 256;

/// Add `expression` to the open test's outputs, named by what it reads
/// ([`default_name`]), as one step of Undo, and select its row on the Outputs page; or select the
/// output that already reads it and say so. The status bar names the test
/// either way, and says what a new output reads on the run the Outputs page
/// shows.
pub(crate) fn add_to_outputs(cx: &mut Cx<'_, SimulateFeature>, expression: &str) {
    let expression = expression.trim();
    if expression.is_empty() {
        return;
    }
    let Ok(plan_id) = cx
        .model
        .sim_setup
        .stable_analysis_plan()
        .map(|plan| plan.id())
    else {
        record_plan_refusal(cx, "Add an analysis first: outputs belong to its test.");
        return;
    };
    let test = cx.model.sim_setup.active_plan_name().as_str().to_owned();
    let outputs = cx
        .model
        .workspace
        .content
        .plan_data(plan_id)
        .map_or(&[][..], |payload| payload.saved_outputs.as_slice());
    if let Some(present) = outputs
        .iter()
        .find(|output| same_expression(&output.source_expression, expression))
    {
        let name = present.name.clone();
        show_row(cx, name);
        cx.wb
            .prompt(format!("{expression} is already an output of {test}."));
        return;
    }
    let taken = |candidate: &str| {
        outputs
            .iter()
            .any(|output| output.name.eq_ignore_ascii_case(candidate))
    };
    let name = default_name(expression, taken);
    let output = match SavedOutput::new(
        name.clone(),
        expression.to_owned(),
        SavedOutputCompatibility::AllCompatibleAnalyses,
    ) {
        Ok(output) => output,
        Err(reason) => {
            record_plan_refusal(cx, sentence(&reason));
            return;
        }
    };
    let detail = format!("Added output {name}.");
    // The step of Undo is named for the page that lists the output, from
    // whatever page or workspace it was taken.
    let page = std::mem::replace(&mut cx.state.simulation_page, SimulationPage::Outputs);
    let added = commit_plan_change(cx, plan_id, &detail, move |workspace, plan_id| {
        workspace
            .content
            .add_saved_output(plan_id, output)
            .map_err(|error| sentence(&error.to_string()))
    });
    cx.state.simulation_page = page;
    if !added {
        return;
    }
    let model = &mut *cx.model;
    model
        .simulation
        .refresh_verification(&model.sim_setup, &model.workspace.content);
    show_row(cx, name.clone());
    // Outside Simulate the status bar is where the reader learns what it
    // reads, in the Outputs page's own words.
    let model = &*cx.model;
    let reading = model
        .workspace
        .content
        .plan_data(plan_id)
        .and_then(|payload| {
            payload
                .saved_outputs
                .iter()
                .find(|output| output.name == name)
        })
        .and_then(|output| super::page_outputs::reading_sentence(model, output, &test));
    cx.wb.prompt(match reading {
        Some(reading) => format!("Added {name} to the outputs of {test}. {reading}"),
        None => format!("Added {name} to the outputs of {test}."),
    });
}

/// Select output `name` on the Outputs page, and bring the page in front
/// where Simulate is: a route taken over Simulate shows the row it wrote.
fn show_row(cx: &mut Cx<'_, SimulateFeature>, name: String) {
    cx.state.selected_saved_output = Some(name);
    if cx.wb.workspace == Workspace::Simulate && drafts::commit_open_drafts(cx).is_ok() {
        cx.state.simulation_page = SimulationPage::Outputs;
    }
}

/// The name a new output reading `expression` takes: a call's function name
/// (`phaseMargin`, `max`, `bandwidth`), a bare signal as it is written
/// (`V(vdd)`), and `expr` for anything else, never the whole expression;
/// with `_2`, `_3` after it where `taken` says the test has it already.
fn default_name(expression: &str, taken: impl Fn(&str) -> bool) -> String {
    let base = match call(expression) {
        Some(function) if is_signal(function) => clipped(expression, NAME_LIMIT),
        Some(function) => function,
        None => "expr",
    };
    if !taken(base) {
        return base.to_owned();
    }
    // Room for the `_12` that tells it apart.
    let stem = clipped(base, NAME_LIMIT - 12);
    (2_u32..)
        .map(|count| format!("{stem}_{count}"))
        .find(|candidate| !taken(candidate))
        .unwrap_or_else(|| stem.to_owned())
}

/// The function `expression` is one call of, `name(...)` with nothing after
/// the parenthesis that closes it; `None` for anything else.
fn call(expression: &str) -> Option<&str> {
    let open = expression.find('(')?;
    let name = expression[..open].trim_end();
    let mut characters = name.chars();
    if !characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        || !characters.all(|character| character.is_ascii_alphanumeric() || character == '_')
    {
        return None;
    }
    let mut depth = 0_usize;
    let mut quoted = false;
    for (index, character) in expression[open..].char_indices() {
        match character {
            '"' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return (open + index + 1 == expression.len()).then_some(name);
                }
            }
            _ => {}
        }
    }
    None
}

/// Whether `function` reads a signal, as `V(out)` and `I(V1)` do.
fn is_signal(function: &str) -> bool {
    function.eq_ignore_ascii_case("v") || function.eq_ignore_ascii_case("i")
}

/// Whether two expressions read the same: letter case and spaces outside
/// quotes aside, as `V(OUT)` and `v(out)` name one signal.
fn same_expression(left: &str, right: &str) -> bool {
    fn key(expression: &str) -> String {
        let mut quoted = false;
        expression
            .chars()
            .filter(|character| {
                if *character == '"' {
                    quoted = !quoted;
                }
                quoted || !character.is_whitespace()
            })
            .flat_map(char::to_lowercase)
            .collect()
    }
    key(left) == key(right)
}

/// `text` cut at a character boundary to at most `limit` bytes.
fn clipped(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let mut end = limit;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// `message` as a sentence: a capital first letter and a full stop.
fn sentence(message: &str) -> String {
    let message = message.trim().trim_end_matches('.');
    let mut characters = message.chars();
    let Some(first) = characters.next() else {
        return String::new();
    };
    format!("{}{}.", first.to_uppercase(), characters.as_str())
}

#[cfg(test)]
mod tests {
    use super::{clipped, default_name, same_expression};

    #[test]
    fn expressions_compare_without_case_or_spaces_outside_quotes() {
        assert!(same_expression(
            "phaseMargin(V(out), V(in))",
            "phasemargin(v(out),v(in))"
        ));
        assert!(!same_expression(
            "cross(V(out), \"a b\")",
            "cross(V(out), \"ab\")"
        ));
        assert!(!same_expression("V(out)", "V(out2)"));
    }

    #[test]
    fn a_new_output_is_named_by_its_function_or_its_signal() {
        let none = |_: &str| false;
        assert_eq!(
            default_name("phaseMargin(100*V(out)/V(in))", none),
            "phaseMargin"
        );
        assert_eq!(default_name("max(db(V(out)/V(in)))", none), "max");
        assert_eq!(default_name("V(vdd)", none), "V(vdd)");
        assert_eq!(default_name("i(V1)", none), "i(V1)");
        assert_eq!(default_name("V(out)-V(in)", none), "expr");
        assert_eq!(default_name("bandwidth(V(out))*2", none), "expr");
        assert_eq!(default_name("cross(V(out), \")\")", none), "cross");
        let taken = |name: &str| {
            ["Bandwidth", "bandwidth_2"]
                .iter()
                .any(|held| held.eq_ignore_ascii_case(name))
        };
        assert_eq!(
            default_name("bandwidth(V(out)/V(in))", taken),
            "bandwidth_3"
        );
    }

    #[test]
    fn a_long_expression_names_its_output_within_the_limit() {
        let long = "é".repeat(200);
        let name = clipped(&long, 256);
        assert!(name.len() <= 256);
        assert!(long.starts_with(name));
    }
}
