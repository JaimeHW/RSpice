//! The selection's move to another sheet or into a child cell, resolved
//! through one connectivity authority.
//!
//! Hierarchy extraction and a sheet move both carry the selected instances
//! across a boundary, so both read the same extraction plan: the instances'
//! terminals with their resolved contracts, and the nets the hierarchical
//! netlist joins them by. A boundary net then receives the same typed
//! contract whichever surface asked for the move.

use std::borrow::Cow;
use std::collections::HashMap;

use super::Model;
use crate::state::{
    CellViewRef, Component, ComponentType, CrossSheetDiscipline, CrossSheetPortAnchor,
    CrossSheetPortDefinition, CrossSheetPortDirection, CrossSheetPortEndpoint,
    CrossSheetSignalType, HierarchyExtractionCandidate, HierarchyExtractionError,
    HierarchyExtractionPlan, HierarchyExtractionTerminal, HierarchyNetConnectivity, LibraryManager,
    MoveBoundaryResolution, Point, PortDirection, PortDiscipline, SchematicState, SheetId,
    SheetMoveConnectivityPlan, hierarchy_terminal_direction, terminal_signal,
};
use rspice_design::hierarchy::HierarchySource;
use rspice_design::resolved_symbol::ResolvedCellSymbol;
use rspice_design::schematic::document::SchematicDocument;
use rspice_design::schematic::owned::{Schematic, projected_point_sheet};
use rspice_simulation::netlist_gen::{NetlistResult, generate_netlist_hierarchical};

/// Why a selection of more than whole instances does not move to another
/// sheet.
const SHEET_MOVE_REFUSAL: &str =
    "Only whole instances can move to another sheet; take everything else out of the selection.";

impl Model {
    /// Whether Create hierarchy can take the selection: one or more
    /// complete instances on a writable schematic. The whole wires,
    /// junctions and net labels a selection box takes with the instances
    /// are left to the extraction plan, which works out for itself which
    /// conductors and labels go with the block, as Virtuoso's Make Cell takes
    /// a mixed selection. The notes and drawn shapes it takes are the sheet's
    /// documentation and stay on the sheet. A piece of a wire, a bus, a tap,
    /// a probe or a port is refused.
    pub fn create_hierarchy_available(&self) -> bool {
        let selection = &self.schematic.session.editor.selection;
        self.selected_instances_extractable()
            && selection.count()
                == selection.components.len()
                    + selection.wires.len()
                    + selection.junctions.len()
                    + selection.net_labels.len()
                    + selection.design_notes.len()
                    + selection.documentation_shapes.len()
    }

    /// Whether the selection is one or more complete instances on a
    /// writable schematic, and nothing else: what a sheet move carries.
    pub fn sheet_move_available(&self) -> bool {
        let selection = &self.schematic.session.editor.selection;
        self.selected_instances_extractable() && selection.count() == selection.components.len()
    }

    /// Why the selection cannot move to another sheet, or `None` while it
    /// can: what the Sheets rail greys Move selection here with.
    pub fn sheet_move_refusal(&self) -> Option<&'static str> {
        if self.schematic.session.editor.selection.is_empty() {
            return Some("Select the instances to move first.");
        }
        (!self.sheet_move_available()).then_some(SHEET_MOVE_REFUSAL)
    }

    /// Whether the selection holds at least one instance, every one of
    /// them a part of this writable schematic and none an interface port.
    fn selected_instances_extractable(&self) -> bool {
        let selection = &self.schematic.session.editor.selection;
        let extractable = |component: &&Component| {
            component.kind != ComponentType::Port && selection.has_component(component.id)
        };
        !self.schematic_edit_read_only()
            && !selection.components.is_empty()
            && self
                .schematic
                .document()
                .components
                .iter()
                .filter(extractable)
                .count()
                == selection.components.len()
    }

    /// What Create hierarchy takes out of the open drawing: the selected
    /// instances' terminals with their resolved contracts, joined by the nets
    /// a run finds. A net that goes on to another sheet by its name is one
    /// the new cell must be connected to.
    pub fn hierarchy_source_plan(&self) -> Result<HierarchyExtractionPlan, String> {
        let sheets_apart = self.laid_apart(&self.schematic)?;
        let nets = self.drawing_nets(Self::hierarchy_netlist(
            &sheets_apart,
            &self.workspace.content.schematic_buffers,
            &self.library_manager,
            &self.source_data(),
        ));
        self.plan_extraction(&self.sheet_in_view(), &nets)
    }

    /// Plan the selection's extraction from `sheet`, the open drawing with
    /// its other sheets taken out.
    fn plan_extraction(
        &self,
        sheet: &SchematicState,
        nets: &HierarchyNetConnectivity,
    ) -> Result<HierarchyExtractionPlan, String> {
        let symbols = self.schematic_symbol_context();
        let components = &sheet.document().components;
        let component_bounds = components
            .iter()
            .map(|component| (component.id, symbols.component_bounds_tuple(component)))
            .collect::<HashMap<_, _>>();
        let terminals = components
            .iter()
            .flat_map(|component| {
                symbols
                    .named_terminal_points(component)
                    .into_iter()
                    .map(move |(name, point)| {
                        let (direction, discipline) =
                            self.resolved_terminal_contract(component, &name);
                        HierarchyExtractionTerminal {
                            component_id: component.id,
                            direction,
                            discipline,
                            terminal_name: name,
                            point,
                        }
                    })
            })
            .collect::<Vec<_>>();
        sheet
            .plan_hierarchy_extraction(&terminals, nets, &component_bounds)
            .map_err(|error| error.to_string())
    }

    /// The parent and child `plan` makes of the open drawing. Only the sheet
    /// in view is cut: the others are out of reach meanwhile, and stand in
    /// the parent as they were.
    pub fn materialize_hierarchy_extraction<'s>(
        &self,
        plan: &HierarchyExtractionPlan,
        library: &str,
        cell: &str,
        view: &str,
        symbol: impl Fn(&Component) -> Option<&'s ResolvedCellSymbol>,
        place_child: impl FnOnce(&SchematicDocument) -> Point,
    ) -> Result<HierarchyExtractionCandidate, HierarchyExtractionError> {
        self.schematic.cut_apart(self.out_of_view(), |sheet| {
            sheet.materialize_hierarchy_extraction(plan, library, cell, view, symbol, place_child)
        })
    }

    /// The open drawing with the objects of its other sheets taken out.
    fn sheet_in_view(&self) -> Cow<'_, SchematicState> {
        if self.multi_sheet_catalog().is_none() {
            return Cow::Borrowed(&self.schematic);
        }
        Cow::Owned(self.schematic.copy_without(self.out_of_view()))
    }

    fn out_of_view(&self) -> impl Fn(u64) -> bool {
        let sheets =
            self.sheet_membership(&self.workspace.content.active_schematic_reference().key());
        move |id| sheets.out_of_view(id)
    }

    /// `drawing`, the open cell view's, as a run reads it: its sheets side by
    /// side, where nothing on one touches anything on another.
    pub fn laid_apart<'a>(
        &self,
        drawing: &'a SchematicState,
    ) -> Result<Cow<'a, SchematicDocument>, String> {
        if self.multi_sheet_catalog().is_none() {
            return Ok(Cow::Borrowed(drawing.document()));
        }
        drawing
            .editor_ref()
            .design
            .materialize_design_management_schematic(
                &self.workspace.content.design_management,
                &self.workspace.content.active_schematic_reference().key(),
            )
            .map(|(document, _)| Cow::Owned(document))
            .map_err(|error| error.to_string())
    }

    /// The nets of the open cell view, read from `result`, the netlist of
    /// its drawing [`Self::laid_apart`]: those of the sheet in view where the
    /// canvas draws them, the other sheets' where they were laid.
    pub fn drawing_nets(&self, result: NetlistResult) -> HierarchyNetConnectivity {
        let NetlistResult {
            point_to_net,
            net_segments,
            ..
        } = result;
        let Some(catalog) = self.multi_sheet_catalog() else {
            return HierarchyNetConnectivity {
                point_to_net,
                net_segments,
                elsewhere: HashMap::new(),
            };
        };
        let in_view = |point: Point| {
            projected_point_sheet(catalog, point)
                .filter(|(sheet, _)| Some(*sheet) == catalog.active_sheet_id())
                .map(|(_, point)| point)
        };
        let mut nets = HierarchyNetConnectivity {
            point_to_net: HashMap::new(),
            net_segments: HashMap::new(),
            elsewhere: HashMap::new(),
        };
        for (point, net) in point_to_net {
            match in_view(point) {
                Some(drawn) => nets.point_to_net.insert(drawn, net),
                None => nets.elsewhere.insert(point, net),
            };
        }
        for (net, segments) in net_segments {
            let segments = segments
                .into_iter()
                .filter_map(|(start, end)| in_view(start).zip(in_view(end)))
                .collect::<Vec<_>>();
            if !segments.is_empty() {
                nets.net_segments.insert(net, segments);
            }
        }
        nets
    }

    /// What a move of the selected instances to another sheet carries, by the
    /// same reading of the drawing: the conductors that only they reach, and
    /// an exact typed contract for every terminal on a net they leave. A net
    /// that reaches another sheet by its name does so from any sheet, so that
    /// alone keeps none of it behind.
    pub fn selected_component_sheet_move_plan(&self) -> Result<SheetMoveConnectivityPlan, String> {
        if !self.sheet_move_available() {
            return Err(SHEET_MOVE_REFUSAL.to_owned());
        }
        let sheets_apart = self.laid_apart(&self.schematic)?;
        let mut nets = self.drawing_nets(Self::hierarchy_netlist(
            &sheets_apart,
            &self.workspace.content.schematic_buffers,
            &self.library_manager,
            &self.source_data(),
        ));
        nets.elsewhere.clear();
        let sheet = self.sheet_in_view();
        self.plan_extraction(&sheet, &nets)?
            .sheet_move_connectivity(sheet.document(), self.schematic.topology_version())
            .map_err(|error| error.to_string())
    }

    /// The explicit boundary-port contract for one sheet move of `plan`
    /// from `source` to `destination`.
    pub fn sheet_move_boundary_resolution(
        plan: &SheetMoveConnectivityPlan,
        source: SheetId,
        destination: SheetId,
    ) -> MoveBoundaryResolution {
        let ports = plan
            .boundaries
            .iter()
            .map(|boundary| CrossSheetPortDefinition {
                net_name: boundary.net_name.clone(),
                first: CrossSheetPortEndpoint {
                    sheet_id: source,
                    anchor: CrossSheetPortAnchor::WirePoint {
                        wire_id: boundary.stationary_wire_id,
                        point: boundary.stationary_point,
                    },
                },
                second: CrossSheetPortEndpoint {
                    sheet_id: destination,
                    anchor: CrossSheetPortAnchor::ComponentTerminal {
                        component_id: boundary.moved_component_id,
                        terminal_name: boundary.moved_terminal_name.clone(),
                    },
                },
                direction: match boundary.direction {
                    PortDirection::In => CrossSheetPortDirection::Input,
                    PortDirection::Out => CrossSheetPortDirection::Output,
                    PortDirection::InOut => CrossSheetPortDirection::InOut,
                    PortDirection::Supply => CrossSheetPortDirection::Supply,
                },
                signal_type: match (boundary.direction, boundary.discipline) {
                    (PortDirection::Supply, _) => CrossSheetSignalType::Power,
                    (_, PortDiscipline::Logic) => CrossSheetSignalType::Logic,
                    _ => CrossSheetSignalType::Analog,
                },
                discipline: match boundary.discipline {
                    PortDiscipline::Electrical => CrossSheetDiscipline::Electrical,
                    PortDiscipline::Logic => CrossSheetDiscipline::Logic,
                    PortDiscipline::Wreal => CrossSheetDiscipline::Wreal,
                    PortDiscipline::Thermal => CrossSheetDiscipline::Thermal,
                },
            })
            .collect::<Vec<_>>();
        if ports.is_empty() {
            MoveBoundaryResolution::VerifiedNoBoundaryNets
        } else {
            MoveBoundaryResolution::ExplicitPorts { ports }
        }
    }

    /// The hierarchical netlist of `schematic` among `buffers` and
    /// `libraries`, which joins an extraction's terminals into nets.
    pub fn hierarchy_netlist(
        schematic: &impl AsRef<SchematicDocument>,
        buffers: &HashMap<String, Schematic>,
        libraries: &LibraryManager,
        source_data: &rspice_simulation::netlist_gen::NetlistSourceData<'_>,
    ) -> NetlistResult {
        let hierarchy = HierarchySource::from_workspace(libraries.catalog(), buffers);
        generate_netlist_hierarchical(schematic, &[], &hierarchy, source_data)
    }

    /// The direction and discipline `component`'s `terminal_name` carries:
    /// its master's port contract where the master's schematic is open,
    /// else what the instance itself says.
    fn resolved_terminal_contract(
        &self,
        component: &Component,
        terminal_name: &str,
    ) -> (Option<PortDirection>, PortDiscipline) {
        let fallback = (
            hierarchy_terminal_direction(component, terminal_name),
            terminal_signal(component, terminal_name).discipline,
        );
        let Some(binding) = component.library_cell.as_ref() else {
            return fallback;
        };
        let reference = CellViewRef::new(&binding.library, &binding.cell, "schematic");
        let Some(master) = self
            .workspace
            .content
            .schematic_buffers
            .get(&reference.key())
        else {
            return fallback;
        };
        master
            .document()
            .components
            .iter()
            .filter_map(|port| port.port_contract().map(|contract| (port, contract)))
            .find(|(port, _)| port.value.trim().eq_ignore_ascii_case(terminal_name))
            .map_or(fallback, |(_, contract)| {
                (Some(contract.direction), contract.discipline)
            })
    }
}
