//! Which instances still present an interface their master has moved on from,
//! and the step that brings one up to date.
//!
//! Netlist generation refuses to emit an instance whose record of its
//! master's interface no longer matches. Staleness is decided here by the
//! comparison netlist generation's typed defect uses, so a surface can never
//! offer the update for an instance the deck would still emit, or withhold it
//! from one the deck refuses. A source view's interface (Verilog-A, or a
//! model-bound SPICE view) is the one the view states, measured by the
//! comparison its materialization refuses on.

use super::super::super::{
    Component, ComponentType, LibraryCellInstance, PortSpec, SchematicReplacementError,
};
use super::super::*;
use crate::state::{CellViewRef, LibraryManager, SheetMembership, ViewType};
use rspice_design::library::metadata::metadata_ports;
use rspice_design::resolved_symbol::ResolvedSymbolSource;
use rspice_design::schematic::document::SchematicDocument;
use rspice_design::schematic::generated_veriloga_catalog::generated_veriloga_ports;
use rspice_design::schematic::interface_repair::{RepairedInterface, part_is_stale, rebind};
use rspice_design::schematic::kept_nets::NetChange;
use rspice_design::schematic::moved_pins::MovedPins;
use rspice_design::schematic::owned::SheetRoom;
use rspice_design::symbol_resolver::SymbolResolver;
use rspice_schematic_editor::view::symbol_context::SchematicSymbolContext;
use std::collections::{HashMap, HashSet};

/// Why an instance keeps the interface it was placed with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InterfaceRefusal {
    Edit(SchematicReplacementError),
    /// Following the pins would have joined two nets or parted one.
    Nets(NetChange),
}

impl SchematicState {
    /// Whether the one selected instance still presents its master's
    /// interface.
    ///
    /// Every surface that offers the repair asks this, so a disabled row and
    /// the deck's own refusal cannot disagree about which instances are stale.
    pub fn selected_instance_interface_is_stale<S: AsRef<SchematicDocument>>(
        &self,
        libraries: &LibraryManager,
        masters: &HashMap<String, S>,
    ) -> bool {
        let Some((component_id, master_ports)) =
            selected_master_interface(self, libraries, masters)
        else {
            return false;
        };
        self.design
            .document()
            .components
            .iter()
            .find(|component| component.id == component_id)
            .is_some_and(|component| part_is_stale(component, &master_ports))
    }

    /// Every placed instance whose master's interface moved on since it was
    /// placed, by the reference designator the author reads on the canvas.
    ///
    /// A review surface lists these, and Update all instances repairs
    /// exactly these, so the two never answer the staleness question
    /// differently.
    pub fn stale_instance_interfaces<S: AsRef<SchematicDocument>>(
        &self,
        libraries: &LibraryManager,
        masters: &HashMap<String, S>,
    ) -> Vec<String> {
        stale_instances(self, libraries, masters)
            .map(|(component, _)| component.name.clone())
            .collect()
    }

    /// The same instances as [`Self::stale_instance_interfaces`], by the id
    /// the canvas marks them by.
    pub fn stale_instance_ids<S: AsRef<SchematicDocument>>(
        &self,
        libraries: &LibraryManager,
        masters: &HashMap<String, S>,
    ) -> Vec<u64> {
        stale_instances(self, libraries, masters)
            .map(|(component, _)| component.id)
            .collect()
    }

    /// The same instances with the interface the master of each presents now.
    pub(crate) fn stale_master_interfaces<S: AsRef<SchematicDocument>>(
        &self,
        libraries: &LibraryManager,
        masters: &HashMap<String, S>,
    ) -> Vec<(u64, Vec<PortSpec>)> {
        stale_instances(self, libraries, masters)
            .map(|(component, ports)| (component.id, ports))
            .collect()
    }

    /// The selected instance and the interface its master presents now, when
    /// the selection is exactly one cell instance bound to a project
    /// schematic or a source view.
    pub(crate) fn selected_master_interface<S: AsRef<SchematicDocument>>(
        &self,
        libraries: &LibraryManager,
        masters: &HashMap<String, S>,
    ) -> Option<(u64, Vec<PortSpec>)> {
        selected_master_interface(self, libraries, masters)
    }

    /// Bind the instance `component_id` to `ports`, what is wired to its pins
    /// following them on its own sheet, which has `room` for it. Where that
    /// would join two nets or part one, the instance is set down near there.
    /// Refused, with the drawing as it was, when no place keeps the nets.
    pub(crate) fn update_instance_interface<S: AsRef<SchematicDocument>>(
        &mut self,
        component_id: u64,
        ports: &[PortSpec],
        (sheets, room): (&SheetMembership, SheetRoom),
        resolver: &SymbolResolver<'_, S>,
    ) -> Result<RepairedInterface, InterfaceRefusal> {
        let sheet = sheets.sheet(component_id);
        self.with_active_wire_topology(
            |id| sheets.sheet(id) != sheet,
            |schematic, scope| {
                let rebound = rebind(schematic.document(), component_id, ports, |part| {
                    let symbol = (part.library_cell.as_ref())
                        .and_then(|binding| resolver.resolve_binding(binding))
                        .filter(|symbol| symbol.source() == ResolvedSymbolSource::Authored);
                    part.named_terminal_positions(symbol.as_ref())
                })
                .map_err(InterfaceRefusal::Edit)?;
                let symbols = SchematicSymbolContext::new(schematic.document(), None, resolver, 0);
                let stood = |part: &Component| symbols.terminal_points(part);
                let now = |part: &Component| {
                    if part.id == component_id {
                        let by = part.pos - rebound.instance.pos;
                        let pins = rebound.pins.iter();
                        pins.map(|(_, point)| *point + by).collect()
                    } else {
                        symbols.terminal_points(part)
                    }
                };
                let before = schematic.design.before_move(HashSet::new(), stood);
                let moved = &rebound.moved;
                schematic.design.put_instance(&rebound.instance);
                let settled = match (schematic.design).settle_redrawn_parts(
                    &before,
                    moved,
                    Some(room),
                    now,
                ) {
                    Ok(settled) => settled,
                    Err(change) => {
                        schematic.design.put_instance(&rebound.placed);
                        schematic.design.put_wiring_back(&before);
                        let unmoved = MovedPins::default();
                        schematic
                            .design
                            .follow_redrawn_parts(&before, &unmoved, stood);
                        return Err(InterfaceRefusal::Nets(change));
                    }
                };
                schematic.tidy_moved_parts(&before, &settled.moved, now, scope);
                Ok(RepairedInterface::of(
                    &rebound,
                    !settled.gave_way.is_empty(),
                ))
            },
        )
    }
}

/// Every cell instance of the drawing whose master's interface moved on
/// since it was placed, with the interface that master presents now.
fn stale_instances<'a, S: AsRef<SchematicDocument>>(
    schematic: &'a SchematicState,
    libraries: &'a LibraryManager,
    masters: &'a HashMap<String, S>,
) -> impl Iterator<Item = (&'a Component, Vec<PortSpec>)> + 'a {
    schematic
        .design
        .document()
        .components
        .iter()
        .filter(|component| component.kind == ComponentType::CellInstance)
        .filter_map(move |component| {
            let binding = component.library_cell.as_ref()?;
            let ports = master_interface(binding, libraries, masters)?;
            part_is_stale(component, &ports).then_some((component, ports))
        })
}

/// The selected instance and the interface its master presents now, when the
/// selection is exactly one cell instance bound to a project schematic or a
/// source view. Any other selection has no master interface to be
/// measured against.
fn selected_master_interface<S: AsRef<SchematicDocument>>(
    schematic: &SchematicState,
    libraries: &LibraryManager,
    masters: &HashMap<String, S>,
) -> Option<(u64, Vec<PortSpec>)> {
    let component_id = schematic.session.editor.selection.single_component()?;
    let component = schematic
        .design
        .document()
        .components
        .iter()
        .find(|component| component.id == component_id)?;
    if component.kind != ComponentType::CellInstance {
        return None;
    }
    let binding = component.library_cell.as_ref()?;
    master_interface(binding, libraries, masters).map(|ports| (component_id, ports))
}

/// The interface the binding's master presents now, by
/// [`master_interface_of`].
fn master_interface<S: AsRef<SchematicDocument>>(
    binding: &LibraryCellInstance,
    libraries: &LibraryManager,
    masters: &HashMap<String, S>,
) -> Option<Vec<PortSpec>> {
    // The master of a compact model is the model this version of RSpice has.
    if let Some(model) = &binding.generated_veriloga {
        return generated_veriloga_ports(&model.model_name);
    }
    master_interface_of(
        &CellViewRef::new(&binding.library, &binding.cell, &binding.view),
        libraries,
        masters,
    )
}

/// The interface the master view `reference` presents now: a project
/// schematic's ports, or the ports a source view states, which a Verilog-A
/// view's last clean compile wrote and a model-bound view took from its
/// model. A view with neither has nothing to be measured against.
pub(crate) fn master_interface_of<S: AsRef<SchematicDocument>>(
    reference: &CellViewRef,
    libraries: &LibraryManager,
    masters: &HashMap<String, S>,
) -> Option<Vec<PortSpec>> {
    let ports = match masters.get(&reference.key()) {
        Some(master) => master.as_ref().interface_ports(),
        None => {
            let cell = libraries
                .get_library(&reference.library)?
                .get_cell(&reference.cell)?;
            let view = cell.get_view(&reference.view).filter(|view| {
                view.view_type.is_hdl_source() || view.view_type == ViewType::Spice
            })?;
            metadata_ports(&view.metadata).or_else(|| metadata_ports(&cell.metadata))?
        }
    };
    (!ports.is_empty()).then_some(ports)
}
