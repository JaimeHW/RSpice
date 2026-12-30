//! Painting for validated move/stretch candidates and immutable array additions.

use super::super::{
    design_notes::draw_design_note,
    documentation_shapes::draw_documentation_shape,
    drawing::{
        ConductorInk, JunctionPaint, draw_bus, draw_bus_tap, draw_component, draw_junction,
        draw_wire,
    },
    net_labels::draw_net_label,
    symbol_context::SchematicSymbolContext,
    viewport::Viewport,
};
use super::PreviewView;
use crate::{session::visibility::SchematicParameterLabelVisibility, symbols::SymbolLibrary};
use egui::{Painter, Response};
use rspice_design::schematic::{
    array::SchematicArrayPreview,
    bus::{Bus, BusTap},
    component::Component,
    design_note::{DesignNote, DesignNoteRenderContext},
    document::SchematicDocument,
    documentation_shape::DocumentationShape,
    net_label::{Junction, NetLabel},
    selection::Selection,
    wire::Wire,
};
use rspice_design_model::{Point, design_management::SheetTextVariables};
use rspice_ui_kit::{
    palette::Palette,
    tokens::Tokens,
    widgets::{PointerNoteTone, paint_pointer_note},
};
use std::collections::{HashMap, HashSet};

pub struct TransformPreviewStyle<'a> {
    pub symbol_library: Option<&'a SymbolLibrary>,
    pub symbol_context: &'a SchematicSymbolContext,
    pub parameter_labels: SchematicParameterLabelVisibility,
    pub hover_wire_vertex: Option<(i32, i32)>,
}

/// What a move or stretch candidate changes against the document it was
/// derived from: every object whose content differs, or that the candidate
/// adds.
///
/// Taken once per candidate through id maps. Searching the source for each
/// candidate object, every frame, was quadratic in the drawing's size.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TransformCandidateDiff {
    wires: Vec<Wire>,
    buses: Vec<Bus>,
    bus_taps: Vec<BusTap>,
    components: Vec<Component>,
    junctions: Vec<Junction>,
    net_labels: Vec<NetLabel>,
    design_notes: Vec<DesignNote>,
    documentation_shapes: Vec<DocumentationShape>,
}

/// Those of `objects` that `selected` holds, by id.
fn held<T: Clone>(objects: &[T], selected: &HashSet<u64>, id: impl Fn(&T) -> u64) -> Vec<T> {
    let objects = objects
        .iter()
        .filter(|object| selected.contains(&id(object)));
    objects.cloned().collect()
}

/// The objects of `candidate` that `source` does not hold as they are. The
/// first source object under an id is the one compared, as a search would
/// find it.
fn changed<T: PartialEq + Clone>(source: &[T], candidate: &[T], id: impl Fn(&T) -> u64) -> Vec<T> {
    let mut by_id = HashMap::with_capacity(source.len());
    for object in source {
        by_id.entry(id(object)).or_insert(object);
    }
    candidate
        .iter()
        .filter(|object| by_id.get(&id(object)).is_none_or(|held| *held != *object))
        .cloned()
        .collect()
}

impl TransformCandidateDiff {
    /// What `selection` holds of `document`, as it stands there: what a move
    /// carries, joined to nothing.
    pub fn of_selection(document: &SchematicDocument, selection: &Selection) -> Self {
        let dots: HashSet<Point> = selection.junctions.iter().map(|dot| dot.pos).collect();
        let junctions = document.junctions.iter();
        Self {
            wires: held(&document.wires, &selection.wires, |wire| wire.id),
            buses: held(&document.buses, &selection.buses, |bus| bus.id),
            bus_taps: held(&document.bus_taps, &selection.bus_taps, |tap| tap.id),
            components: held(&document.components, &selection.components, |c| c.id),
            junctions: (junctions.filter(|junction| dots.contains(&junction.pos)))
                .cloned()
                .collect(),
            net_labels: held(&document.net_labels, &selection.net_labels, |l| l.id),
            design_notes: held(&document.design_notes, &selection.design_notes, |n| n.id),
            documentation_shapes: held(
                &document.documentation_shapes,
                &selection.documentation_shapes,
                |shape| shape.id,
            ),
        }
    }

    pub fn between(source: &SchematicDocument, candidate: &SchematicDocument) -> Self {
        Self {
            wires: changed(&source.wires, &candidate.wires, |wire| wire.id),
            buses: changed(&source.buses, &candidate.buses, |bus| bus.id),
            bus_taps: changed(&source.bus_taps, &candidate.bus_taps, |tap| tap.id),
            components: changed(&source.components, &candidate.components, |c| c.id),
            junctions: changed(&source.junctions, &candidate.junctions, |j| j.id),
            net_labels: changed(&source.net_labels, &candidate.net_labels, |l| l.id),
            design_notes: changed(&source.design_notes, &candidate.design_notes, |n| n.id),
            documentation_shapes: changed(
                &source.documentation_shapes,
                &candidate.documentation_shapes,
                |shape| shape.id,
            ),
        }
    }
}

/// Paint what a move changes, over the unchanged drawing.
pub fn draw_move_diff(
    painter: &Painter,
    viewport: &Viewport,
    view: &PreviewView<'_>,
    diff: &TransformCandidateDiff,
    style: &TransformPreviewStyle<'_>,
    sheet_variables: impl Fn() -> SheetTextVariables,
) {
    let tokens = Tokens::get(painter.ctx());
    let palette = &tokens.color;
    draw_changed_conductors(painter, viewport, diff, palette);

    for component in &diff.components {
        draw_component(
            painter,
            viewport,
            component,
            true,
            style.symbol_library,
            style.symbol_context,
            style.parameter_labels,
            palette,
        );
    }
    for junction in &diff.junctions {
        draw_junction(
            painter,
            viewport,
            junction.pos,
            JunctionPaint {
                selected: view.editor.selection.has_junction(junction.pos),
                hovered: style.hover_wire_vertex == Some((junction.pos.x, junction.pos.y)),
                // A preview draws its conductors selected.
                incident: ConductorInk::Selected,
            },
            palette,
        );
    }
    for label in &diff.net_labels {
        draw_net_label(painter, viewport, label, true, true, palette);
    }
    if !diff.design_notes.is_empty() {
        let variables = sheet_variables();
        let context = DesignNoteRenderContext::for_document(view.design.document, &variables);
        for note in &diff.design_notes {
            draw_design_note(painter, viewport, note, &context, true, false, palette);
        }
    }
    draw_changed_documentation_shapes(painter, viewport, diff, palette);
}

/// Paint what a stretch changes, over the unchanged drawing.
pub fn draw_stretch_diff(painter: &Painter, viewport: &Viewport, diff: &TransformCandidateDiff) {
    let tokens = Tokens::get(painter.ctx());
    draw_changed_conductors(painter, viewport, diff, &tokens.color);
    draw_changed_documentation_shapes(painter, viewport, diff, &tokens.color);
}

pub fn draw_array_candidate(
    painter: &Painter,
    viewport: &Viewport,
    view: &PreviewView<'_>,
    preview: &SchematicArrayPreview,
    style: &TransformPreviewStyle<'_>,
    sheet_variables: impl Fn() -> SheetTextVariables,
) {
    let tokens = Tokens::get(painter.ctx());
    let palette = &tokens.color;
    for wire in preview.wires() {
        draw_wire(painter, viewport, wire, ConductorInk::Selected, palette);
    }
    for bus in preview.buses() {
        draw_bus(painter, viewport, bus, true, palette);
    }
    for tap in preview.bus_taps() {
        draw_bus_tap(painter, viewport, tap, true, palette);
    }
    for component in preview.components() {
        draw_component(
            painter,
            viewport,
            component,
            true,
            style.symbol_library,
            style.symbol_context,
            style.parameter_labels,
            palette,
        );
    }
    for junction in preview.junctions() {
        draw_junction(
            painter,
            viewport,
            junction.pos,
            JunctionPaint {
                selected: view.editor.selection.has_junction(junction.pos),
                hovered: style.hover_wire_vertex == Some((junction.pos.x, junction.pos.y)),
                incident: ConductorInk::Selected,
            },
            palette,
        );
    }
    for label in preview.net_labels() {
        draw_net_label(painter, viewport, label, true, true, palette);
    }
    if !preview.design_notes().is_empty() {
        let variables = sheet_variables();
        let context = DesignNoteRenderContext::for_document(view.design.document, &variables);
        for note in preview.design_notes() {
            draw_design_note(painter, viewport, note, &context, true, false, palette);
        }
    }
    for shape in preview.documentation_shapes() {
        draw_documentation_shape(painter, viewport, shape, true, false, palette);
    }
}

fn draw_changed_conductors(
    painter: &Painter,
    viewport: &Viewport,
    diff: &TransformCandidateDiff,
    palette: &Palette,
) {
    for wire in &diff.wires {
        draw_wire(painter, viewport, wire, ConductorInk::Selected, palette);
    }
    for bus in &diff.buses {
        draw_bus(painter, viewport, bus, true, palette);
    }
    for tap in &diff.bus_taps {
        draw_bus_tap(painter, viewport, tap, true, palette);
    }
}

fn draw_changed_documentation_shapes(
    painter: &Painter,
    viewport: &Viewport,
    diff: &TransformCandidateDiff,
    palette: &Palette,
) {
    for shape in &diff.documentation_shapes {
        draw_documentation_shape(painter, viewport, shape, true, false, palette);
    }
}

/// Paint a move's readout, or why it is refused, beside the pointer in the
/// kit's pointer note.
pub fn draw_transform_feedback(
    painter: &Painter,
    response: &Response,
    valid: bool,
    detail: String,
) {
    let anchor = response
        .hover_pos()
        .or_else(|| response.interact_pointer_pos())
        .unwrap_or_else(|| painter.clip_rect().center());
    let tone = if valid {
        PointerNoteTone::Accepted
    } else {
        PointerNoteTone::Refused
    };
    paint_pointer_note(painter, anchor, detail, tone);
}

#[cfg(test)]
mod tests {
    use super::*;
    use rspice_design::schematic::component_type::ComponentType;
    use rspice_design_model::Point;

    /// Every pixel a run of `text` paints in the readout face.
    fn ink(text: &str) -> Vec<egui::Color32> {
        let size = egui::vec2(260.0, 30.0);
        let canvas = rspice_ui_kit::raster::render(size, |ui, background| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.fill(background))
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(text)
                            .font(rspice_ui_kit::widgets::pointer_note_font())
                            .color(egui::Color32::WHITE),
                    );
                });
        });
        canvas
            .pixels_in(egui::Rect::from_min_size(egui::Pos2::ZERO, size))
            .collect()
    }

    /// The move, stretch and array readouts are lettered in the mono face,
    /// which has no Greek. Every character outside ASCII in them has to come
    /// out as itself rather than as the replacement box: a missing glyph does
    /// leave ink, so each one is compared with the last private-use code
    /// point, which no face carries.
    #[test]
    fn the_transform_readouts_letter_every_glyph() {
        let replacement = ink("\u{10fffd}");
        for readout in [
            "\u{0394} 20, 0 \u{b7} Orthogonal",
            "\u{0394} -10, 30 \u{b7} Rubber band",
            "4 replicas \u{00b7} pitch \u{0394} 20, 0",
            "6 radial replicas \u{00b7} center 40, 40",
        ] {
            for glyph in readout.chars().filter(|glyph| !glyph.is_ascii()) {
                let painted = ink(&glyph.to_string());
                assert!(
                    painted != replacement && painted != ink(" "),
                    "{glyph:?} in {readout:?} letters as a replacement"
                );
            }
        }
    }

    /// The diff holds exactly what a search of the source for each candidate
    /// object would call changed: moved and added objects, nothing untouched.
    #[test]
    fn the_diff_holds_moved_and_added_objects_and_nothing_untouched() {
        let source = SchematicDocument {
            components: (1..=3)
                .map(|id| {
                    Component::new(id, ComponentType::Resistor, Point::new(40 * id as i32, 0))
                })
                .collect(),
            wires: (10..=12)
                .map(|id| {
                    Wire::new(
                        id,
                        vec![
                            Point::new(0, 10 * id as i32),
                            Point::new(40, 10 * id as i32),
                        ],
                    )
                })
                .collect(),
            junctions: vec![Junction::new(20, Point::new(0, 100))],
            ..Default::default()
        };
        let mut candidate = source.clone();
        candidate.components[1].pos = Point::new(500, 0);
        candidate.wires[2].points[1] = Point::new(80, 120);
        candidate
            .wires
            .push(Wire::new(13, vec![Point::new(0, 0), Point::new(0, 40)]));
        candidate.junctions[0].pos = Point::new(0, 140);

        let diff = TransformCandidateDiff::between(&source, &candidate);

        assert_eq!(diff.components, vec![candidate.components[1].clone()]);
        assert_eq!(
            diff.wires.iter().map(|wire| wire.id).collect::<Vec<_>>(),
            vec![12, 13]
        );
        assert_eq!(diff.junctions, vec![Junction::new(20, Point::new(0, 140))]);
        assert!(diff.net_labels.is_empty() && diff.buses.is_empty());
        assert_eq!(
            TransformCandidateDiff::between(&source, &source),
            TransformCandidateDiff::default()
        );
    }
}
