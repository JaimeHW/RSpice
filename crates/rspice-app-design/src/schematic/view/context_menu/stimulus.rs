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
//! The menu bar and the palette offer the same four verbs on the same
//! selection, so all three ask [`on_source`] which sources a verb takes,
//! whether it can act and why not, and what it does: the surfaces cannot
//! link one source differently, and a verb taken on several sources is one
//! undo step for all of them.

use super::{CanvasFacts, CanvasParts, ContextAction};
use crate::workbench::app::actions::stimulus::on_source::{self, SourceVerb};
use crate::workbench::app::actions::stimulus::report;

/// Whether `action` is one of this group's.
pub(super) const fn owns(action: ContextAction) -> bool {
    verb(action).is_some()
}

/// The verb on the selected sources a row of the group takes.
const fn verb(action: ContextAction) -> Option<SourceVerb> {
    match action {
        ContextAction::UseStimulus => Some(SourceVerb::Use),
        ContextAction::MakeLocalCopy => Some(SourceVerb::MakeLocalCopy),
        ContextAction::SaveStimulus => Some(SourceVerb::Save),
        ContextAction::OpenStimulusDefinition => Some(SourceVerb::Open),
        _ => None,
    }
}

/// Whether this verb is part of the menu for what is selected.
pub(super) fn shown(action: ContextAction, state: &CanvasFacts<'_>) -> bool {
    verb(action).is_some_and(|verb| on_source::offered(verb, state.model))
}

/// Whether this verb can be taken now, and what to say when it cannot.
pub(super) fn availability(action: ContextAction, state: &CanvasFacts<'_>) -> (bool, &'static str) {
    match verb(action).and_then(|verb| on_source::refusal(verb, state.model)) {
        Some(refusal) => (false, refusal.sentence()),
        None => (true, ""),
    }
}

/// Take the verb, through the entry point Component Properties uses for it,
/// and say what happened on the status line.
pub(super) fn execute(action: ContextAction, state: &mut CanvasParts<'_>) {
    let Some(verb) = verb(action) else {
        return;
    };
    let outcome = on_source::take(
        verb,
        &mut state.design.stimulus_link,
        &mut state.design.selected_stimulus_definition,
        state.model,
        state.workbench,
    );
    match outcome {
        Ok(Some(line)) => report(state.model, state.workbench, line),
        Err(refusal) => on_source::say_refusal(state.model, state.workbench, verb, refusal),
        Ok(None) => {}
    }
}
