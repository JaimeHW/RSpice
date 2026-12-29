//! Where a result signal is drawn on the open cell view: the cross-probe map
//! a run retained, read only while it belongs to the drawing as it is now.
//!
//! The run keys its net geometry by sheet, so a signal is looked up on the
//! sheet the canvas shows first, and a net drawn only on another sheet brings
//! that sheet forward. A drawing edited since the run has no current map,
//! and nothing is selected from a stale one.

use std::collections::HashMap;

use rspice_design::connectivity::summary::nets_above_ports;
use rspice_schematic_editor::view::cross_probe::{self, LocateSignalError};
use rspice_simulation::netlist_gen::SheetNetGeometry;

use super::Model;
use crate::state::{CellViewRef, KeptCrossProbe, Point, SheetId};

/// What a result signal was shown as on the drawing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignalPlace {
    /// A net's conductor, spelled as the design spells it.
    Conductor(String),
    /// The part a current flows through, by the name the drawing gives it.
    Part(String),
    /// The pin of a part a current is read at, by the names the drawing and
    /// the part's symbol give them.
    Pin { part: String, pin: String },
}

impl SignalPlace {
    /// What the status line says once `signal` is shown.
    pub fn message(&self, signal: &str) -> String {
        match self {
            Self::Conductor(net) => format!("Selected conductor {net} from {signal}."),
            Self::Part(part) => format!("Selected {part} from {signal}."),
            Self::Pin { part, pin } => format!("Selected pin {pin} of {part} from {signal}."),
        }
    }
}

impl Model {
    /// The engine's name for each net of the open drawing that is a port of
    /// its block, by the net's folded name. The engine solved such a net under
    /// the name of the net the instance's pin joins outside.
    pub fn port_engine_names(&self) -> HashMap<String, String> {
        let occurrence = self.workspace.content.active_occurrence_or_root();
        if occurrence.steps.is_empty() {
            return HashMap::new();
        }
        let Ok(projection) = self.workspace.design_projection(
            &self.library_manager,
            &self.workspace.content.active_view,
            &self.schematic,
        ) else {
            return HashMap::new();
        };
        nets_above_ports(self.library_manager.catalog(), &projection, &occurrence)
            .into_iter()
            .filter_map(|(port, above)| {
                let mut outside = occurrence.clone();
                outside.steps.truncate(above.depth);
                let engine = outside.instance_path().engine_name_for(&above.name).ok()?;
                Some((port.to_ascii_lowercase(), engine))
            })
            .collect()
    }

    /// Select a result signal only through the map belonging to the active
    /// drawing: on the sheet in view where it draws the net, else on the
    /// first sheet that does, which comes forward.
    ///
    /// Only a Results surface asks this, so no canvas gesture can be under
    /// way on the sheet being left.
    pub fn select_signal_conductor(&mut self, signal: &str) -> Result<String, LocateSignalError> {
        let located = self.select_signal_conductor_on_active_sheet(signal);
        let Err(LocateSignalError::UnknownNet(leaf)) = &located else {
            return located;
        };
        let Some(sheet) = self.other_sheet_drawing_net(leaf) else {
            return located;
        };
        if self.activate_sheet(sheet, |_| {}).is_err() {
            return located;
        }
        self.select_signal_conductor_on_active_sheet(signal)
    }

    /// The first sheet in catalog order, other than the one in view, whose
    /// retained geometry draws the net `leaf`.
    fn other_sheet_drawing_net(&self, leaf: &str) -> Option<SheetId> {
        if !self.result_mapping_is_current() {
            return None;
        }
        let active = self.active_sheet_id();
        self.multi_sheet_catalog()?
            .sheets()
            .iter()
            .map(|sheet| sheet.id())
            .filter(|id| Some(*id) != active)
            .find(|id| self.sheet_draws_net(Some(*id), leaf))
    }

    /// Whether the retained geometry of the open drawing draws the net
    /// `leaf` on any of its sheets, which is what a locate can reach.
    pub fn drawing_draws_net(&self, leaf: &str) -> bool {
        self.sheet_draws_net(self.active_sheet_id(), leaf)
            || self.multi_sheet_catalog().is_some_and(|catalog| {
                catalog
                    .sheets()
                    .iter()
                    .any(|sheet| self.sheet_draws_net(Some(sheet.id()), leaf))
            })
    }

    fn sheet_draws_net(&self, sheet: Option<SheetId>, leaf: &str) -> bool {
        self.current_sheet_net_geometry(sheet)
            .is_some_and(|geometry| {
                geometry
                    .net_to_points
                    .iter()
                    .any(|(name, points)| name.eq_ignore_ascii_case(leaf) && !points.is_empty())
            })
    }

    fn select_signal_conductor_on_active_sheet(
        &mut self,
        signal: &str,
    ) -> Result<String, LocateSignalError> {
        let occurrence = self.workspace.content.occurrence_path();
        let sheet = self.active_sheet_id();
        let topology = self.schematic.topology_version();
        let key = self.workspace.content.active_schematic_reference().key();
        let (document, editor) = self.schematic.document_and_editor();
        let view = cross_probe::CrossProbeView {
            document,
            sheet_catalog: self.workspace.content.design_management.sheet_catalog(&key),
            occurrence: &occurrence,
            net_to_points: self
                .simulation
                .source
                .cross_probe
                .on_sheet_at(
                    &self.workspace.content.active_view,
                    self.workspace.content.occurrence_root(),
                    &occurrence,
                    topology,
                    sheet,
                )
                .map(|geometry| &geometry.net_to_points),
        };
        cross_probe::select_signal_conductor(&view, editor, signal)
    }

    /// Show a result signal where the drawing in front carries it: a net's
    /// conductor, the part a current flows through, or, for a current read at
    /// one pin, that pin of its part. The sheet that draws it comes forward.
    /// Read only through a map current for the drawing at this occurrence;
    /// a signal read in another occurrence says which.
    pub fn select_signal_on_drawing(
        &mut self,
        signal: &str,
    ) -> Result<SignalPlace, LocateSignalError> {
        if cross_probe::probed_device(signal).is_none() {
            return self
                .select_signal_conductor(signal)
                .map(SignalPlace::Conductor);
        }
        let (component, _, name) = self.locate_signal_device(signal)?;
        if let Some(sheet) = self
            .multi_sheet_catalog()
            .and_then(|catalog| catalog.sheet_for_object(component))
            && self.active_sheet_id() != Some(sheet)
            && self.activate_sheet(sheet, |_| {}).is_err()
        {
            return Err(LocateSignalError::UnknownDevice(name));
        }
        let symbols = self.schematic_symbol_context();
        let Some(part) = self
            .schematic
            .document()
            .components
            .iter()
            .find(|part| part.id == component)
            .cloned()
        else {
            return Err(LocateSignalError::UnknownDevice(name));
        };
        let terminals = symbols.named_terminal_points(&part);
        let pin = cross_probe::probed_pin(signal)
            .and_then(|pin| cross_probe::drawn_pin(&terminals, pin))
            .cloned();
        let occurrence = self.workspace.content.occurrence_path();
        let sheet = self.active_sheet_id();
        let topology = self.schematic.topology_version();
        let key = self.workspace.content.active_schematic_reference().key();
        let (document, editor) = self.schematic.document_and_editor();
        let view = cross_probe::CrossProbeView {
            document,
            sheet_catalog: self.workspace.content.design_management.sheet_catalog(&key),
            occurrence: &occurrence,
            net_to_points: self
                .simulation
                .source
                .cross_probe
                .on_sheet_at(
                    &self.workspace.content.active_view,
                    self.workspace.content.occurrence_root(),
                    &occurrence,
                    topology,
                    sheet,
                )
                .map(|geometry| &geometry.net_to_points),
        };
        cross_probe::select_signal_part(&view, editor, &part, pin.as_ref().map(|(_, at)| *at));
        Ok(match pin {
            Some((pin, _)) => SignalPlace::Pin { part: name, pin },
            None => SignalPlace::Part(name),
        })
    }

    /// The scope the shown run read `signal` in when it is not the occurrence
    /// the tab in front is editing, as the engine spells it. `None` when the
    /// signal is read here, or names nothing the schematic draws.
    pub fn signal_read_elsewhere(&self, signal: &str) -> Option<crate::state::InstancePath> {
        let ran = self.simulation.source.cross_probe.source_reference.as_ref();
        self.signal_read_outside(ran, signal)
    }

    /// [`Self::signal_read_elsewhere`] for a signal of the design drawn from
    /// `root`, where that is known.
    pub fn signal_read_outside(
        &self,
        root: Option<&CellViewRef>,
        signal: &str,
    ) -> Option<crate::state::InstancePath> {
        let scope = cross_probe::signal_scope(signal)?;
        let content = &self.workspace.content;
        let in_front = root.is_none_or(|root| {
            content
                .occurrence_root()
                .key()
                .eq_ignore_ascii_case(&root.key())
        }) && scope.same_engine_scope(&content.occurrence_path());
        (!in_front).then_some(scope)
    }

    /// The drawn part a current trace is read through, on the open drawing
    /// at the occurrence in front: its id, where it sits and the name the
    /// drawing gives it. Read only through a map current for the drawing, by
    /// [`cross_probe::locate_signal_device`]'s rules.
    pub fn locate_signal_device(
        &self,
        signal: &str,
    ) -> Result<(u64, Point, String), LocateSignalError> {
        let occurrence = self.workspace.content.occurrence_path();
        let key = self.workspace.content.active_schematic_reference().key();
        let view = cross_probe::CrossProbeView {
            document: self.schematic.document(),
            sheet_catalog: self.workspace.content.design_management.sheet_catalog(&key),
            occurrence: &occurrence,
            net_to_points: self
                .active_sheet_net_geometry()
                .map(|geometry| &geometry.net_to_points),
        };
        cross_probe::locate_signal_device(&view, signal)
            .map(|component| (component.id, component.pos, component.name.clone()))
    }

    /// Whether the retained cross-probe map belongs to the open cell as it is
    /// drawn right now, at the occurrence the tab is editing: the design root,
    /// or a block descended into.
    pub fn result_mapping_is_current(&self) -> bool {
        self.simulation.source.cross_probe.is_current_at(
            &self.workspace.content.active_view,
            self.workspace.content.occurrence_root(),
            &self.workspace.content.occurrence_path(),
            self.schematic.topology_version(),
        )
    }

    /// The topology revision `reference` is drawn at now: the drawing in
    /// front's own, or the buffer the workspace keeps of it.
    pub(in crate::workbench) fn drawn_topology(&self, reference: &CellViewRef) -> Option<u64> {
        if *reference == self.workspace.content.active_view {
            return Some(self.schematic.topology_version());
        }
        let key = reference.key();
        self.workspace
            .content
            .schematic_buffers
            .iter()
            .find(|(buffer, _)| buffer.eq_ignore_ascii_case(&key))
            .map(|(_, schematic)| schematic.topology_version())
    }

    /// Install the cross-probe map a starting run captured, each drawing it
    /// was read off stamped with the topology it is drawn at now rather than
    /// the one its execution copy carries. A run starts only on a design
    /// unchanged since it was prepared, so that is the drawing it read; but
    /// preparing it repairs the copy (a wire of one point dropped, the
    /// connections recalculated) and counts the repair as an edit, which
    /// left the map current for no drawing the reader sees: no wire took a
    /// plotted trace's colour after a run.
    pub fn install_run_cross_probe(
        &mut self,
        source_reference: CellViewRef,
        sheets: rspice_simulation::netlist_gen::SheetNetGeometries,
        topology_version: u64,
        mut masters: Vec<rspice_simulation::netlist_gen::MasterCrossProbe>,
    ) {
        let topology = self
            .drawn_topology(&source_reference)
            .unwrap_or(topology_version);
        for master in &mut masters {
            if let Some(drawn) = self.drawn_topology(&master.reference) {
                master.topology_version = drawn;
            }
        }
        self.simulation
            .source
            .cross_probe
            .install(source_reference, sheets, topology, masters);
    }

    /// The cross-probe map as a session keeps it, while it is current for
    /// the drawings the session keeps beside it.
    pub fn kept_cross_probe(&self) -> Option<KeptCrossProbe> {
        self.simulation
            .source
            .cross_probe
            .kept(|reference| self.drawn_topology(reference))
    }

    /// Put back the map a session kept, once the drawings it was kept with
    /// are restored: the shown run's signals find their wires again without
    /// another run.
    pub fn restore_cross_probe(&mut self, kept: KeptCrossProbe) {
        let mut map = std::mem::take(&mut self.simulation.source.cross_probe);
        map.restore(kept, |reference| self.drawn_topology(reference));
        self.simulation.source.cross_probe = map;
    }

    /// The net geometry the active sheet draws, in its own coordinates, while
    /// the retained map is current for it.
    pub fn active_sheet_net_geometry(&self) -> Option<&SheetNetGeometry> {
        self.current_sheet_net_geometry(self.active_sheet_id())
    }

    /// The net geometry `sheet` of the open drawing draws, while the retained
    /// map is current for the drawing at the occurrence in front.
    fn current_sheet_net_geometry(&self, sheet: Option<SheetId>) -> Option<&SheetNetGeometry> {
        self.simulation.source.cross_probe.on_sheet_at(
            &self.workspace.content.active_view,
            self.workspace.content.occurrence_root(),
            &self.workspace.content.occurrence_path(),
            self.schematic.topology_version(),
            sheet,
        )
    }
}
