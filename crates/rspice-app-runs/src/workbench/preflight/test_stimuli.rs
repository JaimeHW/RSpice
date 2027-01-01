//! What the pre-run check says of the stimuli the test chooses.
//!
//! A choice in force is a fact the reader should see before a run, not a
//! problem: the test drives a source otherwise than the drawing shows, and
//! one sentence of the check's summary lists every such source. A choice
//! that cannot be in force stops the run, in a sentence naming the test,
//! the source and the stimulus.

use rspice_design::stimulus_library::test_choice::SourceDrive;

use crate::state::{PreflightIssue, PreflightRemediation};
use rspice_app_state::workbench::app_state::model::Model;

/// The check a choice that cannot be in force is reported under.
const CHECK: &str = "Stimuli";

/// The open test's choices that stop its run.
pub(super) fn stimulus_findings(model: &Model) -> Vec<PreflightIssue> {
    let stimuli = model.test_stimuli();
    let choices = stimuli.choices();
    if choices.is_empty() {
        return Vec::new();
    }
    let test = model.sim_setup.active_plan_name().as_str().to_owned();
    let testbench = model.plan_root_reference();
    let drawn = model.workspace.schematic_of_root(
        &testbench,
        &model.workspace.content.active_view,
        &model.schematic,
    );
    let mut blockers = Vec::new();
    for choice in choices {
        let source = drawn.as_ref().and_then(|drawn| {
            drawn
                .design
                .document()
                .components
                .iter()
                .find(|placed| placed.id == choice.source.component)
        });
        let drive = source.map(|source| (source, stimuli.drive_of(Some(&testbench), source)));
        let blocked = |observed: String, required: String| PreflightIssue {
            check: CHECK.to_owned(),
            headline: None,
            observed,
            required: Some(required),
            remediation: PreflightRemediation::TestStimuli,
        };
        match drive {
            // Its way out is one press: following the finding drops the
            // choice, which the test's Undo gives back.
            None | Some((_, SourceDrive::Drawn(_))) => blockers.push(PreflightIssue {
                check: CHECK.to_owned(),
                headline: None,
                observed: format!(
                    "Test '{test}' drives {} with {}, but {} is not drawn on {}.",
                    choice.source_name, choice.stimulus_name, choice.source_name, testbench.cell
                ),
                required: Some(format!(
                    "Drop the test's choice for {}, so it drives no source with {}",
                    choice.source_name, choice.stimulus_name
                )),
                remediation: PreflightRemediation::DropTestStimulus {
                    source: choice.source.clone(),
                },
            }),
            Some((source, SourceDrive::ChosenMissing(_))) => blockers.push(blocked(
                format!(
                    "Test '{test}' drives {} with stimulus '{}', which the project no longer has.",
                    source.name, choice.stimulus_name
                ),
                format!(
                    "Choose another stimulus for {} on the Stimuli page, or drive it as drawn",
                    source.name
                ),
            )),
            Some((source, SourceDrive::ChosenOtherQuantity(stimulus))) => {
                let quantity =
                    rspice_design::stimulus_library::definition::StimulusKind::of(source.kind)
                        .map_or("voltage", |kind| kind.word());
                blockers.push(blocked(
                    format!(
                        "Test '{test}' drives {}, a {quantity} source, with '{}', a {} stimulus.",
                        source.name,
                        stimulus.name(),
                        stimulus.kind().word()
                    ),
                    format!(
                        "Choose a {quantity} stimulus for {} on the Stimuli page",
                        source.name
                    ),
                ));
            }
            Some((_, SourceDrive::Chosen(_))) => {}
        }
    }
    blockers
}

/// The sentence the check's summary gives the sources the open test drives
/// with stimuli of its own choosing, or `None` when it chooses none that are
/// in force: `Test 'Default test' drives VIN with stimulus 'vin_tone'
/// instead of the drawn source.` A fact, not a problem.
pub(super) fn stimulus_facts(model: &Model) -> Option<String> {
    let stimuli = model.test_stimuli();
    if stimuli.choices().is_empty() {
        return None;
    }
    let testbench = model.plan_root_reference();
    let drawn = model.workspace.schematic_of_root(
        &testbench,
        &model.workspace.content.active_view,
        &model.schematic,
    )?;
    let driven = drawn
        .design
        .document()
        .components
        .iter()
        .filter_map(|source| match stimuli.drive_of(Some(&testbench), source) {
            SourceDrive::Chosen(stimulus) => Some(format!(
                "{} with stimulus '{}'",
                source.name,
                stimulus.name()
            )),
            _ => None,
        })
        .collect::<Vec<_>>();
    let sources = if driven.len() == 1 {
        "source"
    } else {
        "sources"
    };
    (!driven.is_empty()).then(|| {
        format!(
            "Test '{}' drives {} instead of the drawn {sources}.",
            model.sim_setup.active_plan_name().as_str(),
            in_words(&driven)
        )
    })
}

/// `items` as a sentence lists them: "a", "a and b", "a, b and c".
pub(super) fn in_words(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [only] => only.clone(),
        [head @ .., last] => format!("{} and {last}", head.join(", ")),
    }
}
