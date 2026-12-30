//! The selection's move to another sheet or into a child cell, resolved
//! through one connectivity authority.
//!
//! Hierarchy extraction and a sheet move both carry the selected instances
//! across a boundary, so both read the same facts: the instances' terminals
//! with their resolved contracts, and the nets the hierarchical netlist joins
//! them by. A cell gets a port for each net it cuts, and a sheet an off-sheet
//! connector.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::Model;
use super::sheet_catalog::live_object_ids;
use crate::state::{
    CellViewRef, Component, ComponentType, DesignManagementCatalog, HierarchyExtractionCandidate,
    HierarchyExtractionError, HierarchyExtractionPlan, HierarchyExtractionTerminal,
    HierarchyNetConnectivity, LibraryManager, Point, PortDirection, PortDiscipline, SchematicState,
    SheetId, SheetMembership, hierarchy_terminal_direction, terminal_signal,
};
use crate::workbench::app_state::design_history::DesignManagementHistoryEntry;
use rspice_design::hierarchy::HierarchySource;
use rspice_design::resolved_symbol::ResolvedCellSymbol;
use rspice_design::schematic::component::pin_as_drawn;
use rspice_design::schematic::document::SchematicDocument;
use rspice_design::schematic::owned::{Schematic, projected_point_sheet, projected_sheet_offset};
use rspice_design::schematic::sheet_move::{SheetMove, SheetMoveSource};
use rspice_schematic_editor::view::symbol_context::SchematicSymbolContext;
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
    /// can: what the menu of a sheet's row greys Move selection here with.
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
            .flat_map(|component| self.extraction_terminals(&symbols, component))
            .collect::<Vec<_>>();
        sheet
            .plan_hierarchy_extraction(&terminals, nets, &component_bounds)
            .map_err(|error| error.to_string())
    }

    /// Each pin of `component` where it stands, with what it carries.
    fn extraction_terminals<'a>(
        &'a self,
        symbols: &SchematicSymbolContext,
        component: &'a Component,
    ) -> impl Iterator<Item = HierarchyExtractionTerminal> + use<'a> {
        symbols
            .named_terminal_points(component)
            .into_iter()
            .map(move |(name, point)| {
                let (direction, discipline) = self.resolved_terminal_contract(component, &name);
                HierarchyExtractionTerminal {
                    component_id: component.id,
                    direction,
                    discipline,
                    terminal_name: name,
                    point,
                }
            })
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
        self.laid_apart_by(drawing, &self.workspace.content.design_management)
    }

    /// [`Self::laid_apart`] with the sheets as `management` has them.
    fn laid_apart_by<'a>(
        &self,
        drawing: &'a SchematicState,
        management: &DesignManagementCatalog,
    ) -> Result<Cow<'a, SchematicDocument>, String> {
        let key = self.workspace.content.active_schematic_reference().key();
        if (management.sheet_catalog(&key)).is_none_or(|catalog| catalog.sheets().len() < 2) {
            return Ok(Cow::Borrowed(drawing.document()));
        }
        drawing
            .editor_ref()
            .design
            .materialize_design_management_schematic(management, &key)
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

    /// Move the selected instances to sheet `destination` of the open cell
    /// view with the wires only they use, as one step. A net the move cuts
    /// gets an off-sheet connector on each sheet, and ground or a supply its
    /// own symbol. Refused, with nothing changed, where the circuit would not
    /// be the same one afterwards.
    pub fn move_selection_to_sheet(&mut self, destination: SheetId) -> Result<SheetMove, String> {
        if let Some(refusal) = self.sheet_move_refusal() {
            return Err(refusal.to_owned());
        }
        let owner = self.workspace.content.active_schematic_reference();
        let key = owner.key();
        let before = (*self.workspace.content.design_management).clone();
        let mut candidate = before.clone();
        let catalog = candidate
            .sheet_catalog_mut(&key)
            .ok_or_else(|| Self::NO_SHEET_CATALOG.to_owned())?;
        let origin = catalog
            .active_sheet_id()
            .ok_or_else(|| Self::NO_SHEET_CATALOG.to_owned())?;
        if catalog.find(destination).is_none() {
            return Err(Self::NO_SUCH_SHEET.to_owned());
        }
        if origin == destination {
            return Err("The selection already lives on that sheet.".to_owned());
        }
        catalog
            .reconcile_object_assignments(
                catalog.revision(),
                live_object_ids(&self.schematic),
                Some(origin),
            )
            .map_err(|error| error.to_string())?;

        let nets = self.nets_laid_apart(&self.schematic, &candidate)?;
        let pins_before = self.pin_nets(&self.schematic, &candidate, &nets);
        let (mut after_schematic, outcome) = self.with_selection_moved(nets, destination)?;
        let catalog = candidate
            .sheet_catalog_mut(&key)
            .ok_or_else(|| Self::NO_SHEET_CATALOG.to_owned())?;
        for (sheet, objects) in [
            (destination, &outcome.moved),
            (origin, &outcome.drawn_on_source),
        ] {
            if !objects.is_empty() {
                catalog
                    .assign_objects(catalog.revision(), sheet, objects.iter().copied())
                    .map_err(|error| error.to_string())?;
            }
        }
        candidate.validate().map_err(|error| error.to_string())?;
        let nets = self.nets_laid_apart(&after_schematic, &candidate)?;
        let pins_after = self.pin_nets(&after_schematic, &candidate, &nets);
        if let Some(change) = changed_pin(
            self.schematic.document(),
            &pins_before,
            &pins_after,
            &outcome.moved,
        ) {
            return Err(format!(
                "Nothing was moved to \u{201c}{}\u{201d}: {change}",
                self.sheet_name(destination)
            ));
        }

        let terminals = {
            let symbols = self.schematic_symbol_context();
            let parts = &after_schematic.document().components;
            (parts.iter())
                .flat_map(|part| {
                    (symbols.named_terminal_points(part).into_iter())
                        .map(move |(name, point)| (part.id, name, point))
                })
                .collect::<Vec<_>>()
        };
        after_schematic.rebuild_connections_from_terminals(
            &terminals,
            &SheetMembership::of(candidate.sheet_catalog(&key)),
        );
        self.workspace
            .content
            .replace_design_management(candidate)
            .map_err(|error| error.to_string())?;
        let before_schematic = std::mem::replace(&mut self.schematic, after_schematic);
        self.workspace
            .insert_schematic_editor(key.clone(), self.schematic.clone());
        let after = (*self.workspace.content.design_management).clone();
        self.record_design_management_transaction(DesignManagementHistoryEntry {
            description: "move selection to sheet".to_owned(),
            owner,
            before,
            after,
            before_schematics: BTreeMap::from([(key.clone(), before_schematic)]),
            after_schematics: BTreeMap::from([(key, self.schematic.clone())]),
            references: Default::default(),
        });
        Ok(outcome)
    }

    /// The open drawing with the selection moved to `destination`, worked out
    /// from `nets`, the nets of the drawing as it stands.
    fn with_selection_moved(
        &self,
        nets: NetlistResult,
        destination: SheetId,
    ) -> Result<(SchematicState, SheetMove), String> {
        let document = self.schematic.document();
        let mut names_in_use = (nets.point_to_net.values())
            .chain(document.net_labels.iter().map(|label| &label.name))
            .map(|name| name.trim().trim_end_matches('!').to_ascii_lowercase())
            .collect::<HashSet<_>>();
        names_in_use.extend(
            (document.buses.iter())
                .filter_map(|bus| bus.declaration.as_ref())
                .map(|declaration| declaration.name.to_ascii_lowercase()),
        );
        let nets = self.drawing_nets(nets);
        let sheets = self.open_sheet_membership();
        let on_source = |id: u64| !sheets.out_of_view(id);
        let symbols = self.schematic_symbol_context();
        let pins = (document.components.iter())
            .filter(|part| on_source(part.id))
            .flat_map(|part| self.extraction_terminals(&symbols, part))
            .collect::<Vec<_>>();
        self.schematic
            .with_selection_on_another_sheet(
                &SheetMoveSource {
                    selected: &self.schematic.session.editor.selection.components,
                    pins: &pins,
                    point_to_net: &nets.point_to_net,
                    names_in_use: &names_in_use,
                    on_source: &on_source,
                    on_destination: &|id| sheets.sheet(id) == Some(destination),
                },
                |part| symbols.resolved_symbol(part),
            )
            .map_err(|error| error.to_string())
    }

    /// The nets of `drawing`, the open cell view's, with its sheets as
    /// `management` has them laid side by side.
    fn nets_laid_apart(
        &self,
        drawing: &SchematicState,
        management: &DesignManagementCatalog,
    ) -> Result<NetlistResult, String> {
        let sheets_apart = self.laid_apart_by(drawing, management)?;
        Ok(Self::hierarchy_netlist(
            &sheets_apart,
            &self.workspace.content.schematic_buffers,
            &self.library_manager,
            &self.source_data(),
        ))
    }

    /// The net each pin of `drawing` is on in `nets`, by part and pin.
    fn pin_nets(
        &self,
        drawing: &SchematicState,
        management: &DesignManagementCatalog,
        nets: &NetlistResult,
    ) -> PinNets {
        let key = self.workspace.content.active_schematic_reference().key();
        let catalog = management.sheet_catalog(&key);
        let symbols = self.schematic_symbol_context();
        let mut pins = PinNets::new();
        for part in &drawing.document().components {
            let laid = catalog.map_or_else(Point::origin, |catalog| {
                projected_sheet_offset(catalog, part.id)
            });
            for (name, point) in symbols.named_terminal_points(part) {
                if let Some(net) = nets.point_to_net.get(&(point + laid)) {
                    pins.insert((part.id, name), net.clone());
                }
            }
        }
        pins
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

/// The net each pin is on, by its part and its name.
type PinNets = BTreeMap<(u64, String), String>;

/// The first pin of `document` that `after` has with other pins than
/// `before`, told as a sentence, the parts that `moved` first. `None` while
/// every pin is joined to what it was joined to.
fn changed_pin(
    document: &SchematicDocument,
    before: &PinNets,
    after: &PinNets,
    moved: &BTreeSet<u64>,
) -> Option<String> {
    type Pin = (u64, String);
    fn by_net(pins: &PinNets) -> HashMap<&str, BTreeSet<&Pin>> {
        let mut nets = HashMap::<_, BTreeSet<_>>::new();
        for (pin, net) in pins {
            nets.entry(&**net).or_default().insert(pin);
        }
        nets
    }
    let said = |(id, pin): &Pin| {
        let part = (document.components.iter())
            .find(|part| part.id == *id)
            .map_or("?", |part| &part.name);
        format!("pin {} of {part}", pin_as_drawn(pin))
    };
    let (nets_before, nets_after) = (by_net(before), by_net(after));
    fn of<'p>(
        nets: &HashMap<&str, BTreeSet<&'p Pin>>,
        pins: &PinNets,
        pin: &Pin,
    ) -> BTreeSet<&'p Pin> {
        let net = pins.get(pin).and_then(|net| nets.get(&**net));
        net.cloned().unwrap_or_default()
    }
    let mut pins = before.keys().collect::<Vec<_>>();
    pins.sort_by_key(|(id, _)| !moved.contains(id));
    pins.into_iter().find_map(|pin| {
        let was_with = of(&nets_before, before, pin);
        let is_with = of(&nets_after, after, pin);
        let known = |other: &&&Pin| document.components.iter().any(|part| part.id == other.0);
        if let Some(met) = is_with.difference(&was_with).find(known) {
            return Some(format!(
                "{} would meet what is drawn there already and be joined to {}.",
                said(pin),
                said(met)
            ));
        }
        let lost = was_with.difference(&is_with).next()?;
        Some(if *lost == pin {
            format!("{} would lose its net.", said(pin))
        } else {
            format!("{} would no longer reach {}.", said(pin), said(lost))
        })
    })
}
