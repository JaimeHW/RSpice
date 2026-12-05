//! Select same: every object of a sheet that is the same as one object, by
//! one property of it, as Altium's Find Similar Objects selects what shares
//! an attribute with the object it was opened on.
//!
//! A part is matched by its cell, by its cell and value, or by its model; a
//! net label by its name; a wire by its net; a note or a shape by its kind.
//! Nothing is stored. The caller owns the scope (which objects are on the
//! sheet) and what the selection filter lets in.

use std::borrow::Cow;

use super::component::{Component, instance_model_name};
use super::component_type::ComponentType;
use super::document::SchematicDocument;
use super::ground_names::is_ground_reference;
use super::net_label::NetLabel;
use super::selection::Selection;
use crate::connectivity::summary::DesignNet;

/// The property Select same matches objects by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SameCriterion {
    /// A part's library cell, or the kind of a built-in part.
    Cell,
    /// A part's cell and its value.
    Value,
    /// The model a part's instance line names, whatever its cell.
    Model,
    /// A net label's name.
    Name,
    /// A wire's net: its wires and the labels that name it.
    Net,
    /// A note's or a shape's kind.
    Kind,
}

impl SameCriterion {
    /// Every criterion, in the order the menu lists them.
    pub const ALL: [Self; 6] = [
        Self::Cell,
        Self::Value,
        Self::Model,
        Self::Name,
        Self::Net,
        Self::Kind,
    ];
}

/// The object Select same matches the others against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SameReference {
    Part(u64),
    NetLabel(u64),
    Wire(u64),
    Note(u64),
    Shape(u64),
}

impl SameReference {
    /// The one object `selection` holds, when it holds one Select same can
    /// match by: a part, a net label, a wire (whole, a segment or a corner),
    /// a note or a shape.
    pub fn of_selection(selection: &Selection) -> Option<Self> {
        if selection.count() != 1 {
            return None;
        }
        selection
            .components
            .iter()
            .map(|id| Self::Part(*id))
            .chain(selection.net_labels.iter().map(|id| Self::NetLabel(*id)))
            .chain(selection.wires.iter().map(|id| Self::Wire(*id)))
            .chain(
                selection
                    .wire_segments
                    .iter()
                    .map(|segment| Self::Wire(segment.wire_id)),
            )
            .chain(
                selection
                    .wire_vertices
                    .iter()
                    .map(|vertex| Self::Wire(vertex.wire_id)),
            )
            .chain(selection.design_notes.iter().map(|id| Self::Note(*id)))
            .chain(
                selection
                    .documentation_shapes
                    .iter()
                    .map(|id| Self::Shape(*id)),
            )
            .next()
    }

    /// The criteria this object can be matched by, in the menu's order: a
    /// part's cell, its value where it has one and its model where it names
    /// one; a label's name; a wire's net; a note's or a shape's kind. Empty
    /// when the object is not in `document`.
    pub fn criteria(self, document: &SchematicDocument) -> Vec<SameCriterion> {
        match self {
            Self::Part(id) => part(document, id).map_or_else(Vec::new, |part| {
                let mut criteria = vec![SameCriterion::Cell];
                if !part.value.trim().is_empty() {
                    criteria.push(SameCriterion::Value);
                }
                if instance_model_name(part).is_some() {
                    criteria.push(SameCriterion::Model);
                }
                criteria
            }),
            Self::NetLabel(id) if label(document, id).is_some() => vec![SameCriterion::Name],
            Self::Wire(id) if document.wires.iter().any(|wire| wire.id == id) => {
                vec![SameCriterion::Net]
            }
            Self::Note(id) if document.design_notes.iter().any(|note| note.id == id) => {
                vec![SameCriterion::Kind]
            }
            Self::Shape(id)
                if document
                    .documentation_shapes
                    .iter()
                    .any(|shape| shape.id == id) =>
            {
                vec![SameCriterion::Kind]
            }
            Self::NetLabel(_) | Self::Wire(_) | Self::Note(_) | Self::Shape(_) => Vec::new(),
        }
    }
}

/// What a part is placed from, as Select same compares it: the library cell
/// it places, or, for a built-in part, its kind as the shelf names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PartCell<'a> {
    Library {
        library: &'a str,
        cell: &'a str,
    },
    BuiltIn {
        kind: ComponentType,
        name: Cow<'static, str>,
    },
}

impl<'a> PartCell<'a> {
    pub fn of(part: &'a Component) -> Self {
        match &part.library_cell {
            Some(binding) => Self::Library {
                library: &binding.library,
                cell: &binding.cell,
            },
            None => Self::BuiltIn {
                kind: part.kind,
                name: part.kind_name(),
            },
        }
    }

    /// The cell as a reader names it: `library/cell`, or the built-in
    /// part's name ("Resistor").
    pub fn name(&self) -> Cow<'_, str> {
        match self {
            Self::Library { library, cell } => Cow::Owned(format!("{library}/{cell}")),
            Self::BuiltIn { name, .. } => Cow::Borrowed(name),
        }
    }
}

/// The objects in `document` that `include` admits and that are the same
/// as `reference` by `criterion`, the reference among them. A criterion the
/// reference does not have selects nothing. `nets` is read only for
/// [`SameCriterion::Net`]: the design's nets, whose wires are the reference
/// wire's companions and whose name its labels carry.
pub fn select_same(
    document: &SchematicDocument,
    reference: SameReference,
    criterion: SameCriterion,
    nets: &[DesignNet],
    include: impl Fn(u64) -> bool,
) -> Selection {
    let mut selection = Selection::default();
    if !reference.criteria(document).contains(&criterion) {
        return selection;
    }
    match (reference, criterion) {
        (SameReference::Part(id), _) => {
            let Some(reference) = part(document, id) else {
                return selection;
            };
            for part in document
                .components
                .iter()
                .filter(|part| include(part.id) && same_part(reference, part, criterion))
            {
                selection.select_component(part.id);
            }
        }
        (SameReference::NetLabel(id), _) => {
            let Some(reference) = label(document, id) else {
                return selection;
            };
            for other in document
                .net_labels
                .iter()
                .filter(|other| include(other.id) && same_name(&reference.name, &other.name))
            {
                selection.select_net_label(other.id);
            }
        }
        (SameReference::Wire(id), _) => match nets.iter().find(|net| net.wire_ids.contains(&id)) {
            Some(net) => {
                for wire in document
                    .wires
                    .iter()
                    .filter(|wire| include(wire.id) && net.wire_ids.contains(&wire.id))
                {
                    selection.select_wire(wire.id);
                }
                for other in document
                    .net_labels
                    .iter()
                    .filter(|other| include(other.id) && names_net(other, net))
                {
                    selection.select_net_label(other.id);
                }
            }
            // A wire the design traced no net for is its own net.
            None if include(id) => selection.select_wire(id),
            None => {}
        },
        (SameReference::Note(id), _) => {
            let Some(kind) = document
                .design_notes
                .iter()
                .find(|note| note.id == id)
                .map(|note| note.kind)
            else {
                return selection;
            };
            for note in document
                .design_notes
                .iter()
                .filter(|note| include(note.id) && note.kind == kind)
            {
                selection.select_design_note(note.id);
            }
        }
        (SameReference::Shape(id), _) => {
            let Some(kind) = document
                .documentation_shapes
                .iter()
                .find(|shape| shape.id == id)
                .map(|shape| shape.kind())
            else {
                return selection;
            };
            for shape in document
                .documentation_shapes
                .iter()
                .filter(|shape| include(shape.id) && shape.kind() == kind)
            {
                selection.select_documentation_shape(shape.id);
            }
        }
    }
    selection
}

/// The net `wire` is on among `nets`.
pub fn net_of_wire(nets: &[DesignNet], wire: u64) -> Option<&DesignNet> {
    nets.iter().find(|net| net.wire_ids.contains(&wire))
}

fn part(document: &SchematicDocument, id: u64) -> Option<&Component> {
    document.components.iter().find(|part| part.id == id)
}

fn label(document: &SchematicDocument, id: u64) -> Option<&NetLabel> {
    document.net_labels.iter().find(|label| label.id == id)
}

/// Whether `other` is the same as `reference` by `criterion`. SPICE reads
/// values and model names without regard to case, so "1k" and "1K" are one
/// value, as they are one resistance.
fn same_part(reference: &Component, other: &Component, criterion: SameCriterion) -> bool {
    match criterion {
        SameCriterion::Cell => PartCell::of(reference) == PartCell::of(other),
        SameCriterion::Value => {
            PartCell::of(reference) == PartCell::of(other)
                && same_name(&reference.value, &other.value)
        }
        SameCriterion::Model => {
            match (instance_model_name(reference), instance_model_name(other)) {
                (Some(reference), Some(other)) => same_name(&reference, &other),
                _ => false,
            }
        }
        SameCriterion::Name | SameCriterion::Net | SameCriterion::Kind => false,
    }
}

fn same_name(reference: &str, other: &str) -> bool {
    reference.trim().eq_ignore_ascii_case(other.trim())
}

/// Whether `label` names `net`: it carries the net's name, or it is a ground
/// name on the net the deck writes as node 0.
fn names_net(label: &NetLabel, net: &DesignNet) -> bool {
    same_name(&label.name, &net.name) || (net.name == "0" && is_ground_reference(&label.name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connectivity::summary::design_nets;
    use crate::schematic::design_note::{DesignNote, DesignNoteKind};
    use crate::schematic::documentation_shape::{DocumentationShape, DocumentationShapeGeometry};
    use crate::schematic::wire::Wire;
    use rspice_design_model::Point;

    fn part(id: u64, kind: ComponentType, x: i32, name: &str, value: &str) -> Component {
        Component::new(id, kind, Point::new(x, 0)).with_name_value(name, value)
    }

    /// R1 1k, R2 1k, R3 2k and C1 1k.
    fn sheet() -> SchematicDocument {
        SchematicDocument {
            components: vec![
                part(1, ComponentType::Resistor, 0, "R1", "1k"),
                part(2, ComponentType::Resistor, 100, "R2", "1K"),
                part(3, ComponentType::Resistor, 200, "R3", "2k"),
                part(4, ComponentType::Capacitor, 300, "C1", "1k"),
            ],
            ..SchematicDocument::default()
        }
    }

    fn parts(selection: &Selection) -> Vec<u64> {
        let mut ids: Vec<u64> = selection.components.iter().copied().collect();
        ids.sort_unstable();
        ids
    }

    #[test]
    fn a_resistors_value_selects_the_resistors_of_that_value_and_its_cell_every_resistor() {
        let document = sheet();
        let reference = SameReference::Part(1);
        assert_eq!(
            reference.criteria(&document),
            [SameCriterion::Cell, SameCriterion::Value]
        );

        let value = select_same(&document, reference, SameCriterion::Value, &[], |_| true);
        assert_eq!(parts(&value), [1, 2]);
        assert_eq!(value.count(), 2);

        let cell = select_same(&document, reference, SameCriterion::Cell, &[], |_| true);
        assert_eq!(parts(&cell), [1, 2, 3]);

        // Another reference, another answer.
        let value = select_same(
            &document,
            SameReference::Part(3),
            SameCriterion::Value,
            &[],
            |_| true,
        );
        assert_eq!(parts(&value), [3]);
    }

    #[test]
    fn only_what_the_scope_admits_is_selected() {
        let document = sheet();
        let cell = select_same(
            &document,
            SameReference::Part(1),
            SameCriterion::Cell,
            &[],
            |id| id != 3,
        );
        assert_eq!(parts(&cell), [1, 2]);
    }

    #[test]
    fn a_model_matches_across_cells_and_a_part_without_one_offers_no_model() {
        let mut document = sheet();
        document.components.extend([
            part(5, ComponentType::NpnBjt, 400, "Q1", "2N2222"),
            part(6, ComponentType::NpnBjt4, 500, "Q2", "2n2222"),
            part(7, ComponentType::NpnBjt, 600, "Q3", "BC547"),
        ]);
        assert!(
            !SameReference::Part(1)
                .criteria(&document)
                .contains(&SameCriterion::Model)
        );
        assert_eq!(
            SameReference::Part(5).criteria(&document),
            [
                SameCriterion::Cell,
                SameCriterion::Value,
                SameCriterion::Model
            ]
        );

        let model = select_same(
            &document,
            SameReference::Part(5),
            SameCriterion::Model,
            &[],
            |_| true,
        );
        assert_eq!(parts(&model), [5, 6]);
        let cell = select_same(
            &document,
            SameReference::Part(5),
            SameCriterion::Cell,
            &[],
            |_| true,
        );
        assert_eq!(parts(&cell), [5, 7]);
        // A criterion the part does not have selects nothing.
        let none = select_same(
            &document,
            SameReference::Part(1),
            SameCriterion::Model,
            &[],
            |_| true,
        );
        assert!(none.is_empty());
    }

    #[test]
    fn a_label_selects_the_labels_of_its_name() {
        let mut document = sheet();
        document.net_labels = vec![
            NetLabel::new(10, Point::new(0, 50), "OUT"),
            NetLabel::new(11, Point::new(100, 50), "out"),
            NetLabel::new(12, Point::new(200, 50), "IN"),
        ];
        let name = select_same(
            &document,
            SameReference::NetLabel(10),
            SameCriterion::Name,
            &[],
            |_| true,
        );
        let mut labels: Vec<u64> = name.net_labels.iter().copied().collect();
        labels.sort_unstable();
        assert_eq!(labels, [10, 11]);
        assert!(name.components.is_empty());
    }

    #[test]
    fn a_wire_selects_its_nets_wires_and_labels_only() {
        // Two runs one label joins, a third run on another net, and a label
        // of that other net.
        let mut document = SchematicDocument {
            wires: vec![
                Wire::new(20, vec![Point::new(0, 0), Point::new(40, 0)]),
                Wire::new(21, vec![Point::new(0, 100), Point::new(40, 100)]),
                Wire::new(22, vec![Point::new(0, 200), Point::new(40, 200)]),
            ],
            net_labels: vec![
                NetLabel::new(30, Point::new(40, 0), "OUT"),
                NetLabel::new(31, Point::new(40, 100), "OUT"),
                NetLabel::new(32, Point::new(40, 200), "IN"),
            ],
            ..SchematicDocument::default()
        };
        document.components.clear();
        let nets = design_nets(&document);

        let net = select_same(
            &document,
            SameReference::Wire(20),
            SameCriterion::Net,
            &nets,
            |_| true,
        );
        let mut wires: Vec<u64> = net.wires.iter().copied().collect();
        wires.sort_unstable();
        let mut labels: Vec<u64> = net.net_labels.iter().copied().collect();
        labels.sort_unstable();
        assert_eq!(wires, [20, 21]);
        assert_eq!(labels, [30, 31]);
        assert_eq!(net.count(), 4);
    }

    #[test]
    fn a_note_or_a_shape_selects_its_kind() {
        let mut document = sheet();
        let note = |id, kind| DesignNote::new(id, Point::new(0, 0), kind, "text").unwrap();
        document.design_notes = vec![
            note(40, DesignNoteKind::PlainText),
            note(41, DesignNoteKind::PlainText),
            note(42, DesignNoteKind::SpiceDirective),
        ];
        let rectangle = |id| {
            DocumentationShape::new(
                id,
                DocumentationShapeGeometry::Rectangle {
                    first: Point::new(0, 0),
                    opposite: Point::new(40, 40),
                },
            )
            .unwrap()
        };
        let line = DocumentationShape::new(
            52,
            DocumentationShapeGeometry::Line {
                start: Point::new(0, 0),
                end: Point::new(40, 0),
            },
        )
        .unwrap();
        document.documentation_shapes = vec![rectangle(50), rectangle(51), line];

        let notes = select_same(
            &document,
            SameReference::Note(40),
            SameCriterion::Kind,
            &[],
            |_| true,
        );
        let mut ids: Vec<u64> = notes.design_notes.iter().copied().collect();
        ids.sort_unstable();
        assert_eq!(ids, [40, 41]);

        let shapes = select_same(
            &document,
            SameReference::Shape(50),
            SameCriterion::Kind,
            &[],
            |_| true,
        );
        let mut ids: Vec<u64> = shapes.documentation_shapes.iter().copied().collect();
        ids.sort_unstable();
        assert_eq!(ids, [50, 51]);
    }

    #[test]
    fn the_one_selected_object_is_the_reference() {
        let mut selection = Selection::default();
        assert_eq!(SameReference::of_selection(&selection), None);
        selection.select_component(3);
        assert_eq!(
            SameReference::of_selection(&selection),
            Some(SameReference::Part(3))
        );
        selection.select_component(4);
        assert_eq!(SameReference::of_selection(&selection), None);
        selection.clear();
        selection.select_wire(9);
        assert_eq!(
            SameReference::of_selection(&selection),
            Some(SameReference::Wire(9))
        );
    }
}
