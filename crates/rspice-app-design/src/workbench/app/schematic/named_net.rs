//! Stable, fail-closed identity for commands that target a logical named net.
//!
//! A conductor does not own a durable object ID of its own. Its stable editing
//! authority is therefore the exact set of authored net labels and interface
//! ports that name it. An off-sheet connector stands for the net it carries.
//! Commands capture those objects by value and publish one guarded undo
//! transaction; anonymous, ground-owned, stale, or ambiguous conductor
//! selections are never guessed into an editable target.

pub use crate::state::named_net::{
    NamedNetTarget, apply_named_net_rename, validate_named_net_rename,
};
use crate::state::named_net::{NetMembership, label_names_net, net_name_eq};
use crate::state::{Bus, BusDeclaration, ComponentType, NetLabel, SchematicState};
use rspice_design::connectivity::summary::{DesignNet, NetClass};
use rspice_design::schematic::document::SchematicDocument;
use rspice_design::schematic::ground_names::is_ground_reference;
use rspice_schematic_editor::object_properties::{counted, listed};
use rspice_schematic_editor::view::design_view::object_is_on_active_sheet;

use crate::workbench::app_state::Model;
use crate::workbench::app_state::design_history::RenameReach;

/// Resolve a wire/segment/vertex-only selection, one selected interface port
/// or one selected off-sheet connector to exactly one authored, non-ground net.
pub fn selected_named_net_target(model: &Model) -> Option<NamedNetTarget> {
    let selection = &model.schematic.session.editor.selection;
    if let Some(id) = selection.single_net_label() {
        let mut labels = model.schematic.document().net_labels.iter();
        let label = labels.find(|label| label.id == id)?;
        return (label.kind.is_off_sheet() && !is_ground_reference(&label.name))
            .then(|| connector_target(model, label))
            .flatten();
    }
    let selected_port = selection.single_component().and_then(|id| {
        model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == id && component.kind == ComponentType::Port)
    });
    let wire_ids = if selected_port.is_none() {
        if !wire_geometry_only(model) {
            return None;
        }
        let mut ids = selection.all_selected_wire_ids();
        ids.sort_unstable();
        ids.dedup();
        ids
    } else {
        Vec::new()
    };

    // The naming authority for a conductor is the net the configured design
    // gives it. A design that does not resolve has no such net, which lands in
    // the same place as an ambiguous selection: no editable target, so the
    // rename commands are unavailable rather than acting on a name the run
    // would not use.
    let projection = model
        .workspace
        .design_projection(
            &model.library_manager,
            &model.workspace.content.active_view,
            &model.schematic,
        )
        .ok()?;
    let nets = rspice_design::connectivity::summary::projection_nets(
        model.library_manager.catalog(),
        &projection,
        &model.workspace.content.active_view.key(),
    );
    let net = if let Some(port) = selected_port {
        let port = port.port_spec()?;
        exactly_one(
            nets.iter()
                .filter(|net| net.is_port() && net_name_eq(&net.name, &port.name)),
        )?
    } else {
        resolve_wire_net(&nets, &wire_ids)?
    };
    if !net.authored_name || net.class == NetClass::Ground || net.name == "0" {
        return None;
    }

    let mut net_wires = net.wire_ids.clone();
    net_wires.sort_unstable();
    net_wires.dedup();
    let document = model.schematic.document();
    let sheets = model.active_sheet_catalog();
    let membership = NetMembership::resolve(document, sheets, &net_wires, selected_port);
    capture_target(document, &net.name, &membership, net_wires)
}

/// The net a picked off-sheet connector carries. Its name is all that joins it
/// to the connectors on the other sheets, so another name for the one picked
/// alone would take this sheet off the net.
fn connector_target(model: &Model, connector: &NetLabel) -> Option<NamedNetTarget> {
    let document = model.schematic.document();
    let membership = NetMembership::of_label(document, model.active_sheet_catalog(), connector);
    let mut wires = membership.wires().to_vec();
    wires.sort_unstable();
    wires.dedup();
    capture_target(document, &connector.name, &membership, wires)
}

/// What else takes the new name of `net`, for the form that asks for it;
/// `None` when nothing beyond its labels and ports reads the net.
pub(crate) fn named_net_rename_reach(model: &Model, net: &NamedNetTarget) -> Option<String> {
    let sheets = model.active_sheet_catalog();
    rename_reach(model, &net.name, &|schematic, name| {
        apply_named_net_rename(schematic, sheets, net.clone(), name)
    })
}

/// [`named_net_rename_reach`] of the net one label names.
pub(crate) fn net_label_rename_reach(model: &Model, label: &NetLabel) -> Option<String> {
    rename_reach(model, &label.name, &|schematic, name| {
        schematic.rename_net_label(label.clone(), name)
    })
}

/// [`named_net_rename_reach`] of the nets of a bus.
pub(crate) fn bus_rename_reach(model: &Model, bus: &Bus) -> Option<String> {
    let old = bus.declaration.as_ref()?;
    let on_sheet = |id| object_is_on_active_sheet(model.active_sheet_catalog(), id);
    rename_reach(model, &old.name, &|schematic, name| {
        BusDeclaration::new(name, old.msb, old.lsb, old.notation)
            .and_then(|renamed| schematic.edit_bus_properties(bus, Some(renamed), &on_sheet))
            .map_err(|error| error.to_string())
    })
}

/// What `rename` carries a new name to. The places that read a net are the
/// same whatever its new name is, so they are asked for with one that no net
/// of the drawing has.
fn rename_reach(
    model: &Model,
    name: &str,
    rename: &dyn Fn(&mut SchematicState, String) -> Result<bool, String>,
) -> Option<String> {
    let base = name.trim_end_matches('!');
    let global = &name[base.len()..];
    let document = model.schematic.document();
    let candidate = (1..)
        .map(|number| format!("{base}_{number}{global}"))
        .find(|candidate| {
            let labels = document.net_labels.iter().map(|label| label.name.as_str());
            let ports = document.components.iter().map(|part| part.value.as_str());
            !labels
                .chain(ports)
                .any(|taken| net_name_eq(taken, candidate))
        })?;
    let reach = model
        .net_rename_reach(&|schematic| rename(schematic, candidate.clone()))
        .ok()?;
    places(reach).map(|places| format!("The new name also goes into {places}."))
}

/// The places of `reach`, as a sentence lists them.
fn places(reach: RenameReach) -> Option<String> {
    let mut places = vec![
        counted(reach.saved_outputs, "saved output", "saved outputs"),
        counted(reach.test_fields, "test setting", "test settings"),
        counted(reach.probes, "probe", "probes"),
        counted(reach.directives, "directive", "directives"),
    ];
    if reach.parts.len() > 3 {
        places.push(Some(format!("{} parts", reach.parts.len())));
    } else {
        places.extend(reach.parts.into_iter().map(Some));
    }
    listed(places)
}

fn wire_geometry_only(model: &Model) -> bool {
    let selection = &model.schematic.session.editor.selection;
    selection.has_any_wire_selection()
        && selection.components.is_empty()
        && selection.junctions.is_empty()
        && selection.buses.is_empty()
        && selection.bus_taps.is_empty()
        && selection.net_labels.is_empty()
        && selection.design_notes.is_empty()
        && selection.documentation_shapes.is_empty()
        && selection.probes.is_empty()
}

fn resolve_wire_net<'a>(nets: &'a [DesignNet], wire_ids: &[u64]) -> Option<&'a DesignNet> {
    let mut resolved_index = None;
    for wire_id in wire_ids {
        let mut matches = nets
            .iter()
            .enumerate()
            .filter(|(_, net)| net.wire_ids.contains(wire_id));
        let (index, _) = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        match resolved_index {
            Some(existing) if existing != index => return None,
            Some(_) => {}
            None => resolved_index = Some(index),
        }
    }
    resolved_index.and_then(|index| nets.get(index))
}

/// What names the net of `membership`, called `name`: every label and port on
/// it. A net without a wire is told by its name, for no wire leads to it.
fn capture_target(
    document: &SchematicDocument,
    name: &str,
    membership: &NetMembership,
    wire_ids: Vec<u64>,
) -> Option<NamedNetTarget> {
    let by_name = wire_ids.is_empty();
    let mut labels = (document.net_labels.iter())
        .filter(|label| membership.holds_label(label) || (by_name && label_names_net(label, name)))
        .cloned()
        .collect::<Vec<_>>();
    labels.sort_by_key(|label| label.id);
    let mut ports = (document.components.iter())
        .filter(|component| component.kind == ComponentType::Port)
        .filter(|component| {
            let named = component.port_spec();
            membership.holds_port(component)
                || (by_name && named.is_some_and(|port| net_name_eq(&port.name, name)))
        })
        .cloned()
        .collect::<Vec<_>>();
    ports.sort_by_key(|port| port.id);
    (!labels.is_empty() || !ports.is_empty()).then(|| NamedNetTarget {
        name: name.to_owned(),
        labels,
        ports,
        wire_ids,
    })
}

fn exactly_one<'a>(mut values: impl Iterator<Item = &'a DesignNet>) -> Option<&'a DesignNet> {
    let value = values.next()?;
    values.next().is_none().then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Component, ComponentType, NetLabel, Point, Wire};
    use crate::workbench::design::test_host::DesignTestHost;

    fn named_wire_state(name: &str) -> DesignTestHost {
        let mut state = DesignTestHost::default();
        state
            .model
            .schematic
            .document_mut_for_test()
            .wires
            .push(Wire::new(11, vec![Point::new(0, 0), Point::new(40, 0)]));
        state
            .model
            .schematic
            .document_mut_for_test()
            .net_labels
            .push(NetLabel::new(21, Point::new(20, 0), name));
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_wire(11);
        state
    }

    #[test]
    fn wire_geometry_resolves_one_stable_named_net_and_renames_atomically() {
        let mut state = named_wire_state("sense");
        let target = selected_named_net_target(&state.model).expect("named wire target");
        assert_eq!(target.name, "sense");
        assert_eq!(
            target
                .labels
                .iter()
                .map(|label| label.id)
                .collect::<Vec<_>>(),
            [21]
        );
        assert!(target.ports.is_empty());

        assert!(
            apply_named_net_rename(
                &mut state.model.schematic,
                None,
                target,
                "sense_p".to_owned()
            )
            .unwrap()
        );
        assert_eq!(state.model.schematic.document().net_labels[0].id, 21);
        assert_eq!(
            state.model.schematic.document().net_labels[0].name,
            "sense_p"
        );
        assert!(state.model.schematic.undo());
        assert_eq!(state.model.schematic.document().net_labels[0].name, "sense");
        assert!(
            !state.model.schematic.undo(),
            "rename must be exactly one undo step"
        );
    }

    /// A supply symbol and a plain label of one name are two nets, so a new
    /// name for the label's leaves the symbol as it is.
    #[test]
    fn a_local_net_is_renamed_without_the_supply_symbol_of_its_name() {
        use rspice_design::schematic::net_label::SupplyGlyph;
        let mut state = named_wire_state("VDD");
        let document = state.model.schematic.document_mut_for_test();
        let ends = [Point::new(0, 80), Point::new(40, 80)];
        document.wires.push(Wire::new(12, ends.to_vec()));
        let supply = NetLabel::supply(22, ends[0], "VDD", SupplyGlyph::Bar);
        document.net_labels.push(supply);

        let target = selected_named_net_target(&state.model).expect("the label's net");
        let named = target.labels.iter().map(|label| label.id);
        assert_eq!(named.collect::<Vec<_>>(), [21]);
        let schematic = &mut state.model.schematic;
        assert!(apply_named_net_rename(schematic, None, target, "sense".to_owned()).unwrap());
        let labels = &schematic.document().net_labels;
        assert_eq!([&labels[0].name, &labels[1].name], ["sense", "VDD"]);
    }

    /// The sheets share their coordinates: a wire of the second sheet ends
    /// where a wire of the first runs. Renaming its net leaves the first
    /// sheet's net alone, and the netlist keeps the two apart.
    #[test]
    fn a_net_is_renamed_without_what_another_sheet_draws_in_its_place() {
        let mut state = DesignTestHost::default();
        let rail = [Point::new(300, 300), Point::new(500, 300)];
        let (tee, end) = (Point::new(400, 300), Point::new(400, 400));
        let document = state.model.schematic.document_mut_for_test();
        document.wires.push(Wire::new(11, rail.to_vec()));
        document.wires.push(Wire::new(12, vec![tee, end]));
        document.net_labels.push(NetLabel::new(21, rail[0], "vdd"));
        document.net_labels.push(NetLabel::new(22, end, "sig"));
        state.move_to_a_second_sheet(&[12, 22]);
        let selection = &mut state.model.schematic.session.editor.selection;
        selection.select_only_wire(12);

        let target = selected_named_net_target(&state.model).expect("the net");
        let named = target.labels.iter().map(|label| label.id);
        assert_eq!(named.collect::<Vec<_>>(), [22]);
        let sheets = state.model.active_sheet_catalog().cloned();
        let schematic = &mut state.model.schematic;
        let name = "clk".to_owned();
        assert!(apply_named_net_rename(schematic, sheets.as_ref(), target, name).unwrap());
        let labels = &schematic.document().net_labels;
        assert_eq!([&labels[0].name, &labels[1].name], ["vdd", "clk"]);

        // A supply's wire is not reached from a wire with no name.
        let document = state.model.schematic.document_mut_for_test();
        document.net_labels.retain(|label| label.id == 21);
        state.sync_active_schematic_to_workspace();
        assert!(selected_named_net_target(&state.model).is_none());
    }

    /// The form says what else takes the net's new name, and says nothing
    /// while another label keeps the old one, for then nothing else follows.
    #[test]
    fn a_net_says_what_else_takes_its_new_name() {
        let mut state = named_wire_state("sense");
        let plan_id = crate::product::SimulationPlanId::new();
        let output = |expression: &str| {
            crate::state::SavedOutput::new(
                expression,
                expression,
                crate::state::SavedOutputCompatibility::AllCompatibleAnalyses,
            )
            .expect("a saved output")
        };
        state.model.workspace.content.simulation_plan_payloads.push(
            crate::state::SimulationPlanPayloadRecord {
                plan_id,
                payload: crate::state::SimulationPlanPayload {
                    saved_outputs: ["V(sense)", "2*V(SENSE)", "V(other)"].map(output).to_vec(),
                    ..Default::default()
                },
            },
        );
        let drawing = state.model.schematic.document_mut_for_test();
        drawing.components.push(
            Component::new(31, ComponentType::BehavioralSource, Point::new(400, 400))
                .with_name_value("B1", "V=2*V(sense)"),
        );
        let target = selected_named_net_target(&state.model).expect("named wire target");
        let label = state.model.schematic.document().net_labels[0].clone();
        let says = Some("The new name also goes into 2 saved outputs and B1.".to_owned());
        assert_eq!(named_net_rename_reach(&state.model, &target), says);
        assert_eq!(net_label_rename_reach(&state.model, &label), says);

        let twin = NetLabel::new(22, Point::new(200, 200), "sense");
        let drawing = state.model.schematic.document_mut_for_test();
        drawing.net_labels.push(twin);
        assert_eq!(net_label_rename_reach(&state.model, &label), None);
    }

    /// Two drawn groups one name joins are one node in the deck, so the rename
    /// authority is every label that names it. Renaming from either group
    /// retargets the whole net rather than leaving a same-named twin behind
    /// that would silently re-merge under the old name.
    #[test]
    fn renaming_one_group_renames_the_net_the_deck_actually_has() {
        let mut state = DesignTestHost::default();
        state
            .model
            .schematic
            .document_mut_for_test()
            .wires
            .push(Wire::new(11, vec![Point::new(0, 0), Point::new(40, 0)]));
        state
            .model
            .schematic
            .document_mut_for_test()
            .wires
            .push(Wire::new(12, vec![Point::new(0, 100), Point::new(40, 100)]));
        state
            .model
            .schematic
            .document_mut_for_test()
            .net_labels
            .push(NetLabel::new(21, Point::new(20, 0), "VDD"));
        state
            .model
            .schematic
            .document_mut_for_test()
            .net_labels
            .push(NetLabel::new(22, Point::new(20, 100), "VDD"));
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_wire(11);

        let target = selected_named_net_target(&state.model).expect("named wire target");
        assert_eq!(target.name, "VDD");
        assert_eq!(target.wire_ids, [11, 12]);
        assert_eq!(
            target
                .labels
                .iter()
                .map(|label| label.id)
                .collect::<Vec<_>>(),
            [21, 22],
            "both groups' labels name the one net the deck emits"
        );

        assert!(
            apply_named_net_rename(
                &mut state.model.schematic,
                None,
                target,
                "VDD_CORE".to_owned()
            )
            .unwrap()
        );
        assert!(
            state
                .model
                .schematic
                .document()
                .net_labels
                .iter()
                .all(|label| label.name == "VDD_CORE"),
            "a rename that left one group behind would mint a second net"
        );
        assert!(state.model.schematic.undo());
        assert!(
            state
                .model
                .schematic
                .document()
                .net_labels
                .iter()
                .all(|label| label.name == "VDD"),
            "the whole rename is exactly one undo step"
        );
    }

    #[test]
    fn unnamed_and_multi_net_wire_selections_fail_closed() {
        let mut state = DesignTestHost::default();
        state
            .model
            .schematic
            .document_mut_for_test()
            .wires
            .push(Wire::new(1, vec![Point::new(0, 0), Point::new(10, 0)]));
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_wire(1);
        assert!(selected_named_net_target(&state.model).is_none());

        state
            .model
            .schematic
            .document_mut_for_test()
            .wires
            .push(Wire::new(2, vec![Point::new(0, 20), Point::new(10, 20)]));
        state
            .model
            .schematic
            .document_mut_for_test()
            .net_labels
            .push(NetLabel::new(10, Point::new(5, 0), "a"));
        state
            .model
            .schematic
            .document_mut_for_test()
            .net_labels
            .push(NetLabel::new(11, Point::new(5, 20), "b"));
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_wire(1);
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_wire(2);
        assert!(selected_named_net_target(&state.model).is_none());
    }

    #[test]
    fn selected_interface_port_renames_its_logical_net_not_reference_designator() {
        let mut state = DesignTestHost::default();
        state
            .model
            .schematic
            .document_mut_for_test()
            .wires
            .push(Wire::new(3, vec![Point::new(0, 0), Point::new(20, 0)]));
        let mut port =
            Component::new(31, ComponentType::Port, Point::new(0, 0)).with_name_value("P31", "VIN");
        port.params = "dir=in".to_owned();
        state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .push(port);
        state
            .model
            .schematic
            .document_mut_for_test()
            .net_labels
            .push(NetLabel::new(32, Point::new(10, 0), "VIN"));
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_component(31);

        let target = selected_named_net_target(&state.model).expect("selected port net target");
        assert_eq!(
            target.ports.iter().map(|port| port.id).collect::<Vec<_>>(),
            [31]
        );
        assert_eq!(
            target
                .labels
                .iter()
                .map(|label| label.id)
                .collect::<Vec<_>>(),
            [32]
        );
        assert!(
            apply_named_net_rename(
                &mut state.model.schematic,
                None,
                target,
                "VIN_SENSE".to_owned()
            )
            .unwrap()
        );
        assert_eq!(state.model.schematic.document().components[0].name, "P31");
        assert_eq!(
            state.model.schematic.document().components[0].value,
            "VIN_SENSE"
        );
        assert_eq!(
            state.model.schematic.document().net_labels[0].name,
            "VIN_SENSE"
        );
    }

    #[test]
    fn stale_authority_and_existing_net_name_are_rejected_without_mutation() {
        let mut state = named_wire_state("sense");
        let target = selected_named_net_target(&state.model).expect("named wire target");
        state.model.schematic.document_mut_for_test().net_labels[0].name =
            "changed_elsewhere".to_owned();
        assert!(
            apply_named_net_rename(
                &mut state.model.schematic,
                None,
                target,
                "sense_p".to_owned()
            )
            .is_err()
        );
        assert_eq!(
            state.model.schematic.document().net_labels[0].name,
            "changed_elsewhere"
        );
        assert!(!state.model.schematic.can_undo());

        let state = {
            let mut state = named_wire_state("sense");
            state
                .model
                .schematic
                .document_mut_for_test()
                .wires
                .push(Wire::new(12, vec![Point::new(0, 20), Point::new(40, 20)]));
            state
                .model
                .schematic
                .document_mut_for_test()
                .net_labels
                .push(NetLabel::new(22, Point::new(20, 20), "taken"));
            state
        };
        let target = selected_named_net_target(&state.model).expect("named wire target");
        assert!(validate_named_net_rename(&state.model.schematic, None, &target, "taken").is_err());
    }
}
