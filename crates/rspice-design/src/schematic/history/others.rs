//! What others did to the drawing while its history stood.
//!
//! A step of the history holds the whole drawing as it was before it. Going
//! back to that would take back what others did since. So what they do is
//! kept here, and a step that is taken back or made again is first brought up
//! to date: as if what others did had been there all along.
//!
//! An object that somebody else changed after the step stays as they left it.
//! With it stays what the step did to the wires and parts on it that would come
//! off: otherwise the part would stand in its new place and its wires in the old
//! one.

use std::collections::VecDeque;
use std::sync::Arc;

use super::SchematicSnapshot;
use crate::fast_hash::FastSet;
use crate::schematic::change::object::{Lists, Reach};
use crate::schematic::change::{Change, DrawnObject, ObjectChange, Placed};
use crate::schematic::kept::KeptDrawing;
use crate::schematic::wire::Wire;

/// The changes of others, in their order. The steps of the history lie
/// between them: a step remembers how many there were when its drawing was
/// taken.
#[derive(Debug, Clone, Default)]
pub(super) struct Others {
    /// What others did from one step to the next is one change. Shared with
    /// the copies of the history.
    changes: VecDeque<Arc<Change>>,
    /// How many are gone from the front, because no step is older.
    dropped: u64,
    /// No step was taken since the last one, so what comes joins it.
    open: bool,
}

/// A step's drawing with what others did in it.
pub(super) struct UpToDate {
    pub drawing: SchematicSnapshot,
    /// What stays although the step would take it back: from where the step
    /// would have left it to where it is.
    pub kept: Change,
}

impl Others {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// The place of a step that is taken now.
    pub fn now(&mut self) -> u64 {
        self.open = false;
        self.dropped + self.changes.len() as u64
    }

    pub fn note(&mut self, change: &Change) {
        match self.changes.back_mut() {
            Some(last) if self.open => Arc::make_mut(last).then(change),
            _ => {
                self.changes.push_back(Arc::new(change.clone()));
                self.open = true;
            }
        }
    }

    /// Let go of what is older than every step.
    pub fn forget_before(&mut self, oldest: Option<u64>) {
        let Some(oldest) = oldest else {
            self.dropped += self.changes.len() as u64;
            self.changes.clear();
            self.open = false;
            return;
        };
        while self.dropped < oldest && self.changes.pop_front().is_some() {
            self.dropped += 1;
        }
    }

    fn since(&self, step: u64) -> impl Iterator<Item = &Change> {
        let skip = step.saturating_sub(self.dropped) as usize;
        self.changes.iter().skip(skip).map(|change| &**change)
    }

    pub fn did_something_since(&self, step: u64) -> bool {
        self.since(step).next().is_some()
    }

    /// Whether the newest step at `step` can have come to nothing with
    /// `change`: it drew what somebody else has now drawn otherwise.
    pub fn may_undo_themselves(change: &Change, step: &KeptDrawing) -> bool {
        let then = step.find(&change.objects().iter().map(|one| one.id).collect());
        (change.objects().iter())
            .any(|one| then.get(&one.id) != one.before.as_ref().map(|before| &before.object))
    }

    /// The objects that others changed after `step`.
    pub fn touched_since(&self, step: u64) -> FastSet<u64> {
        self.since(step)
            .flat_map(Change::objects)
            .filter(|object| object.is_by_another())
            .map(|object| object.id)
            .collect()
    }

    /// Bring the drawing of `step` up to date, for a history that leaves the
    /// drawing `current`.
    pub fn bring_up_to_date(
        &self,
        mut drawing: SchematicSnapshot,
        step: u64,
        current: &SchematicSnapshot,
    ) -> UpToDate {
        let held = Lists::from(&drawing).ids();
        let mut both = FastSet::default();
        let mut placed = FastSet::default();
        for change in self.since(step) {
            both.extend(change.settle_into(&mut drawing));
            let theirs = change.objects().iter().filter(|one| one.is_by_another());
            placed.extend(theirs.filter_map(|object| {
                let after = object.after.as_ref()?;
                let stood = (object.before.as_ref())
                    .is_some_and(|before| before.object.stands_like(&after.object));
                (!stood).then_some(object.id)
            }));
        }
        let kept = keep_together(&mut drawing, current, &held, &both, placed);
        // A tap whose bus somebody took away has nothing to tap.
        if !drawing.bus_taps.is_empty() {
            let buses: FastSet<u64> = drawing.buses.iter().map(|bus| bus.id).collect();
            (drawing.bus_taps).retain(|tap| buses.contains(&tap.bus_id));
        }
        UpToDate { drawing, kept }
    }
}

/// Leave in place what the step would take away from something that stays.
///
/// `held` are the objects that the step's own drawing had, `both` those that
/// the step and somebody else drew, and `placed` those that others drew.
fn keep_together(
    drawing: &mut SchematicSnapshot,
    current: &SchematicSnapshot,
    held: &FastSet<u64>,
    both: &FastSet<u64>,
    mut placed: FastSet<u64>,
) -> Change {
    placed.extend(both);
    if placed.is_empty() {
        return Change::default();
    }
    // What the step would move or take away.
    let mut leaving = Lists::from(current).not_standing_in(Lists::from(&*drawing));
    if leaving.is_empty() {
        return Change::default();
    }
    // The same as the step would leave it.
    let then = Lists::from(&*drawing).find(&leaving.keys().copied().collect());
    let mut kept: Vec<(u64, DrawnObject)> = Vec::new();
    let mut waiting: Vec<(u64, DrawnObject)> = Lists::from(current)
        .find(&placed)
        .into_iter()
        .filter(|(id, _)| !leaving.contains_key(id))
        .collect();
    waiting.sort_unstable_by_key(|(id, _)| *id);
    let mut stays = both.clone();
    for tap in &drawing.bus_taps {
        if let Some(bus) = leaving.remove(&tap.bus_id) {
            stays.insert(tap.bus_id);
            kept.push((tap.bus_id, bus.clone()));
            waiting.push((tap.bus_id, bus));
        }
    }
    while let Some((id, object)) = waiting.pop() {
        // A wire that somebody else drew holds on to what the step moved, not
        // to what it brought: that goes as a deleted part does.
        let of_both = stays.contains(&id) && held.contains(&id);
        // The dots on a wire of the step stay with it.
        let marked = stays.contains(&id);
        let reach = Reach::of(&object);
        let mut next: Vec<u64> = (leaving.iter())
            .filter(|(leaves, object)| {
                let dot = matches!(object, DrawnObject::Junction(_));
                of_both || held.contains(leaves) || (marked && dot)
            })
            .filter(|(leaves, now)| {
                let then = then.get(leaves);
                reach.comes_off(&Reach::of(now), then.map(Reach::of).as_ref())
                    || comes_off_the_record(current, &object, now, then)
            })
            .map(|(id, _)| *id)
            .collect();
        next.sort_unstable();
        for id in next {
            if let Some(object) = leaving.remove(&id) {
                stays.insert(id);
                kept.push((id, object.clone()));
                waiting.push((id, object));
            }
        }
    }
    let changes = (kept.iter())
        .map(|(id, object)| {
            let before = then.get(id).map(|object| Placed {
                object: object.clone(),
                page: drawing.sheet_assignments.get(id).copied(),
            });
            let mut left = Placed {
                object: (before.as_ref())
                    .map_or(object, |before| &before.object)
                    .clone(),
                page: current.sheet_assignments.get(id).copied(),
            };
            left.object.stand_like(object);
            ObjectChange::new(*id, before, Some(left))
        })
        .collect();
    let kept = Change::of_objects(changes);
    kept.settle_into(drawing);
    kept
}

/// Whether the drawing's records have one of the two, a wire, end on the
/// other, a part, and it no longer does once the step leaves `leaves` as
/// `then`. The records know the pins of a symbol that only its library has.
fn comes_off_the_record(
    drawing: &SchematicSnapshot,
    stays: &DrawnObject,
    leaves: &DrawnObject,
    then: Option<&DrawnObject>,
) -> bool {
    let (wire, part) = match (stays, leaves) {
        (DrawnObject::Wire(wire), DrawnObject::Component(part))
        | (DrawnObject::Component(part), DrawnObject::Wire(wire)) => (wire, part),
        _ => return false,
    };
    (drawing.connections.iter())
        .filter(|record| record.wire_id == wire.id && record.component_id == part.id)
        .any(|record| {
            let end = |wire: &Wire| match record.point_index {
                0 => wire.start(),
                _ => wire.end(),
            };
            !matches!(then, Some(DrawnObject::Wire(then)) if end(then) == end(wire))
        })
}
