//! An expression another workspace sends to the open test as an output:
//! Results' Add measurement, the calculator, a trace's menu, and the
//! Simulate dock's measurement form.

use crate::state::{SavedOutput, SavedOutputCompatibility, SimulationPage};
use crate::workbench::framework::feature::Cx;
use crate::workbench::simulate::{SimulateFeature, record_plan_refusal};
use crate::workbench::state::Workspace;

use super::drafts;
use super::workflows::{commit_plan_change, unique_copy_name};

/// The longest name a test gives an output, in bytes.
const NAME_LIMIT: usize = 256;

/// Add `expression` to the open test's outputs, named by the expression, as
/// one step of Undo, and select its row on the Outputs page; or select the
/// output that already reads it and say so. The status bar names the test
/// either way.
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
    let base = clipped(expression, NAME_LIMIT);
    let name = if taken(base) {
        // Room for the `_copy_12` that tells it apart.
        unique_copy_name(clipped(base, NAME_LIMIT - 12), taken)
    } else {
        base.to_owned()
    };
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
    cx.wb
        .prompt(format!("Added {name} to the outputs of {test}."));
}

/// Select output `name` on the Outputs page, and bring the page in front
/// where Simulate is: a route taken over Simulate shows the row it wrote.
fn show_row(cx: &mut Cx<'_, SimulateFeature>, name: String) {
    cx.state.selected_saved_output = Some(name);
    if cx.wb.workspace == Workspace::Simulate && drafts::commit_open_drafts(cx).is_ok() {
        cx.state.simulation_page = SimulationPage::Outputs;
    }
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
    use super::{clipped, same_expression};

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
    fn a_long_expression_names_its_output_within_the_limit() {
        let long = "é".repeat(200);
        let name = clipped(&long, 256);
        assert!(name.len() <= 256);
        assert!(long.starts_with(name));
    }
}
