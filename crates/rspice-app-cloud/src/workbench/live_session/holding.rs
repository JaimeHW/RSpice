//! What each person is changing at the moment. Nobody else changes that until
//! they are done: a courtesy that saves people from losing their strokes to
//! each other.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use super::{OpenProject, documents, people, sheets};
use crate::services::live_sessions::State;

/// How often the drawing is looked at in the middle of a gesture.
const LOOKS: Duration = Duration::from_millis(100);

/// The objects that somebody is changing, by the key of their sheet, and who.
pub(super) type Held = HashMap<String, BTreeMap<u64, String>>;

/// What this person is changing.
#[derive(Default)]
pub(super) struct Holding {
    looked: Option<(u64, Duration)>,
    /// What the gesture under way has changed so far.
    gesture: Vec<u64>,
    mine: Vec<u64>,
}

impl Holding {
    /// See what this person is changing now and what the others are. Whoever
    /// comes to something that somebody else is changing already gives way.
    /// Returns what is somebody else's.
    pub fn meet(&mut self, open: &mut OpenProject<'_>, state: &State, now: Duration) -> Held {
        let mut held = others_hold(state);
        let front = sheets::in_front(open.model);
        let before = std::mem::take(&mut self.mine);
        // Whoever may only look changes nothing, whatever they had begun.
        self.mine = if front.is_some() && !open.model.drawing_in_front_read_only() {
            self.changing(open, now)
        } else {
            Vec::new()
        };
        if let Some(theirs) = front.and_then(|view| held.get_mut(&view)) {
            let late = |id: &u64| !before.contains(id) && theirs.contains_key(id);
            let first = self.mine.iter().copied().find(late);
            if let Some((id, name)) = first.and_then(|id| Some((id, theirs.get(&id)?)))
                && open.model.schematic.has_pending_operation()
            {
                let object = open.model.schematic.document().object_name(id);
                let says = format!(
                    "{name} is changing {}.",
                    object.as_deref().unwrap_or("this")
                );
                open.model.schematic.cancel_operation();
                open.workbench.prompt_warning(says);
                self.gesture.clear();
                self.mine.clear();
            }
            self.mine.retain(|id| !late(id));
            theirs.retain(|id, _| !self.mine.contains(id));
        }
        held.retain(|_, objects| !objects.is_empty());
        open.holds.clone_from(&self.mine);
        held
    }

    fn changing(&mut self, open: &OpenProject<'_>, now: Duration) -> Vec<u64> {
        let drawing = open.model.schematic.editor_ref().design;
        let stamp = drawing.content_stamp();
        if drawing.pending_operation_id().is_none() {
            self.looked = None;
            self.gesture.clear();
        } else if self
            .looked
            .is_none_or(|(seen, at)| seen != stamp && now >= at + LOOKS)
        {
            self.looked = Some((stamp, now));
            self.gesture = drawing.being_changed();
        }
        let mut mine = self.gesture.clone();
        mine.extend(open.design.object_being_edited());
        let typed = &open.workbench.inline_edit;
        mine.extend((typed.session().into_iter()).filter_map(|field| {
            let changed = field.candidate.as_ref()? != &field.expected;
            changed.then_some(field.expected.id)
        }));
        mine.extend(typed.shared().iter().flat_map(|field| &field.parts));
        mine.sort_unstable();
        mine.dedup();
        mine
    }
}

fn others_hold(state: &State) -> Held {
    let mut held = Held::new();
    for person in state.side.as_ref().map(people::windows).unwrap_or_default() {
        let activity = &person.activity;
        let Some(view) = activity.looks_at.as_deref().and_then(documents::sheet_of) else {
            continue;
        };
        if activity.holds.is_empty() {
            continue;
        }
        let name = (state.facts.as_ref())
            .and_then(|facts| facts.name(person.seat.account))
            .unwrap_or("Somebody");
        let objects = held.entry(view.to_owned()).or_default();
        objects.extend(activity.holds.iter().map(|id| (*id, name.to_owned())));
    }
    held
}
