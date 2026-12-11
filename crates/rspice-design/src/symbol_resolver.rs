//! Resolve authored or generated symbols from borrowed design documents.

use crate::library::{Cell, LibraryCatalog, View, ViewType};
use crate::resolved_symbol::ResolvedCellSymbol;
use crate::schematic::{component::LibraryCellInstance, document::SchematicDocument};
use crate::symbol::{SYMBOL_DOCUMENT_METADATA_KEY, SymbolDocument, SymbolShape, generated};
use rspice_design_model::{
    cell_view::CellViewRef,
    port::{PinRole, PortSpec},
};
use std::collections::HashMap;

pub struct SymbolResolver<'a, S: AsRef<SchematicDocument>> {
    libraries: &'a LibraryCatalog,
    schematic_buffers: &'a HashMap<String, S>,
    active_schematic: Option<(&'a CellViewRef, &'a SchematicDocument)>,
}

impl<'a, S: AsRef<SchematicDocument>> SymbolResolver<'a, S> {
    pub fn new(libraries: &'a LibraryCatalog, schematic_buffers: &'a HashMap<String, S>) -> Self {
        Self {
            libraries,
            schematic_buffers,
            active_schematic: None,
        }
    }

    /// Overlay an unsaved editor buffer without cloning the workspace.
    pub fn with_active_schematic(
        mut self,
        reference: &'a CellViewRef,
        schematic: &'a SchematicDocument,
    ) -> Self {
        self.active_schematic = Some((reference, schematic));
        self
    }

    pub fn resolve_binding(&self, binding: &LibraryCellInstance) -> Option<ResolvedCellSymbol> {
        // A catalog part's pins are where its catalog places them, whatever
        // any library says about a cell of the same name. Its artwork is drawn
        // against this block, so connectivity has to read the same one.
        if let Some(ports) = binding.interface()
            && let Some(block) = binding.catalog_block(&ports)
        {
            return Some(ResolvedCellSymbol::from_generated_block(block, &ports));
        }
        self.resolve_cell(
            &binding.library,
            &binding.cell,
            Some(&binding.view),
            binding.interface(),
            binding.interface_roles(),
            PortPreference::ExplicitFirst,
        )
    }

    pub fn resolve_reference(&self, reference: &CellViewRef) -> Option<ResolvedCellSymbol> {
        self.resolve_cell(
            &reference.library,
            &reference.cell,
            Some(&reference.view),
            None,
            &[],
            PortPreference::SchematicFirst,
        )
    }

    fn resolve_cell(
        &self,
        library_name: &str,
        cell_name: &str,
        requested_view: Option<&str>,
        fallback_ports: Option<Vec<PortSpec>>,
        roles: &[PinRole],
        port_preference: PortPreference,
    ) -> Option<ResolvedCellSymbol> {
        let cell = self
            .libraries
            .get_library(library_name)
            .and_then(|library| library.get_cell(cell_name));
        let symbol_view = cell.and_then(|cell| find_symbol_view(cell, requested_view));
        let ports = self.resolve_ports(
            library_name,
            cell_name,
            requested_view,
            symbol_view,
            fallback_ports,
            port_preference,
        );

        // A generated symbol follows the interface it is resolved against. Its
        // stored document is drawn while it states that interface; a stale
        // one is regenerated from it, because New Cell stores an empty one
        // for a cell with no ports yet and reading that left every port
        // unplaced. Either way it is the cell's symbol view, so it resolves
        // as one: the canvas draws only a symbol the cell has, and reading a
        // generated view as a fallback drew every compiled module's instance
        // as an unresolved cell.
        if let Some(ports) = ports.as_deref().filter(|ports| !ports.is_empty())
            && let Some(view) = symbol_view.filter(|view| generated::is_generated_symbol(view))
        {
            // Roles the stored document predates win: it was generated
            // from directions alone. Otherwise an interface the document no
            // longer states is drawn with each pin it still has on the side
            // it stands, the rule the symbol itself is refreshed by, so a pin
            // never flips to another edge under the wire drawn to it.
            let document = match authored_document(Some(view)) {
                AuthoredDocument::Loaded(document)
                    if roles.is_empty() && states_interface(&document, ports) =>
                {
                    document
                }
                AuthoredDocument::Loaded(document) if roles.is_empty() => {
                    generated::generated_interface_document(
                        ports,
                        &generated::pins_keeping_sides(ports, &document),
                        |_| None,
                    )
                }
                _ => SymbolDocument::generated_for_cell(ports, roles, cell_name),
            };
            return Some(ResolvedCellSymbol::from_authored_document(document, ports));
        }

        match authored_document(symbol_view) {
            AuthoredDocument::Loaded(document) => {
                let ports = ports.unwrap_or_default();
                let document = match cell {
                    Some(cell) => with_current_label_defaults(document, cell, symbol_view),
                    None => document,
                };
                return Some(ResolvedCellSymbol::from_authored_document(document, &ports));
            }
            AuthoredDocument::Invalid => {
                let ports = ports.unwrap_or_default();
                return Some(ResolvedCellSymbol::from_invalid_metadata(&ports));
            }
            AuthoredDocument::Missing => {}
        }

        // An instance placed from a model source states the roles of its
        // pins. With no symbol view of its own, the symbol drawn from them is
        // its symbol, not a stand-in for a missing one.
        ports.map(|ports| {
            if roles.is_empty() {
                ResolvedCellSymbol::from_generated_interface(&ports, roles)
            } else {
                ResolvedCellSymbol::from_authored_document(
                    SymbolDocument::generated_for_cell(&ports, roles, cell_name),
                    &ports,
                )
            }
        })
    }

    fn resolve_ports(
        &self,
        library_name: &str,
        cell_name: &str,
        requested_view: Option<&str>,
        symbol_view: Option<&View>,
        fallback_ports: Option<Vec<PortSpec>>,
        port_preference: PortPreference,
    ) -> Option<Vec<PortSpec>> {
        let explicit_ports = fallback_ports.filter(|ports| !ports.is_empty());
        let schematic_ports = || self.schematic_ports(library_name, cell_name, requested_view);
        let legacy_ports = || {
            symbol_view
                .and_then(legacy_ports_from_view)
                .filter(|ports| !ports.is_empty())
        };

        match port_preference {
            PortPreference::ExplicitFirst => explicit_ports
                .or_else(schematic_ports)
                .or_else(legacy_ports),
            PortPreference::SchematicFirst => {
                schematic_ports().or(explicit_ports).or_else(legacy_ports)
            }
        }
    }

    fn schematic_ports(
        &self,
        library_name: &str,
        cell_name: &str,
        requested_view: Option<&str>,
    ) -> Option<Vec<PortSpec>> {
        let requested = CellViewRef::new(
            library_name,
            cell_name,
            requested_view.unwrap_or("schematic"),
        );
        let requested_key = requested.key();
        let is_schematic = self.schematic_buffers.contains_key(&requested_key)
            || self
                .schematic_buffers
                .keys()
                .any(|key| key.eq_ignore_ascii_case(&requested_key))
            || self
                .active_schematic
                .is_some_and(|(active, _)| active.key().eq_ignore_ascii_case(&requested_key))
            || self
                .libraries
                .get_library(library_name)
                .and_then(|library| library.get_cell(cell_name))
                .and_then(|cell| cell.get_view(&requested.view))
                .is_some_and(|view| view.view_type == ViewType::Schematic);
        let reference = if is_schematic {
            requested
        } else {
            CellViewRef::new(library_name, cell_name, "schematic")
        };
        if let Some((active, schematic)) = self.active_schematic
            && active.key().eq_ignore_ascii_case(&reference.key())
        {
            let ports = schematic.interface_ports();
            return (!ports.is_empty()).then_some(ports);
        }
        self.schematic_buffers
            .get(&reference.key())
            .or_else(|| {
                self.schematic_buffers
                    .iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case(&reference.key()))
                    .map(|(_, schematic)| schematic)
            })
            .map(|schematic| schematic.as_ref().interface_ports())
            .filter(|ports| !ports.is_empty())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PortPreference {
    ExplicitFirst,
    SchematicFirst,
}

enum AuthoredDocument {
    Missing,
    Loaded(SymbolDocument),
    Invalid,
}

fn authored_document(view: Option<&View>) -> AuthoredDocument {
    let Some(view) = view else {
        return AuthoredDocument::Missing;
    };
    if !view.metadata.contains_key(SYMBOL_DOCUMENT_METADATA_KEY) {
        return AuthoredDocument::Missing;
    }
    match SymbolDocument::load_from_view(view) {
        Ok(document) => AuthoredDocument::Loaded(document),
        Err(_) => AuthoredDocument::Invalid,
    }
}

/// Whether `document` places a pin for each of `ports` and has no other.
fn states_interface(document: &SymbolDocument, ports: &[PortSpec]) -> bool {
    document.pins.len() == ports.len()
        && ports.iter().all(|port| {
            document
                .pin(&port.name)
                .is_some_and(|pin| pin.position.is_some())
        })
}

fn find_symbol_view<'a>(cell: &'a Cell, requested_view: Option<&str>) -> Option<&'a View> {
    requested_view
        .and_then(|name| cell.get_view(name))
        .filter(|view| view.view_type == ViewType::Symbol)
        .or_else(|| {
            cell.get_view("symbol")
                .filter(|view| view.view_type == ViewType::Symbol)
        })
        .or_else(|| {
            cell.views_sorted()
                .into_iter()
                .find(|view| view.view_type == ViewType::Symbol)
        })
}

fn legacy_ports_from_view(view: &View) -> Option<Vec<PortSpec>> {
    view.metadata
        .get(generated::GENERATED_PORTS_KEY)
        .map(|encoded| generated::decode_ports(encoded))
}

/// `document` with each label lettering the default its parameter has in
/// `cell` now, read as the symbol editor offers it; a label whose parameter
/// the cell declares no default for keeps the default it stored.
fn with_current_label_defaults(
    mut document: SymbolDocument,
    cell: &Cell,
    symbol_view: Option<&View>,
) -> SymbolDocument {
    if !document
        .body
        .iter()
        .any(|shape| matches!(shape, SymbolShape::Label { .. }))
    {
        return document;
    }
    let defaults = crate::library::metadata::label_parameter_defaults(cell, symbol_view);
    for shape in &mut document.body {
        if let SymbolShape::Label {
            parameter, default, ..
        } = shape
            && let Some((_, current)) = defaults
                .iter()
                .find(|(name, current)| name.eq_ignore_ascii_case(parameter) && !current.is_empty())
        {
            default.clone_from(current);
        }
    }
    document
}

#[cfg(test)]
mod tests;
