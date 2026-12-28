//! Parts an edit of their settings redrew, settled among their wires with
//! every net as it was.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashSet};

use rspice_design_model::Point;

use super::super::clear_places::ClearPlaces;
use super::super::component::Component;
use super::super::kept_nets::{NetChange, OpenPins};
use super::super::moved_pins::MovedPins;
use super::{BeforeMove, Schematic};

/// Where on the drawing a sheet has room for parts, as boxes of
/// `(left, top, right, bottom)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SheetRoom {
    pub area: (i32, i32, i32, i32),
    /// The part of the area the title block takes.
    pub title_block: Option<(i32, i32, i32, i32)>,
}

/// Where redrawn parts settled.
#[derive(Debug, Clone, Default)]
pub struct SettledRedraw {
    /// Where their pins went.
    pub moved: MovedPins,
    /// The parts that were set down elsewhere, because their nets could not
    /// be kept where they stood.
    pub gave_way: BTreeSet<u64>,
}

/// What is said of the `parts` an edit moved, by name, to keep their nets.
pub fn moved_to_keep_nets(parts: &[String]) -> Option<String> {
    Some(match parts {
        [] => return None,
        [one] => format!("{one} was moved to keep its nets as they were."),
        [first, second] => {
            format!("{first} and {second} were moved to keep their nets as they were.")
        }
        [first, second, third] => {
            format!("{first}, {second} and {third} were moved to keep their nets as they were.")
        }
        many => format!(
            "{} parts were moved to keep their nets as they were.",
            many.len()
        ),
    })
}

/// How many of the nearest clear places are each tried in full. From then on
/// a place is tried only when it is half as far again as the last one tried,
/// so that a change no place takes is told within a few dozen tries.
const TRIED_IN_TURN: usize = 8;

impl Schematic {
    /// Carry what is wired to the parts of `moved`, redrawn where they stand,
    /// to where their pins went. A part whose pins would join two nets or
    /// part one there is set down at the nearest place where they do not. The
    /// place is in the `room` of the sheet when the part stood in it and there
    /// is one; a place beyond everything drawn is tried last.
    ///
    /// `pins` gives the pins of a part both as `before` has it and as it is
    /// now. Refused, with the first two places it is about, when no place
    /// keeps the nets: the caller then takes the edit back.
    pub fn settle_redrawn_parts(
        &mut self,
        before: &BeforeMove,
        moved: &MovedPins,
        room: Option<SheetRoom>,
        pins: impl Fn(&Component) -> Vec<Point> + Copy,
    ) -> Result<SettledRedraw, NetChange> {
        let Some(change) = self.redrawn_net_change(before, moved, pins) else {
            return Ok(SettledRedraw {
                moved: moved.clone(),
                gave_way: BTreeSet::new(),
            });
        };
        let parts = moved.parts().collect::<BTreeSet<_>>();
        let drawn = self
            .document
            .components
            .iter()
            .filter(|part| parts.contains(&part.id))
            .cloned()
            .collect::<Vec<_>>();
        // The parts the change is about wait as they stood, until the rest
        // are settled where they stand.
        let mut waiting = BTreeSet::new();
        let mut refused = Some(change);
        while let Some(change) = refused {
            let about = before.parts_on(change);
            let held = waiting.len();
            waiting.extend(about.intersection(&parts));
            if waiting.len() == held {
                waiting.clone_from(&parts);
            }
            self.put_wiring_back(before);
            for stood in before.records.baseline().components {
                if waiting.contains(&stood.id) {
                    self.put_instance(stood);
                }
            }
            refused = if waiting.len() < parts.len() {
                let rest = moved.only(|part| !waiting.contains(&part));
                self.redrawn_net_change(before, &rest, pins)
            } else {
                None
            };
        }

        let mut settled = SettledRedraw {
            moved: moved.only(|part| !waiting.contains(&part)),
            gave_way: BTreeSet::new(),
        };
        for part in drawn.iter().filter(|part| waiting.contains(&part.id)) {
            let before = if settled.moved.is_empty() {
                Cow::Borrowed(before)
            } else {
                Cow::Owned(self.before_move(HashSet::new(), pins))
            };
            let own = moved.only(|other| other == part.id);
            // A lone part has been tried where it stands.
            let known = (parts.len() == 1).then_some(change);
            let by = self.set_down_near(&before, part, &own, known, room, pins)?;
            if by != Point::origin() {
                settled.gave_way.insert(part.id);
            }
            settled.moved.extend(own.set_down(part.id, by));
        }
        Ok(settled)
    }

    /// Set the redrawn `part` down where it stands, or at the nearest place
    /// that keeps every net, and say how far that is. `refused` is the change
    /// it makes where it stands, when that is known.
    fn set_down_near(
        &mut self,
        before: &BeforeMove,
        part: &Component,
        moved: &MovedPins,
        mut refused: Option<NetChange>,
        room: Option<SheetRoom>,
        pins: impl Fn(&Component) -> Vec<Point> + Copy,
    ) -> Result<Point, NetChange> {
        let places = ClearPlaces::of(
            before.records.baseline(),
            &before.nets,
            (part, moved.of_part(part.id).unwrap_or_default()),
            room,
            self.document.grid_size,
            pins,
        );
        let here = refused.is_none().then(Point::origin);
        let mut tried = 0;
        let mut last = 0.0;
        let beyond = places.beyond();
        let nearest = here.into_iter().chain(places.nearest_first());
        for by in nearest.chain([beyond]) {
            let away = f64::from(by.x).hypot(f64::from(by.y));
            if tried > TRIED_IN_TURN && away < 1.5 * last && by != beyond {
                continue;
            }
            (tried, last) = (tried + 1, away);
            let mut set_down = part.clone();
            set_down.pos = part.pos + by;
            self.put_wiring_back(before);
            self.put_instance(&set_down);
            let change = self.redrawn_net_change(before, &moved.set_down(part.id, by), pins);
            match change {
                Some(change) => refused = refused.or(Some(change)),
                None => return Ok(by),
            }
        }
        Err(refused.expect("the place it stands at was tried"))
    }

    /// Carry what is wired to the redrawn parts of `moved` to where their
    /// pins went, and return the first two nets that joined or parted.
    fn redrawn_net_change(
        &mut self,
        before: &BeforeMove,
        moved: &MovedPins,
        pins: impl Fn(&Component) -> Vec<Point> + Copy,
    ) -> Option<NetChange> {
        self.follow_redrawn_parts(before, moved, pins);
        self.bridge_broken_abutments(before, moved, pins);
        self.net_change_since(before, moved, OpenPins::StayOpen, pins)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connectivity::extract;
    use crate::schematic::component_type::ComponentType;
    use crate::schematic::converter_catalog::{converter_library_binding, converter_part};
    use crate::schematic::document::SchematicDocument;
    use crate::schematic::net_label::NetLabel;
    use crate::schematic::redrawn_pins::{conform, redrawn_parts};
    use crate::schematic::wire::Wire;
    use std::collections::BTreeMap;

    fn converter(id: u64, at: Point, bits: u32) -> Component {
        let descriptor = converter_part("rspice.converter.adc").expect("it ships");
        let part = Component::new(id, ComponentType::CellInstance, at)
            .with_library_cell(converter_library_binding(descriptor))
            .with_name_value(format!("A{id}"), "adc");
        with_bits(&part, bits)
    }

    fn with_bits(part: &Component, bits: u32) -> Component {
        let mut part = part.clone();
        part.params = format!("bits={bits}");
        conform(&mut part).expect("bits it takes");
        part
    }

    fn pins(part: &Component) -> Vec<Point> {
        let pins = part.terminal_positions_resolved(None).into_iter();
        pins.map(|(_, point)| point).collect()
    }

    fn pin(part: &Component, name: &str) -> Point {
        let mut pins = part.terminal_positions_resolved(None).into_iter();
        let pin = pins.find(|(pin, _)| *pin == name);
        pin.expect("the pin").1
    }

    /// Give each part of `parts` that many bits, and settle them.
    fn set_bits(
        document: &SchematicDocument,
        parts: &[(u64, u32)],
        room: Option<SheetRoom>,
    ) -> (SchematicDocument, SettledRedraw) {
        let stood = &document.components;
        let mut now = stood.clone();
        for part in &mut now {
            if let Some((_, bits)) = parts.iter().find(|(id, _)| *id == part.id) {
                *part = with_bits(part, *bits);
            }
        }
        let moved = redrawn_parts(stood, &now);
        let mut drawing = Schematic::from_document(document.clone());
        let before = drawing.before_move(HashSet::new(), pins);
        drawing.put_components(now);
        let settled = drawing
            .settle_redrawn_parts(&before, &moved, room, pins)
            .expect("a place that keeps the nets");
        (drawing.into_document(), settled)
    }

    /// The net of each pin that is connected to something, by a name both
    /// drawings give it.
    fn nets(document: &SchematicDocument) -> BTreeMap<(u64, String), String> {
        let found = extract(document, |_| None, |_| None);
        found
            .terminals
            .iter()
            .filter(|pin| {
                document
                    .net_labels
                    .iter()
                    .any(|label| label.name == pin.net_name)
            })
            .map(|pin| {
                (
                    (pin.component_id, pin.pin.to_string()),
                    pin.net_name.to_string(),
                )
            })
            .collect()
    }

    /// D7 goes to B, and a wire of A starts a grid step below it, where D7
    /// stands with a ninth bit: the converter goes up a step instead, and
    /// D7's wire stays as it is.
    #[test]
    fn a_converter_given_a_ninth_bit_steps_out_of_the_way_of_a_wire() {
        let part = converter(1, Point::new(420, 320), 8);
        let d7 = pin(&part, "D7");
        let step = Point::new(0, 10);
        let away = Point::new(60, 0);
        let document = SchematicDocument {
            components: vec![part],
            wires: vec![
                Wire::segment(2, d7, d7 + away),
                Wire::segment(3, d7 + step, d7 + step + away),
            ],
            net_labels: vec![
                NetLabel::new(4, d7 + away, "B"),
                NetLabel::new(5, d7 + step + away, "A"),
            ],
            ..Default::default()
        };
        assert_eq!(pin(&with_bits(&document.components[0], 9), "D7"), d7 + step);
        let (now, settled) = set_bits(&document, &[(1, 9)], None);
        assert_eq!(settled.gave_way, BTreeSet::from([1]));
        assert_eq!(now.components[0].pos, Point::new(420, 310));
        assert_eq!(now.components[0].params, "bits=9");
        assert_eq!(now.wires, document.wires);
        assert_eq!(nets(&now), nets(&document));
    }
}
