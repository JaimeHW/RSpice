//! The stimulus verbs a placed source's menu offers.
//!
//! The menu is about one independent source when exactly one is selected, and
//! only then does this group exist: a verb that could never apply to the kind
//! of object under the pointer is left out, where a verb that cannot be taken
//! *right now* is drawn disabled and says why. The three rows that are about a
//! cell instance's master make room for it on the same terms — a primitive
//! source has no master to descend into, refresh or replace.
//!
//! Every verb goes through the entry point Component Properties uses for the
//! same verb, so the two surfaces cannot link one instance differently. Make
//! local copy and Open in library are about the stimulus a source follows, so
//! they are offered only on a follower.

// The application's entry points come through the menu's own imports: this
// group reaches nothing the menu does not already reach.
use super::{
    CanvasFacts, CanvasParts, ContextAction, StimulusLinkMode, clicked_source, open_stimulus_link,
    show_stimulus_definition,
};

/// Whether `action` is one of this group's.
pub(super) const fn owns(action: ContextAction) -> bool {
    matches!(
        action,
        ContextAction::UseStimulus
            | ContextAction::MakeLocalCopy
            | ContextAction::SaveStimulus
            | ContextAction::OpenStimulusDefinition
    )
}

/// The name of the stimulus the selected source follows, while the library
/// holds it.
fn followed<'a>(state: &CanvasFacts<'a>) -> Option<&'a str> {
    let source = clicked_source(state)?;
    state
        .model
        .workspace
        .content
        .stimulus_library
        .drive_of(source)
        .stimulus()
        .map(|stimulus| stimulus.name())
}

/// Whether this verb is part of the menu for what is selected.
pub(super) fn shown(action: ContextAction, state: &CanvasFacts<'_>) -> bool {
    if clicked_source(state).is_none() {
        return false;
    }
    match action {
        ContextAction::MakeLocalCopy | ContextAction::OpenStimulusDefinition => {
            followed(state).is_some()
        }
        _ => true,
    }
}

/// Whether this verb can be taken now, and what to say when it cannot.
pub(super) fn availability(action: ContextAction, state: &CanvasFacts<'_>) -> (bool, &'static str) {
    let writable = !state.schematic_edit_read_only();
    match action {
        ContextAction::UseStimulus if state.model.workspace.content.stimulus_library.is_empty() => {
            (
                false,
                "This project has no stimuli yet; save this source as one first",
            )
        }
        ContextAction::OpenStimulusDefinition => (true, ""),
        _ => (
            writable,
            "The active schematic view is read-only; reopen it in an editable context to link \
             this source",
        ),
    }
}

/// Take the verb, through the entry point Component Properties uses for it.
pub(super) fn execute(action: ContextAction, state: &mut CanvasParts<'_>) {
    let facts = state.facts();
    let Some(component_id) = clicked_source(&facts).map(|source| source.id) else {
        return;
    };
    let followed = followed(&facts).map(str::to_owned);
    let outcome = match action {
        ContextAction::UseStimulus => open_stimulus_link(
            &mut state.design.stimulus_link,
            state.model,
            component_id,
            StimulusLinkMode::Use,
        )
        .map(|()| None),
        ContextAction::SaveStimulus => open_stimulus_link(
            &mut state.design.stimulus_link,
            state.model,
            component_id,
            StimulusLinkMode::Save,
        )
        .map(|()| None),
        ContextAction::MakeLocalCopy => state.model.make_local_copy(component_id).map(Some),
        ContextAction::OpenStimulusDefinition => {
            if let Some(name) = followed {
                show_stimulus_definition(
                    &mut state.design.selected_stimulus_definition,
                    state.workbench,
                    &name,
                );
            }
            Ok(None)
        }
        _ => Ok(None),
    };
    match outcome {
        Ok(Some(line)) => state.prompt(line),
        Ok(None) => {}
        Err(refusal) => state.prompt(refusal),
    }
}
