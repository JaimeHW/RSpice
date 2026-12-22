//! Which pin of the new part each pin of a replaced one becomes.
//!
//! A pin goes to the pin of its own name, or of a name the new part answers
//! to for it. A wired pin with neither takes a free pin the reader picks, and
//! until they do, the likeliest one.

use super::component::LibraryCellInstance;
use super::component_type::ComponentType;
use super::replacement::*;
use crate::pin_roles::{interface_pin, role_from_name};
use rspice_design_model::port::{PinRole, PortDirection};

/// The names a transistor's pins go by, a bipolar one's collector, base and
/// emitter read as the drain, gate and source they stand in for.
const TRANSISTORS: [[(PinRole, &[&str]); 4]; 2] = [
    [
        (PinRole::Drain, &["c", "collector"]),
        (PinRole::Gate, &["b", "base"]),
        (PinRole::Source, &["e", "emitter"]),
        (PinRole::Bulk, &["s", "sub", "substrate"]),
    ],
    [
        (PinRole::Drain, &["d", "drain"]),
        (PinRole::Gate, &["g", "gate"]),
        (PinRole::Source, &["s", "source"]),
        (PinRole::Bulk, &["b", "bulk", "body", "sub", "e"]),
    ],
];

/// A part's pins, with what each does where the part says.
pub(super) struct PartPins<'a> {
    pub(super) terminals: &'a [SchematicReplacementTerminal],
    roles: Vec<Option<PinRole>>,
}

impl<'a> PartPins<'a> {
    pub(super) fn new(
        kind: ComponentType,
        cell: Option<&LibraryCellInstance>,
        terminals: &'a [SchematicReplacementTerminal],
    ) -> Self {
        let transistor = TRANSISTORS.iter().find_map(|pins| {
            let roles = terminals
                .iter()
                .map(|terminal| {
                    pins.iter()
                        .find(|(_, names)| names.iter().any(|name| is_named(terminal, name)))
                        .map(|(role, _)| *role)
                })
                .collect::<Vec<_>>();
            [PinRole::Drain, PinRole::Gate, PinRole::Source]
                .iter()
                .all(|role| roles.contains(&Some(*role)))
                .then_some(roles)
        });
        let bound = cell.map_or(&[][..], LibraryCellInstance::interface_roles);
        let roles = transistor.unwrap_or_else(|| {
            terminals
                .iter()
                .enumerate()
                .map(|(index, terminal)| {
                    match (bound.get(index), cell) {
                        (Some(role), _) => Some(*role),
                        (None, Some(_)) => {
                            let direction = terminal.direction().unwrap_or(PortDirection::InOut);
                            Some(interface_pin(terminal.name(), direction, false).role)
                        }
                        (None, None) if kind == ComponentType::OpAmp => {
                            role_from_name(terminal.name())
                        }
                        (None, None) => None,
                    }
                    .filter(|role| *role != PinRole::Bidirectional)
                })
                .collect()
        });
        Self { terminals, roles }
    }

    /// Whether this part's pin `index` and `other`'s pin `at` are different
    /// pins of a transistor, whatever they are called: a bipolar one's `B` is
    /// its base, and a MOSFET's is its body.
    fn differs(&self, index: usize, other: &Self, at: usize) -> bool {
        let transistor = |role| {
            matches!(
                role,
                PinRole::Drain | PinRole::Gate | PinRole::Source | PinRole::Bulk
            )
        };
        match (self.roles[index], other.roles[at]) {
            (Some(one), Some(two)) => one != two && transistor(one) && transistor(two),
            _ => false,
        }
    }
}

fn is_named(terminal: &SchematicReplacementTerminal, name: &str) -> bool {
    terminal.name().trim().eq_ignore_ascii_case(name.trim())
}

/// The pin of the new part each pin of the old one becomes: the one chosen
/// for it, the one of its name, or the one that answers to its name.
pub(super) fn match_pins(
    source: &PartPins<'_>,
    target: &PartPins<'_>,
    choices: &[(String, String)],
) -> Vec<Option<(usize, SchematicReplacementMappingStatus)>> {
    let mut matches = vec![None; source.terminals.len()];
    let mut taken = vec![false; target.terminals.len()];
    for (from, to) in choices {
        let from = source.terminals.iter().position(|pin| is_named(pin, from));
        let to = target.terminals.iter().position(|pin| is_named(pin, to));
        if let (Some(from), Some(to)) = (from, to)
            && matches[from].is_none()
            && !std::mem::replace(&mut taken[to], true)
        {
            matches[from] = Some((to, SchematicReplacementMappingStatus::Chosen));
        }
    }
    for status in [
        SchematicReplacementMappingStatus::Exact,
        SchematicReplacementMappingStatus::Alias,
    ] {
        for (index, pin) in source.terminals.iter().enumerate() {
            if matches[index].is_some() {
                continue;
            }
            let found = target.terminals.iter().enumerate().position(|(at, other)| {
                let named = match status {
                    SchematicReplacementMappingStatus::Alias => other
                        .aliases()
                        .iter()
                        .any(|alias| alias.trim().eq_ignore_ascii_case(pin.name().trim())),
                    _ => is_named(other, pin.name()),
                };
                named && !taken[at] && !source.differs(index, target, at)
            });
            if let Some(at) = found {
                taken[at] = true;
                matches[index] = Some((at, status));
            }
        }
    }
    matches
}

/// The wired pins that no name places, and the new part's pins they may
/// take.
#[derive(Default)]
pub(super) struct OpenPins {
    /// Each wired pin to place, with what it does.
    wired: Vec<(String, Option<PinRole>)>,
    /// Each pin that can be taken, with what it does.
    free: Vec<(String, Option<PinRole>)>,
}

impl OpenPins {
    /// The open pins of one replaced part, `wired` telling its wired pins.
    pub(super) fn of(
        source: &PartPins<'_>,
        target: &PartPins<'_>,
        wired: impl Fn(&SchematicReplacementTerminal) -> bool,
    ) -> Self {
        let matches = match_pins(source, target, &[]);
        let mut held = vec![false; target.terminals.len()];
        let mut open = Self::default();
        for (index, pin) in source.terminals.iter().enumerate() {
            match matches[index] {
                _ if !wired(pin) => {}
                Some((at, _)) => held[at] = true,
                None => open
                    .wired
                    .push((pin.name().to_owned(), source.roles[index])),
            }
        }
        // A pin only an unwired one's name asks for is free: nothing is lost
        // by leaving the unwired one out.
        open.free = target
            .terminals
            .iter()
            .zip(&target.roles)
            .zip(held)
            .filter(|(_, held)| !held)
            .map(|((pin, role), _)| (pin.name().to_owned(), *role))
            .collect();
        open
    }

    /// The open pins of two parts replaced alike: every wired pin either has
    /// to place, and the pins both have free.
    pub(super) fn and(mut self, other: Self) -> Self {
        for pin in other.wired {
            if !self.wired.iter().any(|(name, _)| same_pin(name, &pin.0)) {
                self.wired.push(pin);
            }
        }
        self.free
            .retain(|(name, _)| other.free.iter().any(|(free, _)| same_pin(name, free)));
        self
    }

    pub(super) fn free(self) -> Vec<String> {
        self.free.into_iter().map(|(name, _)| name).collect()
    }

    /// A free pin for every wired one: the one in `chosen`, else the first
    /// that does the same, else the first that is left.
    pub(super) fn place(
        &self,
        chosen: &[(String, String)],
    ) -> Result<Vec<(String, String)>, SchematicReplacementError> {
        let mut left = self.free.iter().collect::<Vec<_>>();
        let mut placed = vec![None; self.wired.len()];
        for pass in 0..3 {
            for ((name, role), place) in self.wired.iter().zip(&mut placed) {
                if place.is_some() {
                    continue;
                }
                let found = left.iter().position(|(free, free_role)| match pass {
                    0 => chosen
                        .iter()
                        .any(|(from, to)| same_pin(from, name) && same_pin(to, free)),
                    1 => role.is_some() && role == free_role,
                    _ => true,
                });
                *place = found.map(|at| left.remove(at).0.clone());
            }
        }
        self.wired
            .iter()
            .zip(placed)
            .map(|((name, _), place)| match place {
                Some(place) => Ok((name.clone(), place)),
                None => Err(SchematicReplacementError::UnmappedConnectedTerminal {
                    terminal: name.clone(),
                }),
            })
            .collect()
    }
}

fn same_pin(one: &str, two: &str) -> bool {
    one.trim().eq_ignore_ascii_case(two.trim())
}
