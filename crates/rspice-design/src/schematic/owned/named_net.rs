//! Captured named-net authority, validation and atomic document-local rename.

use super::super::{
    bus::BusMember, bus_edit::bus_of_bit, component::Component, component_type::ComponentType,
    document::SchematicDocument, net_label::NetLabel,
};
use super::{DocumentEdit, Schematic};
use crate::connectivity::{DrawnNets, deck_bit_name, extract_drawing};
use rspice_design_model::design_management::SheetCatalog;
use std::collections::HashSet;

/// Membership in the one net a rename targets, decided by the one extraction.
///
/// Which conductors, labels and interface ports form a net is answered in
/// exactly one place. Capturing the naming authority and re-checking it before
/// the write both read this, so the two can never disagree about which objects
/// name the conductor — and neither can disagree with the deck.
pub struct NetMembership {
    nets: DrawnNets,
    net: Option<usize>,
}

impl NetMembership {
    /// Resolve the net that owns `wire_ids`, falling back to `ports` for a net
    /// whose only geometry is a terminal an interface port stands on.
    pub fn resolve<'a>(
        schematic: &SchematicDocument,
        sheets: Option<&SheetCatalog>,
        wire_ids: &[u64],
        ports: impl IntoIterator<Item = &'a Component>,
    ) -> Self {
        let nets = extract_drawing(schematic, sheets);
        let net = wire_ids
            .iter()
            .find_map(|wire| nets.of_wire(*wire))
            .or_else(|| ports.into_iter().find_map(|port| nets.of_port(port)));
        Self { nets, net }
    }

    /// Resolve the net that `label` stands on.
    pub fn of_label(
        schematic: &SchematicDocument,
        sheets: Option<&SheetCatalog>,
        label: &NetLabel,
    ) -> Self {
        let nets = extract_drawing(schematic, sheets);
        let net = nets.of_label(label);
        Self { nets, net }
    }

    /// The wires of the net.
    pub fn wires(&self) -> &[u64] {
        self.net.map_or(&[], |net| self.nets.wires(net))
    }

    pub fn holds_label(&self, label: &NetLabel) -> bool {
        self.net.is_some() && self.nets.of_label(label) == self.net
    }

    pub fn holds_port(&self, port: &Component) -> bool {
        self.net.is_some() && self.nets.of_port(port) == self.net
    }
}

/// Exact naming authority captured for one logical named net.
#[derive(Debug, Clone, PartialEq)]
pub struct NamedNetTarget {
    pub name: String,
    pub labels: Vec<NetLabel>,
    pub ports: Vec<Component>,
    pub wire_ids: Vec<u64>,
}

impl NamedNetTarget {
    pub fn authority_count(&self) -> usize {
        self.labels.len() + self.ports.len()
    }
}

/// Two authored names denote one net when the netlister would join them, and
/// it folds ASCII case whatever the document's naming policy says — the deck is
/// case-insensitive. The policy is an authoring-syntax rule, so it decides which
/// characters a rename may contain, never which conductor is being renamed.
pub fn net_name_eq(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
}

/// Whether `label` puts the net it stands on at the node `name`: a supply
/// symbol's is the global one, its name with a `!`, and not the local net a
/// plain label of that name makes.
pub fn label_names_net(label: &NetLabel, name: &str) -> bool {
    let global = label.global_declaration();
    net_name_eq(global.as_deref().unwrap_or(&label.name), name)
}

/// Validate a captured target and candidate name without changing the design.
pub fn validate_named_net_rename(
    schematic: &SchematicDocument,
    sheets: Option<&SheetCatalog>,
    target: &NamedNetTarget,
    candidate: &str,
) -> Result<String, String> {
    if target.authority_count() == 0 || target.name == "0" {
        return Err("The selected conductor has no renameable named-net authority.".to_owned());
    }
    validate_target_is_current(schematic, sheets, target)?;

    let candidate = candidate.trim();
    if candidate.is_empty() {
        return Err("Enter a non-empty net name.".to_owned());
    }
    NetLabel::validate_name(candidate, schematic.document_policy.net_naming)
        .map_err(|reason| format!("Net name: {reason}."))?;
    reject_external_name_collision(schematic, target, candidate)?;
    reject_leaving_a_bus(schematic, sheets, target, candidate)?;
    Ok(candidate.to_owned())
}

/// Refuse a new name that would part the net where it is a bit of a bus. A tap
/// writes the bit's own name onto its wire, and a label elsewhere is on that
/// net only by writing the same name.
fn reject_leaving_a_bus(
    schematic: &SchematicDocument,
    sheets: Option<&SheetCatalog>,
    target: &NamedNetTarget,
    candidate: &str,
) -> Result<(), String> {
    let labels = target.labels.iter();
    let labels = labels.filter(|label| label.global_declaration().is_none());
    let mut names = labels
        .map(|label| label.name.as_str())
        .chain(target.ports.iter().map(|port| port.value.as_str()));
    let Some((bus, index)) = names.find_map(|name| bus_of_bit(&schematic.buses, name)) else {
        return Ok(());
    };
    let mut renamed = schematic.clone();
    write_name(&mut renamed, target, candidate);
    let nets = extract_drawing(&renamed, sheets);
    let bit = nets.named(&deck_bit_name(&bus.name, index));
    if bit.is_none() || bit == nets.named(candidate) {
        return Ok(());
    }
    let bit = BusMember {
        name: bus.name.clone(),
        index,
        notation: bus.notation,
    };
    Err(format!(
        "{bit} is a bit of the bus {}. Rename the bus, or give its tap another bit.",
        bus.name
    ))
}

/// Give each label and port of `target` the name `candidate`. A pin that joins
/// the net by its name keeps its connection.
fn write_name(document: &mut SchematicDocument, target: &NamedNetTarget, candidate: &str) {
    let labels = target.labels.iter().map(|label| label.id);
    let labels = labels.collect::<HashSet<_>>();
    let ports = target.ports.iter().map(|port| port.id);
    let ports = ports.collect::<HashSet<_>>();
    for label in &mut document.net_labels {
        if labels.contains(&label.id) {
            label.name = candidate.to_owned();
        }
    }
    for component in &mut document.components {
        if ports.contains(&component.id) {
            component.value = candidate.to_owned();
        }
        if target.name.ends_with('!') {
            component.rename_pin_net(&target.name, candidate);
        }
    }
}

fn validate_target_is_current(
    schematic: &SchematicDocument,
    sheets: Option<&SheetCatalog>,
    target: &NamedNetTarget,
) -> Result<(), String> {
    let label_ids = target
        .labels
        .iter()
        .map(|label| label.id)
        .collect::<HashSet<_>>();
    let port_ids = target
        .ports
        .iter()
        .map(|port| port.id)
        .collect::<HashSet<_>>();
    for expected in &target.labels {
        let Some(current) = schematic
            .net_labels
            .iter()
            .find(|label| label.id == expected.id)
        else {
            return Err("A naming label on the selected net no longer exists.".to_owned());
        };
        if current != expected {
            return Err("A naming label on the selected net changed while editing.".to_owned());
        }
    }
    for expected in &target.ports {
        let Some(current) = schematic
            .components
            .iter()
            .find(|component| component.id == expected.id)
        else {
            return Err("An interface port naming the selected net no longer exists.".to_owned());
        };
        if current != expected || current.kind != ComponentType::Port {
            return Err(
                "An interface port naming the selected net changed while editing.".to_owned(),
            );
        }
    }
    if target
        .wire_ids
        .iter()
        .any(|id| !schematic.wires.iter().any(|wire| wire.id == *id))
    {
        return Err("The selected conductor geometry changed while editing.".to_owned());
    }
    let membership = NetMembership::resolve(schematic, sheets, &target.wire_ids, &target.ports);
    if schematic.net_labels.iter().any(|label| {
        !label_ids.contains(&label.id)
            && (label_names_net(label, &target.name) || membership.holds_label(label))
    }) {
        return Err("The naming-label set for the selected net changed while editing.".to_owned());
    }
    if schematic.components.iter().any(|component| {
        if component.kind != ComponentType::Port || port_ids.contains(&component.id) {
            return false;
        }
        let names_target = component
            .port_spec()
            .is_some_and(|port| net_name_eq(&port.name, &target.name));
        names_target || membership.holds_port(component)
    }) {
        return Err(
            "The interface-port set for the selected net changed while editing.".to_owned(),
        );
    }
    Ok(())
}

fn reject_external_name_collision(
    schematic: &SchematicDocument,
    target: &NamedNetTarget,
    candidate: &str,
) -> Result<(), String> {
    let label_ids = target
        .labels
        .iter()
        .map(|label| label.id)
        .collect::<HashSet<_>>();
    if schematic
        .net_labels
        .iter()
        .any(|label| !label_ids.contains(&label.id) && net_name_eq(&label.name, candidate))
    {
        return Err(format!(
            "Another logical net is already named `{candidate}`; merging nets is not a rename."
        ));
    }
    let port_ids = target
        .ports
        .iter()
        .map(|port| port.id)
        .collect::<HashSet<_>>();
    if schematic.components.iter().any(|component| {
        !port_ids.contains(&component.id)
            && component
                .port_spec()
                .is_some_and(|port| net_name_eq(&port.name, candidate))
    }) {
        return Err(format!(
            "Another interface port is already named `{candidate}`; merging nets is not a rename."
        ));
    }
    reject_pin_net_collision(schematic, target, candidate)
}

/// Refuse a new name that would join the net to one some part's pins join by
/// themselves, or part it from them: only a global is a net such a pin joins.
fn reject_pin_net_collision(
    schematic: &SchematicDocument,
    target: &NamedNetTarget,
    candidate: &str,
) -> Result<(), String> {
    let rail = |name: &str| name.trim_end_matches('!').to_ascii_lowercase();
    let joined = |name: &str| {
        let pins = schematic.components.iter().flat_map(Component::pin_nets);
        pins.map(|(_, net)| net).any(|net| rail(net) == rail(name))
    };
    let stays_global = candidate.ends_with('!')
        || target
            .labels
            .iter()
            .any(|label| label.kind.supply_glyph().is_some());
    if stays_global && rail(candidate) != rail(&target.name) && joined(candidate) {
        return Err(format!(
            "The pins of a part already join a net named `{candidate}`; merging nets is not a rename."
        ));
    }
    if !stays_global && target.name.ends_with('!') && joined(&target.name) {
        return Err(format!(
            "The pins of a part join `{}` by its name, so its new name has to end in `!` too.",
            target.name
        ));
    }
    Ok(())
}

/// Publish one named-net rename while retaining every label and port ID.
pub fn apply_named_net_rename(
    schematic: &mut Schematic,
    sheets: Option<&SheetCatalog>,
    target: NamedNetTarget,
    candidate: String,
) -> Result<Option<DocumentEdit<()>>, String> {
    let candidate = validate_named_net_rename(&schematic.document, sheets, &target, &candidate)?;
    if target.labels.iter().all(|label| label.name == candidate)
        && target.ports.iter().all(|port| port.value == candidate)
    {
        return Ok(None);
    }
    schematic.begin_operation("rename named net");
    write_name(&mut schematic.document, &target, &candidate);
    schematic.invalidate_topology();
    Ok(Some(DocumentEdit {
        value: (),
        committed: schematic.end_operation(),
    }))
}
