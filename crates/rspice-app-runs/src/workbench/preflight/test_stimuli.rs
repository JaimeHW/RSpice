//! What the pre-run check says of the stimuli the test chooses.
//!
//! A choice in force is a fact the reader should see before a run: the
//! test drives a source otherwise than the drawing shows, and one note lists
//! every such source. A choice that cannot be in force stops the run, in a
//! sentence naming the test, the source and the stimulus.

use rspice_design::stimulus_library::test_choice::SourceDrive;

use crate::state::{PreflightAdvisory, PreflightIssue, PreflightRemediation};
use rspice_app_state::workbench::app_state::model::Model;

/// The check a choice that cannot be in force is reported under.
const CHECK: &str = "Stimuli";

/// The open test's choices that stop its run, and the one note listing the
/// sources it drives otherwise than drawn.
pub(super) fn stimulus_findings(model: &Model) -> (Vec<PreflightIssue>, Vec<PreflightAdvisory>) {
    let stimuli = model.test_stimuli();
    let choices = stimuli.choices();
    if choices.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let test = model.sim_setup.active_plan_name().as_str().to_owned();
    let testbench = model.plan_root_reference();
    let drawn = model.workspace.schematic_of_root(
        &testbench,
        &model.workspace.content.active_view,
        &model.schematic,
    );
    let mut blockers = Vec::new();
    let mut driven = Vec::new();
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
            required,
            remediation: PreflightRemediation::TestStimuli,
        };
        match drive {
            None | Some((_, SourceDrive::Drawn(_))) => blockers.push(blocked(
                format!(
                    "Test '{test}' drives {} with {}, but {} is not drawn on {}.",
                    choice.source_name, choice.stimulus_name, choice.source_name, testbench.cell
                ),
                format!(
                    "Remove the choice for {} on the Stimuli page",
                    choice.source_name
                ),
            )),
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
            Some((source, SourceDrive::Chosen(stimulus))) => {
                driven.push(format!("{} with {}", source.name, stimulus.name()));
            }
        }
    }
    let advisories = if driven.is_empty() {
        Vec::new()
    } else {
        let mut note = PreflightAdvisory::about(
            "test-stimuli",
            test.clone(),
            format!(
                "Test '{test}' drives {} instead of as drawn.",
                in_words(&driven)
            ),
        );
        note.remediation = Some(PreflightRemediation::TestStimuli);
        vec![note]
    };
    (blockers, advisories)
}

/// `items` as a sentence lists them: "a", "a and b", "a, b and c".
fn in_words(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [only] => only.clone(),
        [head @ .., last] => format!("{} and {last}", head.join(", ")),
    }
}
