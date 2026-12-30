//! A part's name and value on the canvas: where each stands, the box it
//! takes, and which one the pointer is on.
//!
//! The two texts belong to their part and are not objects of their own: a
//! click on either takes the part, a drag moves the text alone, a turn of the
//! part turns them with it, and a double-click edits the text where it
//! stands. Virtuoso keeps instance labels out of the selection by default
//! for the same reason: a stray click on a label should not leave the part
//! behind.

use super::{
    design_view::DesignView, lod, resolved_symbol_render::resolved_symbol_world_bounds,
    symbol_context::SchematicSymbolContext, viewport::Viewport,
};
use crate::source_labels::component_value_label_cached;
use egui::{Pos2, Rect};
use rspice_design::{
    resolved_symbol::ResolvedCellSymbol,
    schematic::{
        component::Component,
        component_display::SchematicParameterLabelVisibility,
        ink,
        label_layout::{self, LayoutRect, PlacedText},
        label_position::InstanceText,
    },
};
use std::borrow::Borrow;

/// How far outside its lettering a name or value still takes a click, in
/// points. Kept small: the text often sits against its own body, and a press
/// on the body moves the part.
pub const TEXT_PICK_SLOP: f32 = 1.0;

/// A part's name or value under the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstanceTextHit {
    pub component: u64,
    pub text: InstanceText,
}

/// The authored symbol whose anchors `component`'s name and value stand at,
/// as the canvas draws the part; `None` for a part the shared layout letters
/// clear of its body.
pub fn lettering_symbol<'a>(
    component: &'a Component,
    symbols: &'a SchematicSymbolContext,
) -> Option<&'a ResolvedCellSymbol> {
    ink::lettering_symbol(component, || symbols.resolved_symbol(component))
        .filter(|symbol| resolved_symbol_world_bounds(component, symbol).is_some())
}

/// Where `component` letters `text` on the canvas, in world units.
pub fn placement(
    component: &Component,
    symbols: &SchematicSymbolContext,
    text: InstanceText,
) -> PlacedText {
    label_layout::instance_text_placement(
        component,
        lettering_symbol(component, symbols).map(ResolvedCellSymbol::document),
        text,
    )
}

/// The box `text` takes on the canvas in world units, and its type size,
/// while the canvas letters it under `labels` ([`ink::lettered_box`]).
pub fn lettered_box(
    component: &Component,
    symbols: &SchematicSymbolContext,
    labels: SchematicParameterLabelVisibility,
    text: InstanceText,
) -> Option<(LayoutRect, f32)> {
    ink::lettered_box(
        component,
        lettering_symbol(component, symbols),
        labels,
        text,
        component_value_label_cached,
    )
}

/// The world boxes `component`'s name and value take as the canvas letters
/// them under `labels` ([`ink::lettering_boxes`]).
pub fn lettering_boxes(
    component: &Component,
    symbols: &SchematicSymbolContext,
    labels: SchematicParameterLabelVisibility,
) -> Vec<LayoutRect> {
    ink::lettering_boxes(
        component,
        lettering_symbol(component, symbols),
        labels,
        component_value_label_cached,
    )
}

/// The names and values of `components` under `pointer`, topmost part first
/// and each part's name before its value: the first only, unless `all`. A
/// text too small to read at this zoom is not drawn and takes nothing.
pub fn instance_texts_at<C: Borrow<Component>>(
    view: &DesignView<'_>,
    components: &[C],
    symbols: &SchematicSymbolContext,
    viewport: &Viewport,
    pixels_per_point: f32,
    pointer: Pos2,
    all: bool,
) -> Vec<InstanceTextHit> {
    let mut found = Vec::new();
    // Instances paint in document order, so the last one is on top.
    for component in components.iter().rev().map(Borrow::borrow) {
        for text in [InstanceText::Name, InstanceText::Value] {
            let Some((world, size)) = lettered_box(component, symbols, view.parameter_labels, text)
            else {
                continue;
            };
            if lod::annotation_size(size, viewport.zoom, pixels_per_point).is_none() {
                continue;
            }
            if screen_rect(viewport, world)
                .expand(TEXT_PICK_SLOP)
                .contains(pointer)
            {
                found.push(InstanceTextHit {
                    component: component.id,
                    text,
                });
                if !all {
                    return found;
                }
            }
        }
    }
    found
}

/// A world box on the screen.
pub fn screen_rect(viewport: &Viewport, world: LayoutRect) -> Rect {
    let at = |x: f32, y: f32| {
        Pos2::new(
            viewport.bounds.min.x + viewport.offset.x + x * viewport.zoom,
            viewport.bounds.min.y + viewport.offset.y + y * viewport.zoom,
        )
    };
    Rect::from_min_max(at(world.min.x, world.min.y), at(world.max.x, world.max.y))
}
