//! Resolved symbol geometry and selection queries over a borrowed design view.

use super::geometry::{point_in_rect, rects_intersect, segment_intersects_rect};
use super::resolved_symbol_render::{resolved_symbol_stands_at, resolved_symbol_world_bounds};
use super::{design_notes, documentation_shapes, net_labels};
use rspice_design::{
    resolved_symbol::{ResolvedCellSymbol, ResolvedSymbolSource},
    schematic::{
        component::{Component, LibraryCellInstance},
        component_display::SchematicParameterLabelVisibility,
        component_type::ComponentType,
        document::SchematicDocument,
        probe::SchematicProbe,
        selection::Selection,
    },
    symbol_resolver::SymbolResolver,
};
use rspice_design_model::Point;
use std::borrow::Borrow;
use std::collections::HashMap;

/// One drawn object, as [`SchematicSymbolContext::bounds_where`] offers it to
/// its filter.
#[derive(Clone, Copy)]
enum BoundedObject {
    Component(u64),
    Wire(u64),
    Bus(u64),
    BusTap(u64),
    Junction(Point),
    NetLabel(u64),
    DesignNote(u64),
    DocumentationShape(u64),
    Probe(u64),
}

impl BoundedObject {
    fn is_selected(self, selection: &Selection) -> bool {
        match self {
            Self::Component(id) => selection.has_component(id),
            Self::Wire(id) => {
                selection.has_wire(id)
                    || selection
                        .wire_segments
                        .iter()
                        .any(|segment| segment.wire_id == id)
                    || selection
                        .wire_vertices
                        .iter()
                        .any(|vertex| vertex.wire_id == id)
            }
            Self::Bus(id) => selection.has_bus(id),
            Self::BusTap(id) => selection.has_bus_tap(id),
            Self::Junction(pos) => selection.has_junction(pos),
            Self::NetLabel(id) => selection.has_net_label(id),
            Self::DesignNote(id) => selection.has_design_note(id),
            Self::DocumentationShape(id) => selection.has_documentation_shape(id),
            Self::Probe(id) => selection.has_probe(id),
        }
    }
}

#[derive(Default)]
pub struct SchematicSymbolContext {
    resolved_by_component_id: HashMap<u64, ResolvedCellSymbol>,
    resolved_by_binding: Vec<(LibraryCellInstance, ResolvedCellSymbol)>,
    pending_library_symbol: Option<ResolvedCellSymbol>,
    revision: u64,
}

impl SchematicSymbolContext {
    /// Resolve authored instance and placement symbols against one design view.
    /// `revision` is the caller's cache revision for these library/buffer inputs.
    pub fn new<S: AsRef<SchematicDocument>>(
        document: &SchematicDocument,
        pending_library_cell: Option<&LibraryCellInstance>,
        resolver: &SymbolResolver<'_, S>,
        revision: u64,
    ) -> Self {
        let mut resolved_by_component_id = HashMap::new();
        let mut resolved_by_binding: Vec<(LibraryCellInstance, ResolvedCellSymbol)> = Vec::new();
        // Instances of one cell share a binding, and a binding resolves the
        // same every time: each is resolved once, not once per instance.
        let mut unresolved: Vec<&LibraryCellInstance> = Vec::new();
        for component in document
            .components
            .iter()
            .filter(|component| component.kind == ComponentType::CellInstance)
        {
            let Some(binding) = component.library_cell.as_ref() else {
                continue;
            };
            if let Some((_, resolved)) = resolved_by_binding
                .iter()
                .find(|(candidate, _)| candidate == binding)
            {
                resolved_by_component_id.insert(component.id, resolved.clone());
                continue;
            }
            if unresolved.contains(&binding) {
                continue;
            }
            let Some(resolved) = resolver
                .resolve_binding(binding)
                .filter(|symbol| symbol.source() == ResolvedSymbolSource::Authored)
            else {
                unresolved.push(binding);
                continue;
            };
            resolved_by_component_id.insert(component.id, resolved.clone());
            resolved_by_binding.push((binding.clone(), resolved));
        }
        let pending_library_symbol = pending_library_cell
            .and_then(|binding| resolver.resolve_binding(binding))
            .filter(|symbol| symbol.source() == ResolvedSymbolSource::Authored);

        Self {
            resolved_by_component_id,
            resolved_by_binding,
            pending_library_symbol,
            revision,
        }
    }

    /// For placed instances in this frame's document. A missing entry is
    /// unresolved, so a pointer preview need not search the binding list.
    pub(super) fn placed_symbol(&self, id: u64) -> Option<&ResolvedCellSymbol> {
        self.resolved_by_component_id.get(&id)
    }

    pub fn resolved_symbol(&self, component: &Component) -> Option<&ResolvedCellSymbol> {
        self.placed_symbol(component.id)
            .or_else(|| self.resolved_binding_symbol(component.library_cell.as_ref()?))
    }

    /// The authored symbol an instance bound to `binding` is drawn with. A
    /// connectivity extraction that resolves terminals through this judges
    /// the pins where the canvas draws them.
    pub fn resolved_binding_symbol(
        &self,
        binding: &LibraryCellInstance,
    ) -> Option<&ResolvedCellSymbol> {
        self.resolved_by_binding
            .iter()
            .find_map(|(candidate, symbol)| (candidate == binding).then_some(symbol))
    }

    pub fn pending_library_symbol(&self) -> Option<&ResolvedCellSymbol> {
        self.pending_library_symbol.as_ref()
    }

    pub const fn revision(&self) -> u64 {
        self.revision
    }

    pub fn terminal_points(&self, component: &Component) -> Vec<Point> {
        component
            .terminal_positions_resolved(self.resolved_symbol(component))
            .into_iter()
            .map(|(_, position)| position)
            .collect()
    }

    /// Where `component`'s no-connect crosses stand: the end of each pin it
    /// marks, resolved as its terminals are.
    pub fn no_connect_points(&self, component: &Component) -> Vec<Point> {
        component.no_connect_terminals(self.resolved_symbol(component))
    }

    pub fn named_terminal_points(&self, component: &Component) -> Vec<(String, Point)> {
        component
            .terminal_positions_resolved(self.resolved_symbol(component))
            .into_iter()
            .map(|(name, position)| (name.to_owned(), position))
            .collect()
    }

    /// Authoritative world bounds of the rendered instance, including custom
    /// symbol artwork. Geometry editors use this same extent so validation can
    /// never route through shapes that the user can see on the canvas.
    pub fn component_bounds_tuple(&self, component: &Component) -> (i32, i32, i32, i32) {
        let (min, max) = self.component_bounds(component);
        (min.x, min.y, max.x, max.y)
    }

    /// The topmost of `components` with a terminal at `pos`. The components
    /// may be owned or borrowed, so a caller narrowing a document's
    /// components to one sheet need not copy them.
    pub fn component_at_resolved_terminal<C: Borrow<Component>>(
        &self,
        components: &[C],
        pos: Point,
    ) -> Option<u64> {
        // Topmost first: instances paint in document order, so the last one
        // is the one on top.
        components
            .iter()
            .map(<C as Borrow<Component>>::borrow)
            .rev()
            .find(|component| self.terminal_points(component).contains(&pos))
            .map(|component| component.id)
    }

    /// The topmost of `components` with a terminal at `pos`, else the topmost
    /// drawn there.
    pub fn component_at_resolved_symbol<C: Borrow<Component>>(
        &self,
        components: &[C],
        pos: Point,
    ) -> Option<u64> {
        self.component_at_resolved_terminal(components, pos)
            .or_else(|| {
                components
                    .iter()
                    .map(<C as Borrow<Component>>::borrow)
                    .rev()
                    .find(|component| self.component_stands_at(component, pos))
                    .map(|component| component.id)
            })
    }

    pub(super) fn component_stands_at(&self, component: &Component, pos: Point) -> bool {
        if let Some(symbol) = self.resolved_symbol(component) {
            return resolved_symbol_stands_at(component, symbol, pos);
        }
        let (min_x, min_y, max_x, max_y) = component.bounding_box();
        pos.x >= min_x && pos.x <= max_x && pos.y >= min_y && pos.y <= max_y
    }

    pub fn component_bounds(&self, component: &Component) -> (Point, Point) {
        if let Some(symbol) = self.resolved_symbol(component)
            && let Some(bounds) = resolved_symbol_world_bounds(component, symbol)
        {
            return bounds;
        }
        let (min_x, min_y, max_x, max_y) = component.bounding_box();
        (Point::new(min_x, min_y), Point::new(max_x, max_y))
    }

    pub fn content_bounds(&self, document: &SchematicDocument) -> Option<(i32, i32, i32, i32)> {
        self.bounds_where(document, |_| true, SchematicProbe::world_bounds, true)
    }

    /// The world bounds of the objects `on_sheet` keeps: the open sheet's,
    /// where the document holds every sheet of a cell view. `None` when that
    /// sheet holds nothing drawn.
    pub fn sheet_content_bounds(
        &self,
        document: &SchematicDocument,
        on_sheet: impl Fn(u64) -> bool,
    ) -> Option<(i32, i32, i32, i32)> {
        self.bounds_where(
            document,
            |object| match object {
                BoundedObject::Component(id)
                | BoundedObject::Wire(id)
                | BoundedObject::Bus(id)
                | BoundedObject::BusTap(id)
                | BoundedObject::NetLabel(id)
                | BoundedObject::DesignNote(id)
                | BoundedObject::DocumentationShape(id)
                | BoundedObject::Probe(id) => on_sheet(id),
                // A dot is named by where it sits; it counts when a dot of the
                // open sheet sits there.
                BoundedObject::Junction(pos) => document
                    .junctions
                    .iter()
                    .any(|junction| junction.pos == pos && on_sheet(junction.id)),
            },
            SchematicProbe::world_bounds,
            true,
        )
    }

    /// The world bounds of what `selection` holds, `None` when it holds
    /// nothing drawn. A probe counts by its marker and reference as drawn.
    pub fn selection_bounds(
        &self,
        document: &SchematicDocument,
        selection: &Selection,
    ) -> Option<(i32, i32, i32, i32)> {
        let selected = |object: BoundedObject| object.is_selected(selection);
        self.bounds_where(document, selected, SchematicProbe::layout_bounds, true)
    }

    /// The bounds a turn of `selection` takes its middle from: the bodies of
    /// its parts, its conductors and shapes, and the point each name, note
    /// and probe stands at. Lettering is left out: it is laid out afresh
    /// after each turn, so it would give each turn another middle.
    pub fn turned_bounds(
        &self,
        document: &SchematicDocument,
        selection: &Selection,
    ) -> Option<(i32, i32, i32, i32)> {
        self.bounds_where(
            document,
            |object| object.is_selected(selection),
            |probe| (probe.position, probe.position),
            false,
        )
    }

    fn bounds_where(
        &self,
        document: &SchematicDocument,
        mut keep: impl FnMut(BoundedObject) -> bool,
        probe_bounds: fn(&SchematicProbe) -> (Point, Point),
        lettering: bool,
    ) -> Option<(i32, i32, i32, i32)> {
        let mut bounds: Option<(i32, i32, i32, i32)> = None;
        let mut include = |min: Point, max: Point| {
            bounds = Some(match bounds {
                None => (min.x, min.y, max.x, max.y),
                Some((min_x, min_y, max_x, max_y)) => (
                    min_x.min(min.x),
                    min_y.min(min.y),
                    max_x.max(max.x),
                    max_y.max(max.y),
                ),
            });
        };

        for component in &document.components {
            if keep(BoundedObject::Component(component.id)) {
                let (min, max) = self.component_bounds(component);
                include(min, max);
                if !lettering {
                    continue;
                }
                // Its name and value too, as the canvas letters them when it
                // shows both: what frames a drawing frames what it reads.
                for rect in super::instance_text::lettering_boxes(
                    component,
                    self,
                    SchematicParameterLabelVisibility::NamesAndValues,
                ) {
                    include(
                        Point::new(rect.min.x.floor() as i32, rect.min.y.floor() as i32),
                        Point::new(rect.max.x.ceil() as i32, rect.max.y.ceil() as i32),
                    );
                }
            }
        }

        for wire in document
            .wires
            .iter()
            .filter(|wire| keep(BoundedObject::Wire(wire.id)))
        {
            for point in &wire.points {
                include(*point, *point);
            }
        }

        for bus in document
            .buses
            .iter()
            .filter(|bus| keep(BoundedObject::Bus(bus.id)))
        {
            for point in &bus.points {
                include(*point, *point);
            }
        }

        for tap in document
            .bus_taps
            .iter()
            .filter(|tap| keep(BoundedObject::BusTap(tap.id)))
        {
            for point in crate::bus_geometry::bus_tap_route_points(tap) {
                include(point, point);
            }
        }

        for junction in &document.junctions {
            if keep(BoundedObject::Junction(junction.pos)) {
                include(junction.pos, junction.pos);
            }
        }

        for label in &document.net_labels {
            if keep(BoundedObject::NetLabel(label.id)) {
                let (min, max) = if lettering {
                    net_labels::world_bounds(label)
                } else {
                    (label.pos, label.pos)
                };
                include(min, max);
            }
        }

        for note in &document.design_notes {
            if keep(BoundedObject::DesignNote(note.id)) {
                let (min, max) = if lettering {
                    design_notes::conservative_world_bounds(note)
                } else {
                    (note.pos, note.pos)
                };
                include(min, max);
            }
        }

        for shape in &document.documentation_shapes {
            if keep(BoundedObject::DocumentationShape(shape.id)) {
                let (min, max) = documentation_shapes::world_bounds(shape);
                include(min, max);
            }
        }

        for probe in &document.probes {
            if keep(BoundedObject::Probe(probe.id)) {
                let (min, max) = probe_bounds(probe);
                include(min, max);
            }
        }

        bounds
    }

    pub fn select_in_rect(
        &self,
        document: &SchematicDocument,
        selection: &mut Selection,
        window: SelectionWindow,
        add_to_selection: bool,
    ) -> usize {
        if !add_to_selection {
            selection.clear();
        }

        let mut count = 0;

        for component in &document.components {
            if window.takes_component(self, component) && !selection.has_component(component.id) {
                selection.select_component(component.id);
                count += 1;
            }
        }

        for wire in &document.wires {
            if window.takes_polyline(&wire.points) && !selection.has_wire(wire.id) {
                selection.select_wire(wire.id);
                count += 1;
            }
        }

        for bus in &document.buses {
            if window.takes_polyline(&bus.points) && !selection.has_bus(bus.id) {
                selection.select_bus(bus.id);
                count += 1;
            }
        }

        for tap in &document.bus_taps {
            if window.takes_polyline(&crate::bus_geometry::bus_tap_route_points(tap))
                && !selection.has_bus_tap(tap.id)
            {
                selection.select_bus_tap(tap.id);
                count += 1;
            }
        }

        for junction in &document.junctions {
            if window.takes_point(junction.pos) && !selection.has_junction(junction.pos) {
                selection.select_junction(junction.pos);
                count += 1;
            }
        }

        for label in &document.net_labels {
            let (min, max) = net_labels::world_bounds(label);
            if window.takes_bounds(min, max) && !selection.has_net_label(label.id) {
                selection.net_labels.insert(label.id);
                count += 1;
            }
        }

        for note in &document.design_notes {
            let (min, max) = design_notes::conservative_world_bounds(note);
            if window.takes_bounds(min, max) && !selection.has_design_note(note.id) {
                selection.select_design_note(note.id);
                count += 1;
            }
        }

        for shape in &document.documentation_shapes {
            if window.takes_documentation_shape(shape)
                && !selection.has_documentation_shape(shape.id)
            {
                selection.select_documentation_shape(shape.id);
                count += 1;
            }
        }

        for probe in &document.probes {
            let (min, max) = probe.layout_bounds();
            if window.takes_bounds(min, max) && !selection.has_probe(probe.id) {
                selection.select_probe(probe.id);
                count += 1;
            }
        }

        count
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SelectionWindow {
    min_x: i32,
    min_y: i32,
    max_x: i32,
    max_y: i32,
    enclosed_only: bool,
}

impl SelectionWindow {
    pub const fn new(min_x: i32, min_y: i32, max_x: i32, max_y: i32, enclosed_only: bool) -> Self {
        Self {
            min_x,
            min_y,
            max_x,
            max_y,
            enclosed_only,
        }
    }

    /// The window a rubber band selects through: its rectangle, in window
    /// (enclosed only) or crossing mode as the document's policy reads the
    /// drag direction. The live preview and the release both take this one,
    /// so what is drawn selected during the drag is what the release
    /// selects.
    pub fn from_band(
        start: Point,
        current: Point,
        policy: rspice_design::schematic::document_policy::SelectionCrossingPolicy,
    ) -> Self {
        Self::new(
            start.x.min(current.x),
            start.y.min(current.y),
            start.x.max(current.x),
            start.y.max(current.y),
            policy.enclosed_only(current.x >= start.x),
        )
    }

    /// Window mode takes only what lies wholly inside; crossing mode takes
    /// anything it touches.
    pub const fn enclosed_only(&self) -> bool {
        self.enclosed_only
    }

    pub fn takes_point(&self, point: Point) -> bool {
        point_in_rect(point, self.min_x, self.min_y, self.max_x, self.max_y)
    }

    pub fn takes_bounds(&self, min: Point, max: Point) -> bool {
        if self.enclosed_only {
            rect_contains_rect(min, max, self.min_x, self.min_y, self.max_x, self.max_y)
        } else {
            rects_intersect(min, max, self.min_x, self.min_y, self.max_x, self.max_y)
        }
    }

    /// A wire, bus or tap route.
    pub fn takes_polyline(&self, points: &[Point]) -> bool {
        if self.enclosed_only {
            points.iter().all(|point| self.takes_point(*point))
        } else {
            points.windows(2).any(|segment| {
                segment_intersects_rect(
                    segment[0], segment[1], self.min_x, self.min_y, self.max_x, self.max_y,
                )
            })
        }
    }

    pub fn takes_component(&self, symbols: &SchematicSymbolContext, component: &Component) -> bool {
        let (min, max) = symbols.component_bounds(component);
        self.takes_bounds(min, max)
    }

    pub fn takes_documentation_shape(
        &self,
        shape: &rspice_design::schematic::documentation_shape::DocumentationShape,
    ) -> bool {
        documentation_shapes::shape_intersects_rect(
            shape,
            self.min_x,
            self.min_y,
            self.max_x,
            self.max_y,
            self.enclosed_only,
        )
    }
}

fn rect_contains_rect(
    min: Point,
    max: Point,
    min_x: i32,
    min_y: i32,
    max_x: i32,
    max_y: i32,
) -> bool {
    min.x >= min_x && min.y >= min_y && max.x <= max_x && max.y <= max_y
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_design::schematic::{
        design_note::{DesignNote, DesignNoteKind},
        net_label::NetLabel,
        wire::Wire,
    };
    use rspice_design::symbol::{SymbolDocument, SymbolPin, SymbolShape};
    use rspice_design_model::port::{PortDirection, PortSpec};

    fn port(name: &str, direction: PortDirection) -> PortSpec {
        PortSpec {
            name: name.to_owned(),
            direction,
        }
    }

    #[test]
    fn component_at_resolved_symbol_hits_authored_body_outside_generic_bounds() {
        let component = Component::new(1, ComponentType::CellInstance, Point::new(100, 50));
        let symbol = ResolvedCellSymbol::from_authored_document(
            SymbolDocument {
                body: vec![SymbolShape::Polyline {
                    points: vec![Point::new(80, -10), Point::new(120, 10)],
                    closed: false,
                    style: Default::default(),
                }],
                pins: vec![SymbolPin::new(
                    "OUT",
                    PortDirection::Out,
                    Some(Point::new(120, 0)),
                )],
                ..SymbolDocument::default()
            },
            &[port("OUT", PortDirection::Out)],
        );
        let mut resolved_by_component_id = HashMap::new();
        resolved_by_component_id.insert(component.id, symbol);
        let context = SchematicSymbolContext {
            resolved_by_component_id,
            resolved_by_binding: Vec::new(),
            pending_library_symbol: None,
            revision: 0,
        };

        assert_eq!(
            context.component_at_resolved_symbol(&[component], Point::new(200, 50)),
            Some(1)
        );
    }

    /// A part drawn in units is picked at each of them, and a part that
    /// stands between them keeps its own place.
    #[test]
    fn a_part_drawn_in_pieces_is_picked_at_each_and_not_between_them() {
        let box_at = |x: i32| SymbolShape::Rectangle {
            min: Point::new(x, -20),
            max: Point::new(x + 40, 20),
            style: Default::default(),
        };
        let amplifier = Component::new(2, ComponentType::CellInstance, Point::new(0, 0));
        let resistor = Component::new(1, ComponentType::Resistor, Point::new(200, 0));
        let context = SchematicSymbolContext {
            resolved_by_component_id: HashMap::from([(
                amplifier.id,
                ResolvedCellSymbol::from_authored_document(
                    SymbolDocument {
                        body: vec![box_at(0), box_at(80), box_at(400)],
                        ..SymbolDocument::default()
                    },
                    &[],
                ),
            )]),
            resolved_by_binding: Vec::new(),
            pending_library_symbol: None,
            revision: 0,
        };
        let parts = [resistor, amplifier];
        let at = |x: i32| context.component_at_resolved_symbol(&parts, Point::new(x, 5));
        assert_eq!(at(20), Some(2));
        assert_eq!(at(60), Some(2), "two boxes a pitch apart are one piece");
        assert_eq!(at(420), Some(2));
        assert_eq!(at(200), Some(1));
        assert_eq!(at(300), None);
    }

    #[test]
    fn content_bounds_include_authored_symbol_body() {
        let component = Component::new(1, ComponentType::CellInstance, Point::new(100, 50));
        let symbol = ResolvedCellSymbol::from_authored_document(
            SymbolDocument {
                body: vec![SymbolShape::Polyline {
                    points: vec![Point::new(80, -10), Point::new(120, 10)],
                    closed: false,
                    style: Default::default(),
                }],
                pins: vec![SymbolPin::new(
                    "OUT",
                    PortDirection::Out,
                    Some(Point::new(120, 0)),
                )],
                ..SymbolDocument::default()
            },
            &[port("OUT", PortDirection::Out)],
        );
        let mut resolved_by_component_id = HashMap::new();
        resolved_by_component_id.insert(component.id, symbol);
        let context = SchematicSymbolContext {
            resolved_by_component_id,
            resolved_by_binding: Vec::new(),
            pending_library_symbol: None,
            revision: 0,
        };
        let mut document = SchematicDocument::default();
        document.components.push(component);

        assert_eq!(context.content_bounds(&document), Some((80, 10, 220, 90)));
    }

    /// A fit frames what the drawing letters: a part's value that runs past
    /// its body stays in view.
    #[test]
    fn content_bounds_include_a_parts_name_and_value() {
        let component = Component::new(1, ComponentType::Resistor, Point::new(100, 50))
            .with_name_value("R1", "a value lettered well past the body");
        let context = SchematicSymbolContext::default();
        let (_, body_max) = context.component_bounds(&component);
        let lettering = super::super::instance_text::lettering_boxes(
            &component,
            &context,
            SchematicParameterLabelVisibility::NamesAndValues,
        );
        assert_eq!(lettering.len(), 2, "the name and the value");
        let mut document = SchematicDocument::default();
        document.components.push(component);

        let (min_x, min_y, max_x, max_y) = context
            .content_bounds(&document)
            .expect("the part is drawn");
        for rect in lettering {
            assert!(
                rect.min.x >= min_x as f32
                    && rect.min.y >= min_y as f32
                    && rect.max.x <= max_x as f32
                    && rect.max.y <= max_y as f32,
                "{rect:?} inside ({min_x}, {min_y})..({max_x}, {max_y})"
            );
        }
        assert!(max_x > body_max.x, "the value reaches past the body");
    }

    #[test]
    fn content_bounds_and_marquee_selection_include_net_label_text() {
        let mut document = SchematicDocument::default();
        let mut selection = Selection::default();
        let label = NetLabel::new(77, Point::new(100, 80), "afe_out");
        let (min, max) = net_labels::world_bounds(&label);
        document.net_labels.push(label);
        let context = SchematicSymbolContext::default();

        assert_eq!(
            context.content_bounds(&document),
            Some((min.x, min.y, max.x, max.y))
        );
        assert_eq!(
            context.select_in_rect(
                &document,
                &mut selection,
                SelectionWindow::new(min.x + 2, min.y + 2, max.x - 2, max.y - 2, false),
                false,
            ),
            1
        );
        assert_eq!(selection.single_net_label(), Some(77));
    }

    #[test]
    fn content_bounds_and_marquee_selection_include_design_note_text() {
        let mut document = SchematicDocument::default();
        let mut selection = Selection::default();
        let note = DesignNote::new(
            78,
            Point::new(100, 80),
            DesignNoteKind::PlainText,
            "Bias network\nKeep clear",
        )
        .unwrap();
        let (min, max) = design_notes::conservative_world_bounds(&note);
        document.design_notes.push(note);
        let context = SchematicSymbolContext::default();

        assert_eq!(
            context.content_bounds(&document),
            Some((min.x, min.y, max.x, max.y))
        );
        assert_eq!(
            context.select_in_rect(
                &document,
                &mut selection,
                SelectionWindow::new(min.x, min.y, max.x, max.y, false),
                false,
            ),
            1
        );
        assert_eq!(selection.single_design_note(), Some(78));
    }

    /// A window drawn snugly around a probe's marker and label takes it:
    /// the probe is judged by what is drawn, not by a box padded for status
    /// text.
    #[test]
    fn a_snug_window_takes_a_probe_by_its_drawn_marker_and_label() {
        let mut document = SchematicDocument::default();
        document.probes.push(
            rspice_design::schematic::probe::SchematicProbe::new(
                5,
                Point::new(100, 100),
                "V(out)",
                Some("V(out)".to_owned()),
            )
            .expect("probe"),
        );
        let mut selection = Selection::default();

        let selected = SchematicSymbolContext::default().select_in_rect(
            &document,
            &mut selection,
            SelectionWindow::new(80, 70, 160, 120, true),
            false,
        );

        assert_eq!(selected, 1);
        assert!(selection.has_probe(5));
    }

    #[test]
    fn select_in_rect_commits_authored_body_intersections() {
        let component = Component::new(1, ComponentType::CellInstance, Point::new(100, 50));
        let symbol = ResolvedCellSymbol::from_authored_document(
            SymbolDocument {
                body: vec![SymbolShape::Polyline {
                    points: vec![Point::new(80, -10), Point::new(120, 10)],
                    closed: false,
                    style: Default::default(),
                }],
                pins: vec![SymbolPin::new(
                    "OUT",
                    PortDirection::Out,
                    Some(Point::new(120, 0)),
                )],
                ..SymbolDocument::default()
            },
            &[port("OUT", PortDirection::Out)],
        );
        let mut resolved_by_component_id = HashMap::new();
        resolved_by_component_id.insert(component.id, symbol);
        let context = SchematicSymbolContext {
            resolved_by_component_id,
            resolved_by_binding: Vec::new(),
            pending_library_symbol: None,
            revision: 0,
        };
        let mut document = SchematicDocument::default();
        let mut selection = Selection::default();
        document.components.push(component);

        let selected = context.select_in_rect(
            &document,
            &mut selection,
            SelectionWindow::new(190, 40, 210, 60, false),
            false,
        );

        assert_eq!(selected, 1);
        assert!(selection.has_component(1));
    }

    #[test]
    fn enclosed_selection_rejects_partial_component_intersections() {
        let mut document = SchematicDocument::default();
        let mut selection = Selection::default();
        document.components.push(Component::new(
            1,
            ComponentType::Resistor,
            Point::new(100, 50),
        ));
        let context = SchematicSymbolContext::default();

        assert_eq!(
            context.select_in_rect(
                &document,
                &mut selection,
                SelectionWindow::new(95, 45, 105, 55, true),
                false,
            ),
            0
        );
        assert!(!selection.has_component(1));
    }

    #[test]
    fn intersecting_selection_detects_wire_crossing_without_an_inside_vertex() {
        let mut document = SchematicDocument::default();
        let mut selection = Selection::default();
        document
            .wires
            .push(Wire::new(1, vec![Point::new(0, 50), Point::new(100, 50)]));
        let wire_id = document.wires[0].id;
        let context = SchematicSymbolContext::default();

        assert_eq!(
            context.select_in_rect(
                &document,
                &mut selection,
                SelectionWindow::new(40, 40, 60, 60, false),
                false,
            ),
            1
        );
        assert!(selection.has_wire(wire_id));
    }

    #[test]
    fn intersecting_selection_takes_a_bus_and_tap_crossing_with_no_vertex_inside() {
        use rspice_design::schematic::bus::{
            Bus, BusDeclaration, BusSlice, BusTap, BusTapOrientation,
        };
        let declaration = BusDeclaration::parse("DATA[3:0]").unwrap();
        let bus =
            Bus::segment(11, Point::new(-10, 0), Point::new(10, 0), Some(declaration)).unwrap();
        let tap = BusTap::new(
            12,
            &bus,
            Point::new(0, 0),
            Point::new(0, 10),
            BusSlice::parse("DATA[2]").unwrap(),
            BusTapOrientation::Down,
        )
        .unwrap();
        let mut document = SchematicDocument::default();
        document
            .wires
            .push(Wire::segment(13, Point::new(-10, -1), Point::new(10, -1)));
        document.buses.push(bus);
        document.bus_taps.push(tap);
        let mut selection = Selection::default();

        assert_eq!(
            SchematicSymbolContext::default().select_in_rect(
                &document,
                &mut selection,
                SelectionWindow::new(-1, -1, 1, 1, false),
                false,
            ),
            3
        );
        assert!(selection.has_wire(13));
        assert!(selection.has_bus(11));
        assert!(selection.has_bus_tap(12));
        assert!(segment_intersects_rect(
            Point::new(i32::MIN, i32::MIN),
            Point::new(i32::MAX, i32::MAX),
            -1,
            -1,
            1,
            1,
        ));
    }
}
