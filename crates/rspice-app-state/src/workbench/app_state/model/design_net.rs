//! The nets of the open cell view as the design resolves them: the one the
//! selection names, and showing one of them on the drawing.

use std::collections::HashSet;
use std::sync::Arc;

use rspice_design::connectivity::summary::{DesignNet, projection_net_numbers, projection_nets};

use super::Model;
use crate::state::{Point, Selection, SheetId};
use rspice_schematic_editor::view::cross_probe::bus_bit_segments;
use rspice_schematic_editor::view::design_view::object_is_on_active_sheet;

impl Model {
    /// The nets of the open cell view as the configured design resolves
    /// them: the names generation writes, so a net named on a generated line
    /// is found among them. An unresolved configuration has none, rather
    /// than names the generator would never write.
    #[must_use]
    pub fn active_design_nets(&self) -> Arc<Vec<DesignNet>> {
        let view = &self.workspace.content.active_view;
        match self
            .workspace
            .design_projection(&self.library_manager, view, &self.schematic)
        {
            Ok(projection) => {
                projection_nets(self.library_manager.catalog(), &projection, &view.key())
            }
            Err(error) => {
                log::warn!("The open cell view has no design projection: {error}");
                Arc::new(Vec::new())
            }
        }
    }

    /// Keep with the open drawing what each net nobody named is called, once
    /// an edit is over, so the next edit leaves the nets their names. Reads
    /// the nets only when the drawing changed since they were last kept.
    pub fn keep_net_numbers(&mut self) {
        if !self.net_numbers_due() {
            return;
        }
        let view = &self.workspace.content.active_view;
        // The generator writes no name for a design it cannot resolve.
        let projection =
            self.workspace
                .design_projection(&self.library_manager, view, &self.schematic);
        if let Ok(projection) = projection {
            let catalog = self.library_manager.catalog();
            let numbers = projection_net_numbers(catalog, &projection, &view.key());
            self.schematic.keep_automatic_nets(&numbers);
        }
        self.schematic.session.net_numbers_kept_at = Some(self.schematic.topology_version());
    }

    /// Whether an edit is over whose nets [`Self::keep_net_numbers`] has not
    /// read yet.
    pub fn net_numbers_due(&self) -> bool {
        let session = &self.schematic.session;
        !session.read_only
            && session.net_numbers_kept_at != Some(self.schematic.topology_version())
            && !self.schematic.has_pending_operation()
    }

    /// Keep the net highlight on its net after an edit: a wire drawn onto the
    /// lit net lights, and a cut leaves lit only the part that is still that
    /// net. Reads the nets only when the document changed since the light was
    /// last read, and not while a gesture is changing it: the light stands
    /// until the drop.
    pub fn follow_net_highlight(&mut self) {
        if self.canvas_gesture_in_progress() {
            return;
        }
        let version = (
            self.schematic.topology_version(),
            self.schematic.content_version(),
        );
        if self
            .schematic
            .session
            .editor
            .net_highlight
            .is_followed_at(version)
        {
            return;
        }
        let nets = self.active_design_nets();
        self.schematic
            .session
            .editor
            .net_highlight
            .follow(&nets, version);
    }

    /// Select the net of this name on the drawing on screen, light it, and
    /// centre the view on its label, wire, bus or attached instance, on the
    /// sheet that draws it. Whether the open cell view has a net of that
    /// name; when it has none, nothing changes.
    ///
    /// Only a page that hands Design a net asks this, so no canvas gesture
    /// can be under way on the sheet being left.
    pub fn show_design_net(&mut self, name: &str) -> bool {
        let nets = self.active_design_nets();
        let Some(net) = nets.iter().find(|net| net.name.eq_ignore_ascii_case(name)) else {
            return false;
        };
        let selection = self.design_net_selection(
            &[&net.name],
            &net.wire_ids,
            net.terminals.iter().map(|pin| pin.component_id),
        );
        if selection.is_empty() && net.name.contains('#') {
            return false;
        }
        let place = self.net_place(&[&net.name], &selection);
        if let Some((_, Some(sheet))) = place
            && self.activate_sheet(sheet, |_| {}).is_err()
        {
            return false;
        }
        let editor = &mut self.schematic.session.editor;
        editor.selection = selection;
        editor
            .net_highlight
            .highlight_named_wires(&net.name, net.wire_ids.iter().copied().collect());
        editor.center_request = place.map(|(point, _)| point);
        true
    }

    /// The sheet of the open drawing that draws `object_id`; `None` where the
    /// drawing has one sheet or no sheet claims the object.
    #[must_use]
    pub fn sheet_drawing(&self, object_id: u64) -> Option<SheetId> {
        self.multi_sheet_catalog()?.sheet_for_object(object_id)
    }

    /// Where the open drawing shows the nets `names`, whose wires, buses and
    /// pins `selection` holds: the first of their labels, wires, buses or
    /// pins that the sheet in view draws, or else the first another sheet
    /// draws, with that sheet. A net that crosses sheets stays on the sheet
    /// in view where it is drawn there.
    #[must_use]
    pub fn net_place(
        &self,
        names: &[&str],
        selection: &Selection,
    ) -> Option<(Point, Option<SheetId>)> {
        let document = self.schematic.document();
        let labels = document
            .net_labels
            .iter()
            .filter(|label| {
                names
                    .iter()
                    .any(|name| label.name.eq_ignore_ascii_case(name))
            })
            .map(|label| (label.id, label.pos));
        let wires = document
            .wires
            .iter()
            .filter(|wire| selection.has_wire(wire.id))
            .filter_map(|wire| Some((wire.id, wire.start()?)));
        let buses = document
            .buses
            .iter()
            .filter(|bus| selection.has_bus(bus.id))
            .filter_map(|bus| Some((bus.id, *bus.points.first()?)));
        let pins = document
            .components
            .iter()
            .filter(|component| selection.has_component(component.id))
            .map(|component| (component.id, component.pos));
        let catalog = self.multi_sheet_catalog();
        let mut elsewhere = None;
        for (id, point) in labels.chain(wires).chain(buses).chain(pins) {
            if object_is_on_active_sheet(catalog, id) {
                return Some((point, None));
            }
            elsewhere = elsewhere.or_else(|| Some((point, self.sheet_drawing(id))));
        }
        elsewhere
    }

    /// The one net the selection on the drawing names: a net the navigator
    /// or the inspector selected whole, a port, or wires, junctions and net
    /// labels that all lie on one net. `None` for an instance, for nothing
    /// and for a selection spanning two nets.
    #[must_use]
    pub fn selected_design_net(&self) -> Option<String> {
        let editor = &self.schematic.session.editor;
        if editor.net_highlight.selected_net_name.is_some()
            && let Some(name) = self.selected_whole_net(&self.active_design_nets())
        {
            return Some(name);
        }
        if let Some(component_id) = editor.selection.single_component() {
            return self
                .schematic
                .document()
                .components
                .iter()
                .find(|component| component.id == component_id)?
                .port_spec()
                .map(|port| port.name);
        }
        if !conductor_selection(&editor.selection) {
            return None;
        }
        self.selected_conductor_net(&self.active_design_nets())
    }

    /// Prefer a scalar tap's wire, then the bus carrying a projected bit.
    /// Selecting the attached instances would also select every other bit.
    pub fn design_net_selection(
        &self,
        names: &[&str],
        wire_ids: &[u64],
        component_ids: impl IntoIterator<Item = u64>,
    ) -> Selection {
        let mut selection = Selection::default();
        for wire_id in wire_ids {
            selection.select_wire(*wire_id);
        }
        if wire_ids.is_empty() {
            for name in names {
                for bus in bus_bit_segments(self.schematic.document(), name) {
                    selection.select_bus(bus.id);
                }
            }
            if selection.buses.is_empty() && !names.iter().any(|name| name.contains('#')) {
                for component_id in component_ids {
                    selection.select_component(component_id);
                }
            }
        }
        selection
    }

    /// Check the highlighted name and every selected object against the current drawing.
    pub fn whole_net_selection_matches(&self, net: &DesignNet) -> bool {
        let editor = &self.schematic.session.editor;
        if !editor
            .net_highlight
            .selected_net_name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(&net.name))
        {
            return false;
        }

        let expected = self.design_net_selection(
            &[&net.name],
            &net.wire_ids,
            net.terminals.iter().map(|pin| pin.component_id),
        );
        !expected.is_empty()
            && editor.net_highlight.highlighted_wires == expected.wires
            && editor.selection == expected
    }

    /// The net a navigator or inspector row selected, while the selection
    /// and the light are still exactly what it set.
    #[must_use]
    pub fn selected_whole_net(&self, nets: &[DesignNet]) -> Option<String> {
        let editor = &self.schematic.session.editor;
        let name = editor.net_highlight.selected_net_name.as_deref()?;
        let net = nets
            .iter()
            .find(|net| net.name.eq_ignore_ascii_case(name))?;
        self.whole_net_selection_matches(net)
            .then(|| net.name.clone())
    }

    /// The one net the selected wires, junctions and net labels lie on.
    fn selected_conductor_net(&self, nets: &[DesignNet]) -> Option<String> {
        let selection = &self.schematic.session.editor.selection;
        let document = self.schematic.document();
        let mut resolved: Option<String> = None;
        let mut accept = |candidate: &str| -> bool {
            match resolved.as_deref() {
                Some(existing) => existing.eq_ignore_ascii_case(candidate),
                None => {
                    resolved = Some(candidate.to_owned());
                    true
                }
            }
        };
        for label in &document.net_labels {
            if selection.net_labels.contains(&label.id) && !accept(&label.name) {
                return None;
            }
        }
        let mut wire_ids = selection.wires.iter().copied().collect::<HashSet<_>>();
        wire_ids.extend(
            selection
                .wire_segments
                .iter()
                .map(|segment| segment.wire_id),
        );
        wire_ids.extend(selection.wire_vertices.iter().map(|vertex| vertex.wire_id));
        for wire_id in wire_ids {
            let Some(net) = nets.iter().find(|net| net.wire_ids.contains(&wire_id)) else {
                continue;
            };
            if !accept(&net.name) {
                return None;
            }
        }
        let sheets = self.active_sheet_catalog();
        let on_sheet = |id| object_is_on_active_sheet(sheets, id);
        for junction in &selection.junctions {
            let mut names = document
                .wires
                .iter()
                .filter(|wire| wire.contains_point(junction.pos) && on_sheet(wire.id))
                .filter_map(|wire| {
                    nets.iter()
                        .find(|net| net.wire_ids.contains(&wire.id))
                        .map(|net| net.name.as_str())
                });
            if let Some(name) = names.next()
                && (!accept(name) || names.any(|candidate| !accept(candidate)))
            {
                return None;
            }
        }
        resolved
    }
}

/// Whether the selection is conductors alone: wires, their segments and
/// vertices, junctions and net labels, with no instance or other object.
fn conductor_selection(selection: &crate::state::Selection) -> bool {
    let has_conductor = !selection.wires.is_empty()
        || !selection.wire_segments.is_empty()
        || !selection.wire_vertices.is_empty()
        || !selection.junctions.is_empty()
        || !selection.net_labels.is_empty();
    has_conductor
        && selection.components.is_empty()
        && selection.buses.is_empty()
        && selection.bus_taps.is_empty()
        && selection.design_notes.is_empty()
        && selection.documentation_shapes.is_empty()
        && selection.probes.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::simulation::table_route::generate_netlist;
    use crate::state::{ComponentType, Point};

    #[test]
    fn a_bit_outside_a_sparse_declaration_never_matches_an_empty_selection() {
        use crate::state::{Bus, BusDeclaration};
        use rspice_design::connectivity::summary::NetClass;
        let mut model = Model::session_start();
        model.schematic.document_mut_for_test().buses.push(
            Bus::segment(
                9,
                Point::origin(),
                Point::new(80, 0),
                Some(BusDeclaration::parse("RX[7:4]").unwrap()),
            )
            .unwrap(),
        );
        let mut bit = DesignNet {
            name: "RX#2".to_owned(),
            authored_name: true,
            other_names: Vec::new(),
            class: NetClass::Signal,
            terminals: vec![],
            port: None,
            wire_ids: vec![],
            domain: Default::default(),
        };
        model
            .schematic
            .session
            .editor
            .net_highlight
            .highlight_named_wires(&bit.name, HashSet::new());
        assert!(
            model
                .design_net_selection(&[&bit.name], &[], [2, 3])
                .is_empty()
        );
        assert_eq!(model.selected_whole_net(std::slice::from_ref(&bit)), None);
        bit.name = "RX#5".to_owned();
        model
            .schematic
            .session
            .editor
            .net_highlight
            .highlight_named_wires(&bit.name, HashSet::new());
        model.schematic.session.editor.selection.select_only_bus(9);
        assert_eq!(model.selected_whole_net(&[bit]).as_deref(), Some("RX#5"));
    }

    /// An output names a net nobody named by its number, and so does the
    /// deck. A source added further left has both of its nets numbered after
    /// it, an undo gives the drawing back as it was, and keeping the numbers
    /// is no edit.
    #[test]
    fn a_source_added_further_left_leaves_every_net_its_name() {
        let mut model = Model::session_start();
        for x in [200, 400] {
            let at = Point::new(x, 100);
            model.schematic.add_component(ComponentType::Resistor, at);
        }
        let cards = |model: &Model| -> Vec<String> {
            let deck = generate_netlist(&model.schematic);
            let parts = deck.netlist.lines().filter(|line| line.starts_with('R'));
            parts.map(str::to_owned).collect()
        };
        let edits = |model: &Model| {
            let steps = model.schematic.history().undo_count();
            (steps, model.schematic.content_stamp())
        };
        let drawn = edits(&model);
        model.keep_net_numbers();
        assert_eq!(edits(&model), drawn);
        assert!(!model.schematic.document().automatic_nets.is_empty());
        let before = cards(&model);
        assert_eq!(before.len(), 2, "{before:?}");

        model.schematic.with_undo("place", |schematic| {
            let at = Point::new(-400, 100);
            schematic.add_component(ComponentType::VoltageSource, at);
        });
        model.keep_net_numbers();
        assert_eq!(cards(&model), before);
        let numbers = model.schematic.document().automatic_nets.clone();

        assert!(model.schematic.undo());
        assert_eq!(edits(&model).0, drawn.0);
        assert_eq!(cards(&model), before);
        let given = &model.schematic.document().automatic_nets;
        assert_eq!(given.given(), numbers.given());
    }
}
