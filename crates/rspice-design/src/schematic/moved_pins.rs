//! Where the pins an edit moved were, and where they are.

use std::collections::{BTreeMap, BTreeSet};

use rspice_design_model::Point;

/// One pin of a part an edit moved, turned or redrew.
///
/// What was connected at `before` is connected at `after`. For two pins that
/// changed places in a turn, as a flipped diode's do, that is where each was:
/// the wires stay and the pins trade them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MovedPin {
    /// Where it was, or `None` for one the edit gave the part.
    pub before: Option<Point>,
    /// Where it is, or `None` for one the edit took away.
    pub after: Option<Point>,
}

/// The pins of every part an edit moved, by part. A part's pins are in the
/// order they had before the edit, new ones last.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MovedPins(BTreeMap<u64, Vec<MovedPin>>);

impl MovedPins {
    pub fn insert(&mut self, part: u64, pins: Vec<MovedPin>) {
        self.0.insert(part, pins);
    }

    /// The part `part`, whose pins stood at `stood` and are now, in the same
    /// order, at `now`.
    pub(super) fn insert_same_pins(&mut self, part: u64, stood: Vec<Point>, now: Vec<Point>) {
        let pins = stood.into_iter().zip(now);
        self.insert(
            part,
            pins.map(|(before, after)| MovedPin {
                before: Some(before),
                after: Some(after),
            })
            .collect(),
        );
    }

    /// These with the moved pins of `parts` taken off what they were
    /// connected to, and set down where they are now as new ones.
    #[must_use]
    pub fn taken_off(&self, parts: &BTreeSet<u64>) -> Self {
        let mut taken = self.clone();
        for (part, pins) in &mut taken.0 {
            if !parts.contains(part) {
                continue;
            }
            let mut on = Vec::new();
            for pin in pins.iter_mut().filter(|pin| pin.before != pin.after) {
                on.extend(pin.after.take().map(|after| MovedPin {
                    before: None,
                    after: Some(after),
                }));
            }
            pins.retain(|pin| pin.before.is_some());
            pins.extend(on);
        }
        taken
    }

    /// These with the part `part` set down `by` further on.
    #[must_use]
    pub(super) fn set_down(&self, part: u64, by: Point) -> Self {
        let mut set_down = self.clone();
        for pin in set_down.0.get_mut(&part).into_iter().flatten() {
            pin.after = pin.after.map(|after| after + by);
        }
        set_down
    }

    /// These for `parts` alone.
    #[must_use]
    pub fn only(&self, parts: impl Fn(u64) -> bool) -> Self {
        let kept = self.0.iter().filter(|(part, _)| parts(**part));
        Self(kept.map(|(part, pins)| (*part, pins.clone())).collect())
    }

    pub(super) fn extend(&mut self, other: Self) {
        self.0.extend(other.0);
    }

    /// The parts whose pins moved.
    pub fn parts(&self) -> impl Iterator<Item = u64> + '_ {
        self.0.keys().copied()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn has_part(&self, part: u64) -> bool {
        self.0.contains_key(&part)
    }

    pub fn of_part(&self, part: u64) -> Option<&[MovedPin]> {
        self.0.get(&part).map(Vec::as_slice)
    }

    /// Every part's pins, each with its part.
    pub fn iter(&self) -> impl Iterator<Item = (u64, MovedPin)> + '_ {
        self.0
            .iter()
            .flat_map(|(part, pins)| pins.iter().map(|pin| (*part, *pin)))
    }
}
