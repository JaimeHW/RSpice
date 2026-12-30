//! What an edit of one drawing renames in it: its instances and its nets.

use std::cell::LazyCell;
use std::collections::{BTreeMap, HashSet};

use rspice_design_model::design_management::SheetCatalog;
use rspice_vocabulary::hierarchy_path::InstancePath;

use crate::connectivity::{DrawnNets, deck_bit_name, display_bit_name, extract_drawing};
use crate::schematic::bus::BusDeclaration;
use crate::schematic::component::Component;
use crate::schematic::component_type::ComponentType;
use crate::schematic::document::SchematicDocument;
use crate::schematic::ground_names::is_ground_reference;
use crate::schematic::net_label::NetLabel;

/// A net as the drawings name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct NetName {
    pub(super) text: String,
    /// The whole design shares it, whichever cell view writes it.
    pub(super) global: bool,
}

impl NetName {
    fn new(text: &str) -> Self {
        let text = text.trim().to_owned();
        Self {
            global: text.ends_with('!'),
            text,
        }
    }

    fn of_label(label: &NetLabel) -> Self {
        match label.global_declaration() {
            Some(global) => Self::new(&global),
            None => Self::new(&label.name),
        }
    }

    fn key(&self) -> String {
        self.text.to_ascii_lowercase()
    }
}

/// An instance under another name, as it is drawn and as the deck writes it.
#[derive(Debug, Clone)]
struct RenamedPart {
    drawn: (String, String),
    written: (String, String),
}

/// The instances and nets an edit of one drawing gives another name. An
/// instance the edited drawing lacks was removed by the edit (a sheet's copy
/// undone, a sheet deleted with its objects redone), so nothing renames to it.
#[derive(Debug, Clone, Default)]
pub struct DrawingRenames {
    parts: Vec<RenamedPart>,
    nets: Vec<(NetName, NetName)>,
}

impl DrawingRenames {
    /// What an edit of a drawing with these `sheets` made of `before`.
    #[must_use]
    pub fn between(
        before: &SchematicDocument,
        after: &SchematicDocument,
        sheets: Option<&SheetCatalog>,
    ) -> Self {
        let edited = by_id(&after.components);
        // Hierarchy resolution names placements by their authored instance
        // names. Primitive current probes instead name the elements the deck
        // writes.
        let written = |component: &Component| {
            if component.kind == ComponentType::CellInstance {
                component.name.clone()
            } else {
                component.written_element_name()
            }
        };
        let parts = (before.components.iter())
            .filter_map(|component| {
                let candidate = edited.get(&component.id)?;
                let renamed =
                    component.name != candidate.name && !component.kind.spice_prefix().is_empty();
                renamed.then(|| RenamedPart {
                    drawn: (component.name.clone(), candidate.name.clone()),
                    written: (written(component), written(candidate)),
                })
            })
            .collect();
        Self {
            parts,
            nets: renamed_nets(before, after, sheets),
        }
    }

    #[must_use]
    pub fn rename_a_part(&self) -> bool {
        !self.parts.is_empty()
    }

    #[must_use]
    pub fn rename_a_net(&self) -> bool {
        !self.nets.is_empty()
    }

    #[must_use]
    pub fn rename_a_global(&self) -> bool {
        self.nets.iter().any(|(old, _)| old.global)
    }

    /// Leave alone the globals `standing` holds, in lower case: another
    /// drawing still writes them, so what reads one still reads that net.
    pub fn keep_globals(&mut self, standing: &HashSet<String>) {
        self.nets
            .retain(|(old, _)| !old.global || !standing.contains(&old.key()));
    }

    /// Each renamed instance below `parent`, by the names the deck writes
    /// when `written`, else as drawn.
    pub(super) fn instances(
        &self,
        parent: &InstancePath,
        written: bool,
        paths: &mut Vec<(InstancePath, InstancePath)>,
    ) -> Result<(), String> {
        for part in &self.parts {
            let (from, to) = if written { &part.written } else { &part.drawn };
            paths.push((
                parent.child(from).map_err(|error| error.to_string())?,
                parent.child(to).map_err(|error| error.to_string())?,
            ));
        }
        Ok(())
    }

    pub(super) fn nets(&self) -> &[(NetName, NetName)] {
        &self.nets
    }
}

/// Every global the drawing writes on a net, in lower case.
pub fn written_globals(document: &SchematicDocument) -> impl Iterator<Item = String> + '_ {
    written_nets(document)
        .filter(|name| name.global)
        .map(|name| name.key())
}

fn by_id(components: &[Component]) -> BTreeMap<u64, &Component> {
    components
        .iter()
        .map(|component| (component.id, component))
        .collect()
}

/// The nets `name` stands for: the one it names, or each bit of the vector it
/// declares, as the deck and as the drawing writes a bit.
fn conductors(name: &str) -> Vec<NetName> {
    let Ok(vector) = BusDeclaration::parse(name) else {
        return vec![NetName::new(name)];
    };
    let bits = vector.members().into_iter();
    bits.flat_map(|bit| spellings(&vector, bit.index)).collect()
}

/// A bit of `vector`, as the deck and as the drawing writes it.
fn spellings(vector: &BusDeclaration, index: u32) -> [NetName; 2] {
    let written = deck_bit_name(&vector.name, index);
    let drawn = display_bit_name(&written, vector.notation).unwrap_or_else(|| written.clone());
    [NetName::new(&written), NetName::new(&drawn)]
}

/// Every name the drawing gives a net: by a label, a port, a pin that joins
/// a net by its name, and a bus.
fn written_nets(document: &SchematicDocument) -> impl Iterator<Item = NetName> + '_ {
    let labels = document.net_labels.iter().map(NetName::of_label);
    let ports = (document.components.iter())
        .filter(|component| component.kind == ComponentType::Port)
        .flat_map(|port| conductors(&port.value));
    let pins = (document.components.iter())
        .flat_map(Component::pin_net_declarations)
        .map(|name| NetName::new(&name));
    let buses = (document.buses.iter())
        .filter_map(|bus| bus.declaration.as_ref())
        .flat_map(|vector| conductors(&vector.to_string()));
    labels.chain(ports).chain(pins).chain(buses)
}

/// The nets `after` calls otherwise than `before`. A name that still stands
/// on another net, or that now stands on a net which was another's, is none:
/// what reads it cannot follow without reading another net.
fn renamed_nets(
    before: &SchematicDocument,
    after: &SchematicDocument,
    sheets: Option<&SheetCatalog>,
) -> Vec<(NetName, NetName)> {
    let mut moved = Vec::<(NetName, NetName)>::new();
    let mut record = |old: NetName, new: NetName| {
        let named = |name: &NetName| !name.text.is_empty() && !is_ground_reference(&name.text);
        if named(&old)
            && named(&new)
            && old.key() != new.key()
            && !moved.contains(&(old.clone(), new.clone()))
        {
            moved.push((old, new));
        }
    };
    let labels: BTreeMap<_, _> = (after.net_labels.iter())
        .map(|label| (label.id, label))
        .collect();
    for label in &before.net_labels {
        if let Some(edited) = labels.get(&label.id) {
            record(NetName::of_label(label), NetName::of_label(edited));
        }
    }
    // A port and a bus may each name a vector, whose bits keep their numbers.
    let ports = by_id(&after.components);
    let ports = (before.components.iter())
        .filter(|port| port.kind == ComponentType::Port)
        .filter_map(|port| Some((port.value.clone(), ports.get(&port.id)?.value.clone())));
    let buses: BTreeMap<_, _> = after.buses.iter().map(|bus| (bus.id, bus)).collect();
    let buses = before.buses.iter().filter_map(|bus| {
        let edited = buses.get(&bus.id)?.declaration.as_ref()?;
        Some((bus.declaration.as_ref()?.to_string(), edited.to_string()))
    });
    for (old, new) in ports.chain(buses).filter(|(old, new)| old != new) {
        match (BusDeclaration::parse(&old), BusDeclaration::parse(&new)) {
            (Ok(old), Ok(new)) => {
                let kept = old.members().into_iter().map(|bit| bit.index);
                for index in kept.filter(|index| new.contains_index(*index)) {
                    let renamed = spellings(&old, index)
                        .into_iter()
                        .zip(spellings(&new, index));
                    renamed.for_each(|(old, new)| record(old, new));
                }
            }
            (Err(_), Err(_)) => record(NetName::new(&old), NetName::new(&new)),
            _ => {}
        }
    }
    if moved.is_empty() {
        return moved;
    }

    let keys = |document| written_nets(document).map(|name| name.key());
    let stands = keys(after).collect::<HashSet<_>>();
    moved.retain(|(old, _)| !stands.contains(&old.key()));
    let one_net = |nets: &DrawnNets, one: &NetName, other: &NetName| {
        let net = nets.named(&one.text);
        net.is_some() && net == nets.named(&other.text)
    };
    let nets_before = LazyCell::new(|| extract_drawing(before, sheets));
    let nets_after = LazyCell::new(|| extract_drawing(after, sheets));
    let stood = keys(before).collect::<HashSet<_>>();
    moved.retain(|(old, new)| !stood.contains(&new.key()) || one_net(&nets_before, old, new));
    // One net may lose several names to one, or one name to several: Undo
    // gives back each label the name it had.
    let clash = |at: usize| {
        let (old, new) = &moved[at];
        moved.iter().enumerate().any(|(other, (from, to))| {
            other != at
                && (from.key() == old.key() && !one_net(&nets_after, new, to)
                    || to.key() == new.key() && !one_net(&nets_before, old, from))
        })
    };
    let clashes = (0..moved.len()).map(clash).collect::<Vec<_>>();
    let mut clashes = clashes.into_iter();
    moved.retain(|_| !clashes.next().unwrap_or_default());
    let mut known = HashSet::new();
    moved.retain(|(old, _)| known.insert(old.key()));
    moved
}
