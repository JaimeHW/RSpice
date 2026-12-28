//! Leading each number an unnamed net was given back to that net.

use std::collections::HashMap;

use super::ExtractedConnectivity;
use crate::fast_hash::{FastMap, FastSet};
use crate::schematic::automatic_nets::{AutomaticNets, NumberedNet};
use crate::schematic::document::SchematicDocument;
use rspice_design_model::Point;

/// The net each number of the drawing's table leads to, in the table's order;
/// `None` where nothing it was given to is left. `terminals` are the pins of
/// each component, by its index in the drawing.
///
/// A number stays with the first of its pins and wires that stands on a net
/// no older number has. So of two nets joined, the older one's number names
/// both, and of a net cut apart, the part with the first pin keeps it. A
/// number whose net another names leads there too.
pub(super) fn nets_numbered(
    schematic: &SchematicDocument,
    terminals: &[Vec<(String, Point)>],
    point_to_net: &FastMap<Point, usize>,
) -> Vec<Option<usize>> {
    let stored = schematic.automatic_nets.nets();
    if stored.is_empty() {
        return Vec::new();
    }
    let components: FastMap<u64, usize> = (schematic.components.iter().enumerate())
        .map(|(index, component)| (component.id, index))
        .collect();
    let wires: FastMap<u64, Point> = (schematic.wires.iter())
        .filter_map(|wire| Some((wire.id, *wire.points.first()?)))
        .collect();
    let pin_place = |(component, name): &(u64, String)| {
        let pins = terminals.get(*components.get(component)?)?;
        let (_, place) = pins.iter().find(|(pin, _)| pin == name)?;
        Some(*place)
    };
    let mut named: FastSet<usize> = FastSet::default();
    stored
        .iter()
        .map(|numbered| {
            let pins = numbered.pins.iter().filter_map(pin_place);
            let wires = (numbered.wires.iter()).filter_map(|wire| wires.get(wire).copied());
            let mut leads_to = None;
            for place in pins.chain(wires) {
                let Some(&net) = point_to_net.get(&place) else {
                    continue;
                };
                if named.insert(net) {
                    return Some(net);
                }
                leads_to.get_or_insert(net);
            }
            leads_to
        })
        .collect()
}

impl ExtractedConnectivity {
    /// The table of `schematic`'s automatic net numbers as these nets leave
    /// it: each number with what is still on its net, the numbers of nets
    /// that are gone dropped, and what is new on a net put with the number
    /// that names it. A net with a name takes nothing new into a number it
    /// had: that number goes once all it was given to is gone.
    pub(crate) fn automatic_nets(&self, schematic: &SchematicDocument) -> AutomaticNets {
        let stored = &schematic.automatic_nets;
        // The pins and wires no number has yet, and the net each is on.
        let mut pins: HashMap<(u64, String), usize> = (self.terminals.iter())
            .filter_map(|terminal| {
                let net = self.point_to_net.get(&terminal.point)?;
                Some(((terminal.component_id, terminal.pin.clone()), *net))
            })
            .collect();
        let mut wires: HashMap<u64, usize> = (self.nets.iter())
            .flat_map(|net| net.wires.iter().map(|wire| (*wire, net.id)))
            .collect();
        let mut nets: Vec<NumberedNet> = Vec::new();
        // The numbers on each net, the oldest first.
        let mut on_net: HashMap<usize, Vec<usize>> = HashMap::new();
        for (numbered, net) in stored.nets().iter().zip(&self.numbered) {
            let Some(net) = *net else { continue };
            let mut numbered = numbered.clone();
            numbered.pins.retain(|pin| {
                let stays = pins.get(pin) == Some(&net);
                if stays {
                    pins.remove(pin);
                }
                stays
            });
            numbered.wires.retain(|wire| {
                let stays = wires.get(wire) == Some(&net);
                if stays {
                    wires.remove(wire);
                }
                stays
            });
            on_net.entry(net).or_default().push(nets.len());
            nets.push(numbered);
        }
        let mut named_by: HashMap<usize, usize> = HashMap::new();
        for net in self.nets.iter().filter(|net| net.label.is_none()) {
            let numbers = on_net.get(&net.id).map_or(&[][..], Vec::as_slice);
            let own = numbers.iter().find(|&&at| nets[at].number == net.number);
            let at = match (own, numbers.first()) {
                (Some(&at), _) => at,
                (None, Some(&at)) => {
                    // A name in the drawing took the number it had.
                    nets[at].number = net.number;
                    at
                }
                (None, None) => {
                    nets.push(NumberedNet {
                        number: net.number,
                        pins: Vec::new(),
                        wires: Vec::new(),
                    });
                    nets.len() - 1
                }
            };
            let new = net.wires.iter().filter(|wire| wires.contains_key(wire));
            nets[at].wires.extend(new);
            named_by.insert(net.id, at);
        }
        for terminal in &self.terminals {
            let pin = (terminal.component_id, terminal.pin.clone());
            if let Some(net) = pins.remove(&pin)
                && let Some(&at) = named_by.get(&net)
            {
                nets[at].pins.push(pin);
            }
        }
        nets.retain(|net| !net.pins.is_empty() || !net.wires.is_empty());
        AutomaticNets::new(nets, stored.given())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connectivity::extract;
    use crate::schematic::component::Component;
    use crate::schematic::component_type::ComponentType;
    use crate::schematic::net_label::NetLabel;
    use crate::schematic::wire::Wire;

    /// A resistor from (`x`, 0) to (`x`+40, 0).
    fn resistor(id: u64, x: i32) -> Component {
        let mut part = Component::new(id, ComponentType::Resistor, Point::origin());
        let first = part.terminal_positions()[0].1;
        part.pos = Point::new(x - first.x, -first.y);
        part
    }

    fn numbered(document: &mut SchematicDocument) -> ExtractedConnectivity {
        let extracted = extract(document, |_| None, |_| None);
        document.automatic_nets = extracted.automatic_nets(document);
        extracted
    }

    /// The name of the net the first or the second pin of a part is on.
    fn net_of(document: &SchematicDocument, part: u64, pin: usize) -> String {
        let extracted = extract(document, |_| None, |_| None);
        let mut pins = (extracted.terminals.iter()).filter(|pin| pin.component_id == part);
        pins.nth(pin).expect("a pin of the part").net_name.clone()
    }

    fn two_resistors_wired() -> SchematicDocument {
        let mut document = SchematicDocument {
            components: vec![resistor(1, 0), resistor(2, 200)],
            wires: vec![Wire::segment(3, Point::new(40, 0), Point::new(200, 0))],
            ..SchematicDocument::default()
        };
        numbered(&mut document);
        document
    }

    #[test]
    fn a_part_added_to_the_left_leaves_every_net_its_name() {
        let mut document = two_resistors_wired();
        let before =
            [(1, 0), (1, 1), (2, 0), (2, 1)].map(|(part, pin)| net_of(&document, part, pin));
        assert_eq!(before[1], before[2]);

        document.components.push(resistor(4, -200));
        let after =
            [(1, 0), (1, 1), (2, 0), (2, 1)].map(|(part, pin)| net_of(&document, part, pin));

        assert_eq!(after, before);
        for pin in 0..2 {
            assert!(!before.contains(&net_of(&document, 4, pin)));
        }
    }

    #[test]
    fn a_joined_net_keeps_the_older_name_and_answers_to_the_other() {
        let mut document = two_resistors_wired();
        document.components.push(resistor(4, -200));
        numbered(&mut document);
        let (older, younger) = (net_of(&document, 1, 0), net_of(&document, 4, 1));
        document
            .wires
            .push(Wire::segment(5, Point::new(-160, 0), Point::new(0, 0)));

        let joined = numbered(&mut document);
        assert_eq!(net_of(&document, 4, 1), older);
        let by_other_name = joined
            .net_named(&younger)
            .expect("the name still leads there");
        assert_eq!(by_other_name.spice_name(), older);

        // Cut apart again, each net is called what it was.
        document.wires.pop();
        assert_eq!(net_of(&document, 1, 0), older);
        assert_eq!(net_of(&document, 4, 1), younger);
    }

    #[test]
    fn the_part_of_a_cut_net_with_the_first_pin_keeps_its_name() {
        let mut document = two_resistors_wired();
        let name = net_of(&document, 1, 1);
        document.wires[0] = Wire::segment(3, Point::new(100, 0), Point::new(200, 0));

        numbered(&mut document);
        assert_eq!(net_of(&document, 1, 1), name);
        assert_ne!(net_of(&document, 2, 0), name);
    }

    /// The number of a net that is gone is not given to the next one, not
    /// even after an undo.
    #[test]
    fn a_number_once_given_is_not_given_to_another_net() {
        let mut document = two_resistors_wired();
        let before = document.clone();
        document.components.push(resistor(4, 400));
        numbered(&mut document);
        let gone = [0, 1].map(|pin| net_of(&document, 4, pin));

        let after = document.automatic_nets.clone();
        document = before;
        let earlier = std::mem::replace(&mut document.automatic_nets, after);
        document.automatic_nets.change_to(&earlier);
        document.components.push(resistor(5, 400));
        numbered(&mut document);
        for pin in 0..2 {
            assert!(!gone.contains(&net_of(&document, 5, pin)));
        }
    }

    /// A net that is given a name and loses it again is called by its number.
    #[test]
    fn a_label_taken_away_gives_the_net_its_number_back() {
        let mut document = two_resistors_wired();
        let name = net_of(&document, 1, 1);
        document
            .net_labels
            .push(NetLabel::new(9, Point::new(100, 0), "MID"));
        let labelled = numbered(&mut document);
        assert_eq!(net_of(&document, 1, 1), "MID");
        let by_number = labelled.net_named(&name).expect("the number leads there");
        assert_eq!(by_number.spice_name(), "MID");

        document.net_labels.clear();
        numbered(&mut document);
        assert_eq!(net_of(&document, 1, 1), name);
    }
}
