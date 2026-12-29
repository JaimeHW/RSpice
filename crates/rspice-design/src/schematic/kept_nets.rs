//! Whether an edit that moves things kept what is connected to what.
//!
//! Moving, turning or redrawing a part changes where things are and never
//! which pins share a net. [`KeptNets`] is what touched what before the edit;
//! [`KeptNets::change`] says the first two things the edit joined or parted.

use std::collections::{BTreeSet, HashMap, HashSet};

use rspice_design_model::Point;

use super::bus::BusTargetKind;
use super::component::Component;
use super::component_type::ComponentType;
use super::document::SchematicDocument;
use super::junction_edit::CrossingIndex;
use super::moved_pins::MovedPins;
use crate::connectivity::contact::Contacts;
use crate::connectivity::name_key;
use crate::fast_hash::{FastMap, FastSet};

/// What an edit did to the nets, by a place on each of the two it is about,
/// where they were before the edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetChange {
    /// Two nets became one.
    Joined(Point, Point),
    /// What stands at the two places was one net and no longer is.
    Parted(Point, Point),
}

impl std::fmt::Display for NetChange {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Joined(..) => "Two nets would become one.",
            Self::Parted(..) => "One net would become two.",
        })
    }
}

/// What becomes of a pin nothing was connected to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenPins {
    /// It joins what it is put on: that is how a part is wired in by placing
    /// it.
    Join,
    /// It stays open: a setting that redraws a part connects nothing.
    StayOpen,
}

/// Something that has a net of its own accord: a pin, by its part and its
/// place among the part's pins, or what names or taps a net.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Member {
    Pin(u64, usize),
    Label(u64),
    Tap(u64),
}

/// What is connected to what in a drawing: what touches, and what the drawing
/// gives one name.
#[derive(Debug, Clone)]
pub struct KeptNets {
    /// In order, so the change stated does not vary from run to run.
    members: Vec<(Member, Point)>,
    net_at: FastMap<Point, usize>,
}

impl KeptNets {
    /// What touches what in `document`, whose parts have the pins `pins`
    /// says. `placed` are the labels and taps the edit places by themselves:
    /// each joins what it is put on, as the user asks.
    pub fn of(
        document: &SchematicDocument,
        placed: &HashSet<u64>,
        mut pins: impl FnMut(&Component) -> Vec<Point>,
    ) -> Self {
        let mut members = Vec::new();
        for component in &document.components {
            members.extend(
                pins(component)
                    .into_iter()
                    .enumerate()
                    .map(|(pin, point)| (Member::Pin(component.id, pin), point)),
            );
        }
        let pin_count = members.len();
        members.extend(
            document
                .net_labels
                .iter()
                .map(|label| (Member::Label(label.id), label.pos)),
        );
        members.extend(
            document
                .bus_taps
                .iter()
                .filter(|tap| tap.target_kind() == BusTargetKind::Wire)
                .map(|tap| (Member::Tap(tap.id), tap.connection_point)),
        );
        let crossings = CrossingIndex::new(&document.wires, &document.junctions);
        let apart: FastSet<Point> = members
            .iter()
            .map(|(_, point)| *point)
            .filter(|point| crossings.is_unmarked_crossing(*point))
            .collect();
        let (mut net_at, nets) = Contacts::trace(
            document.wires.iter(),
            members[..pin_count].iter().map(|(_, point)| *point),
            members[pin_count..]
                .iter()
                .map(|(_, point)| *point)
                .chain(document.junctions.iter().map(|junction| junction.pos)),
            &apart,
        )
        .into_nets();
        join_by_name(document, placed, &mut pins, &mut net_at, nets);
        members.retain(|(member, _)| match member {
            Member::Pin(..) => true,
            Member::Label(id) | Member::Tap(id) => !placed.contains(id),
        });
        members.sort_unstable_by_key(|(member, _)| *member);
        Self { members, net_at }
    }

    /// The first change from here to `after`, or `None` when every pin,
    /// label and tap in both is connected to the same ones as here.
    ///
    /// `moved` says where what each moved pin was connected to is now, and a
    /// pin it adds must be connected to nothing.
    pub fn change(&self, after: &Self, moved: &MovedPins, open: OpenPins) -> Option<NetChange> {
        let now = after.members.iter().copied().collect::<HashMap<_, _>>();
        // Each member's place and net here, its net there, and whether it is
        // a pin.
        let mut pairs = Vec::with_capacity(self.members.len());
        let mut size = HashMap::<usize, usize>::new();
        for &(member, from) in &self.members {
            let to = match member {
                Member::Pin(part, pin) if moved.has_part(part) => moved
                    .of_part(part)
                    .and_then(|pins| pins.get(pin))
                    .and_then(|pin| pin.after),
                member => now.get(&member).copied(),
            };
            let (Some(&before), Some(&there)) = (
                self.net_at.get(&from),
                to.and_then(|to| after.net_at.get(&to)),
            ) else {
                continue;
            };
            *size.entry(before).or_default() += 1;
            pairs.push((from, before, there, matches!(member, Member::Pin(..))));
        }
        let added = moved
            .iter()
            .filter(|(_, pin)| pin.before.is_none())
            .filter_map(|(_, pin)| after.net_at.get(&pin.after?));
        for net in added {
            if let Some(&(place, ..)) = pairs.iter().find(|(_, _, there, _)| there == net) {
                return Some(NetChange::Joined(place, place));
            }
        }
        let mut first_from = HashMap::<usize, (Point, usize)>::new();
        let mut first_there = HashMap::<usize, (Point, usize)>::new();
        for &(place, before, there, pin) in &pairs {
            if open == OpenPins::Join && pin && size[&before] < 2 {
                continue;
            }
            let &mut (other, net) = first_there.entry(there).or_insert((place, before));
            if net != before {
                return Some(NetChange::Joined(other, place));
            }
            let &mut (other, net) = first_from.entry(before).or_insert((place, there));
            if net != there {
                return Some(NetChange::Parted(other, place));
            }
        }
        None
    }
}

impl KeptNets {
    /// The net at `place`, where a pin, a label or a vertex of a wire stands.
    pub(super) fn net_at(&self, place: Point) -> Option<usize> {
        self.net_at.get(&place).copied()
    }

    /// The parts with a pin on either net `change`, which these nets were
    /// compared for, is about.
    pub fn parts_on(&self, change: NetChange) -> BTreeSet<u64> {
        let (NetChange::Joined(a, b) | NetChange::Parted(a, b)) = change;
        let nets = [a, b].map(|place| self.net_at.get(&place));
        let on_it = |point: &Point| {
            let net = self.net_at.get(point);
            net.is_some() && nets.contains(&net)
        };
        self.members
            .iter()
            .filter_map(|(member, point)| match member {
                Member::Pin(part, _) if on_it(point) => Some(*part),
                _ => None,
            })
            .collect()
    }
}

/// Make one net of those that carry one name: a label, a ground symbol, an
/// interface pin or a pin that joins a net by itself written on each.
fn join_by_name(
    document: &SchematicDocument,
    placed: &HashSet<u64>,
    pins: &mut impl FnMut(&Component) -> Vec<Point>,
    net_at: &mut FastMap<Point, usize>,
    nets: usize,
) {
    let labels = document
        .net_labels
        .iter()
        .filter(|label| !placed.contains(&label.id))
        .map(|label| (name_key(&label.name), label.pos));
    let mut named_pins = Vec::new();
    for component in &document.components {
        let name = if component.kind == ComponentType::Ground {
            Some("0".to_owned())
        } else {
            component.port_spec().map(|port| name_key(&port.name))
        };
        let by_itself = component.pin_nets().next().is_some();
        if name.is_none() && !by_itself {
            continue;
        }
        let points = pins(component);
        named_pins.extend(name.zip(points.first().copied()));
        if by_itself {
            let named = component.named_terminal_positions(None).into_iter();
            named_pins.extend(
                named.zip(points).filter_map(|((pin, _), point)| {
                    Some((name_key(component.pin_net(&pin)?), point))
                }),
            );
        }
    }
    let mut one = (0..=nets).collect::<Vec<_>>();
    let root = |one: &[usize], mut net: usize| {
        while one[net] != net {
            net = one[net];
        }
        net
    };
    let mut by_name = FastMap::<String, usize>::default();
    for (name, point) in labels.chain(named_pins) {
        let Some(&net) = net_at.get(&point) else {
            continue;
        };
        let other = *by_name.entry(name).or_insert(net);
        let (a, b) = (root(&one, other), root(&one, net));
        one[a.max(b)] = a.min(b);
    }
    if one.iter().enumerate().any(|(net, to)| net != *to) {
        for net in net_at.values_mut() {
            *net = root(&one, *net);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schematic::net_label::NetLabel;
    use crate::schematic::wire::Wire;

    fn p(x: i32, y: i32) -> Point {
        Point::new(x, y)
    }

    fn pins(component: &Component) -> Vec<Point> {
        let points = component.terminal_positions().into_iter();
        points.map(|(_, point)| point).collect()
    }

    /// Two resistors end to end with a wire on either side of each.
    fn chain() -> SchematicDocument {
        let mut document = SchematicDocument::default();
        for (id, x) in [(1, 0), (2, 200)] {
            document
                .components
                .push(Component::new(id, ComponentType::Resistor, p(x, 0)));
        }
        let ends = document
            .components
            .iter()
            .flat_map(|part| part.terminal_positions())
            .map(|(_, point)| point)
            .collect::<Vec<_>>();
        document.wires = vec![Wire::segment(10, ends[1], ends[2])];
        document
    }

    fn change(before: &SchematicDocument, after: &SchematicDocument) -> Option<NetChange> {
        let none = HashSet::new();
        KeptNets::of(before, &none, pins).change(
            &KeptNets::of(after, &none, pins),
            &MovedPins::default(),
            OpenPins::Join,
        )
    }

    #[test]
    fn a_lost_wire_parts_and_an_open_pin_may_be_put_on_a_net() {
        let before = chain();
        let mut parted = before.clone();
        parted.wires.clear();
        assert!(matches!(
            change(&before, &parted),
            Some(NetChange::Parted(..))
        ));
        // Resistor 1's other pin was open; a third part's open pin set on it
        // joins no two nets.
        let mut placed = before.clone();
        placed
            .components
            .push(Component::new(3, ComponentType::Resistor, p(900, 0)));
        let apart = placed.clone();
        let free = placed.components[0].terminal_positions()[0].1;
        let own = placed.components[2].terminal_positions()[1].1;
        placed.components[2].pos = placed.components[2].pos + (free - own);
        assert_eq!(change(&apart, &placed), None);
    }

    #[test]
    fn a_wire_between_two_nets_joins_them() {
        let mut before = chain();
        let pins = |part: usize, document: &SchematicDocument| {
            document.components[part].terminal_positions()
        };
        for (id, x) in [(3, 0), (4, 200)] {
            before
                .components
                .push(Component::new(id, ComponentType::Resistor, p(x, 100)));
        }
        let (left, right) = (pins(2, &before)[1].1, pins(3, &before)[0].1);
        before.wires.push(Wire::segment(11, left, right));
        let mut after = before.clone();
        after
            .wires
            .push(Wire::segment(12, before.wires[0].points[0], left));
        assert_eq!(
            change(&before, &after),
            Some(NetChange::Joined(before.wires[0].points[0], left))
        );
    }

    /// Two nets with one name are one net, whether or not a wire joins them.
    #[test]
    fn a_wire_between_two_places_of_one_name_joins_nothing() {
        let mut before = chain();
        let left = before.components[0].terminal_positions()[0].1;
        let right = before.components[1].terminal_positions()[1].1;
        before.wires.push(Wire::segment(11, left, left + p(0, 40)));
        before
            .wires
            .push(Wire::segment(12, right, right + p(0, 40)));
        before.net_labels.push(NetLabel::new(20, left, "Vdd"));
        before.net_labels.push(NetLabel::new(21, right, "VDD"));
        let mut after = before.clone();
        after
            .wires
            .push(Wire::segment(13, left + p(0, 40), right + p(0, 40)));
        assert_eq!(change(&before, &after), None);
        before.net_labels[1].name = "OUT".to_owned();
        after.net_labels[1].name = "OUT".to_owned();
        assert_eq!(
            change(&before, &after),
            Some(NetChange::Joined(left, right))
        );
    }

    /// A resistor flipped where it stands has its pins change places: each
    /// then answers for the net of the place it took.
    #[test]
    fn pins_that_change_places_take_each_others_nets() {
        let mut before = chain();
        let open = before.components[0].terminal_positions()[0].1;
        before.net_labels.push(NetLabel::new(20, open, "IN"));
        let mut flipped = before.clone();
        flipped.components[0].mirror_h = !flipped.components[0].mirror_h;
        assert_ne!(flipped.components[0].terminal_positions()[0].1, open);
        assert!(change(&before, &flipped).is_some());
        let mut traded = MovedPins::default();
        let places = pins(&before.components[0]);
        traded.insert_same_pins(1, places.clone(), places);
        let none = HashSet::new();
        assert_eq!(
            KeptNets::of(&before, &none, pins).change(
                &KeptNets::of(&flipped, &none, pins),
                &traded,
                OpenPins::Join
            ),
            None
        );
    }
}
