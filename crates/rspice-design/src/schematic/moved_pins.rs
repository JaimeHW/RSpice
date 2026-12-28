//! Where the pins an edit moved were, and where they are.

use std::collections::BTreeMap;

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
