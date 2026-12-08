//! The stimulus verbs a placed source's menu offers, on one source or on a
//! selection of them.
//!
//! The group exists when the menu is about independent sources: the one
//! clicked, or a selection whose every part is one (wires and labels picked up
//! with them do not count). A verb that could never apply to what is selected
//! is left out, where a verb that cannot be taken *right now* is drawn
//! disabled and says why. The three rows that are about a cell instance's
//! master make room for it on the same terms: a primitive source has no
//! master to descend into, refresh or replace.
//!
//! Every verb goes through the entry point Component Properties uses for the
//! same verb, so the two surfaces cannot link one instance differently, and
//! a verb taken on several sources is one undo step for all of them. Make
//! local copy and Open in library are about the stimulus a source follows, so
//! they are offered only where a selected source follows one; Save as
//! stimulus makes one stimulus from one source's drive, so it is offered on
//! one source alone.

use super::{
    CanvasFacts, CanvasParts, ContextAction, StimulusLinkMode, clicked_source, open_stimulus_link,
    show_stimulus_definition,
};
use crate::state::stimulus_library::definition::StimulusKind;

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

/// The independent sources the menu is about, in drawing order: the one
/// clicked, or every part of the selection when each one is an independent
/// source. Empty when the menu is about anything else.
pub(super) fn selected_sources<'a>(state: &CanvasFacts<'a>) -> Vec<&'a crate::state::Component> {
    if let Some(source) = clicked_source(state) {
        return vec![source];
    }
    let selection = &state.model.schematic.session.editor.selection;
    let parts: Vec<_> = state
        .model
        .schematic
        .document()
        .components
        .iter()
        .filter(|component| selection.has_component(component.id))
        .collect();
    let every_one_a_source = parts.iter().all(|component| {
        crate::simulation::stimulus_realize::is_independent_source(component.kind)
    });
    if every_one_a_source {
        parts
    } else {
        Vec::new()
    }
}

/// The names of the stimuli the selected sources follow, each once, while
/// the library holds them.
fn followed<'a>(state: &CanvasFacts<'a>) -> Vec<&'a str> {
    let library = &state.model.workspace.content.stimulus_library;
    let mut names: Vec<&str> = Vec::new();
    for source in selected_sources(state) {
        if let Some(stimulus) = library.drive_of(source).stimulus()
            && !names.contains(&stimulus.name())
        {
            names.push(stimulus.name());
        }
    }
    names
}

/// The ids of the selected sources that follow a stimulus, whether or not
/// the library still holds it: each can be given values of its own.
fn followers(state: &CanvasFacts<'_>) -> Vec<u64> {
    selected_sources(state)
        .into_iter()
        .filter(|source| source.follows.is_some())
        .map(|source| source.id)
        .collect()
}

/// Whether this verb is part of the menu for what is selected.
pub(super) fn shown(action: ContextAction, state: &CanvasFacts<'_>) -> bool {
    let sources = selected_sources(state);
    if sources.is_empty() {
        return false;
    }
    match action {
        ContextAction::MakeLocalCopy => !followers(state).is_empty(),
        ContextAction::OpenStimulusDefinition => !followed(state).is_empty(),
        ContextAction::SaveStimulus => sources.len() == 1,
        _ => true,
    }
}

/// Whether this verb can be taken now, and what to say when it cannot.
pub(super) fn availability(action: ContextAction, state: &CanvasFacts<'_>) -> (bool, &'static str) {
    let writable = (
        !state.schematic_edit_read_only(),
        "The active schematic view is read-only; reopen it in an editable context to link \
         these sources",
    );
    match action {
        ContextAction::UseStimulus => {
            let kinds: Vec<_> = selected_sources(state)
                .into_iter()
                .filter_map(|source| StimulusKind::of(source.kind))
                .collect();
            let Some(&kind) = kinds.first() else {
                return (false, "Select independent sources");
            };
            if kinds.iter().any(|other| *other != kind) {
                return (
                    false,
                    "The selection holds voltage and current sources; a stimulus drives one \
                     quantity, so select only one kind",
                );
            }
            let library = &state.model.workspace.content.stimulus_library;
            if !library
                .definitions()
                .iter()
                .any(|definition| definition.kind() == kind)
            {
                return (
                    false,
                    match kind {
                        StimulusKind::Voltage => {
                            "This project has no voltage stimulus yet; save a voltage source \
                             as one first"
                        }
                        StimulusKind::Current => {
                            "This project has no current stimulus yet; save a current source \
                             as one first"
                        }
                    },
                );
            }
            writable
        }
        ContextAction::SaveStimulus => {
            let library = &state.model.workspace.content.stimulus_library;
            if selected_sources(state).into_iter().any(|source| {
                matches!(
                    library.drive_of(source),
                    crate::state::stimulus_library::follow::Drive::Missing(_)
                )
            }) {
                (
                    false,
                    crate::workbench::app::dialogs::stimulus_link::DELETED_STIMULUS_SAVE_REFUSAL,
                )
            } else {
                writable
            }
        }
        ContextAction::OpenStimulusDefinition => {
            if followed(state).len() > 1 {
                (
                    false,
                    "The selected sources follow different stimuli; select one of them to open \
                     its stimulus",
                )
            } else {
                (true, "")
            }
        }
        _ => writable,
    }
}

/// Take the verb, through the entry point Component Properties uses for it,
/// and say what happened on the status line.
pub(super) fn execute(action: ContextAction, state: &mut CanvasParts<'_>) {
    let facts = state.facts();
    let sources: Vec<u64> = selected_sources(&facts)
        .into_iter()
        .map(|source| source.id)
        .collect();
    let Some(&lead) = sources.first() else {
        return;
    };
    let followed = followed(&facts).first().map(|name| (*name).to_owned());
    let followers = followers(&facts);
    let outcome = match action {
        ContextAction::UseStimulus => {
            crate::workbench::app::dialogs::stimulus_link::open_stimulus_use(
                &mut state.design.stimulus_link,
                state.model,
                &sources,
            )
            .map(|()| None)
        }
        ContextAction::SaveStimulus => open_stimulus_link(
            &mut state.design.stimulus_link,
            state.model,
            lead,
            StimulusLinkMode::Save,
        )
        .map(|()| None),
        ContextAction::MakeLocalCopy => state.model.make_local_copies(&followers).map(Some),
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
