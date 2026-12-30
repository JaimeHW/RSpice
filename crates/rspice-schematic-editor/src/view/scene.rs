//! Active-sheet scene painting over current document/session and prepared overlays.

use super::{
    design_notes::{conservative_world_bounds as design_note_world_bounds, draw_design_note},
    design_view::DesignView,
    documentation_shapes::{
        draw_documentation_shape, draw_documentation_shape_fill,
        world_bounds as documentation_shape_bounds,
    },
    drawing::{
        ConductorInk, JunctionPaint, ProbeEmphasis, ProbeVisualStatus, bus_band_width_pt,
        bus_tap_width_pt, chain_conductors, draw_bus, draw_bus_tap, draw_component, draw_conductor,
        draw_hover_halo, draw_hover_outline, draw_junction, draw_junction_hover, draw_lit_pin,
        draw_no_connect_marks, draw_open_pin_marks, draw_probe, draw_stimulus_name,
        draw_wire_bridge, probe_world_bounds, stale_instance_palette,
    },
    net_labels::{NetLabelPaint, draw_net_label_attached, world_bounds as net_label_world_bounds},
    pointer_target::PointerTarget,
    symbol_context::{SchematicSymbolContext, SelectionWindow},
    viewport::Viewport,
};
use crate::{
    session::{
        EditorSession,
        canvas_cache::ConductorGroups,
        drawing_inputs::DrawingInputs,
        net_highlight::NetHighlightState,
        selection::SchematicSelectionFilter,
        visibility::{SchematicNetHighlighting, SchematicParameterLabelVisibility},
    },
    symbols::SymbolLibrary,
};
use egui::{Painter, Rect, Stroke};
use rspice_design::schematic::design_note::DesignNoteRenderContext;
use rspice_design::schematic::net_label::NetLabel;
use rspice_design::schematic::off_sheet_references::PartnerReference;
use rspice_design::schematic::probe::SchematicProbe;
use rspice_design::schematic::wire::Wire;
use rspice_design_model::Point;
use rspice_design_model::design_management::SheetTextVariables;
use rspice_ui_kit::{palette::Palette, tokens::Tokens};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

mod annotations;
mod empty;
mod focus;
mod probe_flags;
mod still;
use annotations::BadgeLayoutMemo;
use annotations::draw_operating_point_annotations;
pub use annotations::{
    BadgeSubject, LabelsInPlace, OperatingPointCanvasAnnotation, SolvedValues, StandingBadge,
    badge_quantity, sheet_values, standing_badges, values_are_lettered,
};
pub use empty::{HintCommand, draw_empty_hint};
pub use focus::{
    ObjectShape, draw_keyboard_focus, keyboard_focus_matches_selection, object_shapes,
};
pub use probe_flags::place_probe_flag;

const CULL_MARGIN: f32 = 160.0;

pub struct SceneView<'a> {
    pub design: DesignView<'a>,
    pub editor: &'a EditorSession,
    pub net_highlighting: SchematicNetHighlighting,
    pub parameter_labels: SchematicParameterLabelVisibility,
    pub hover_wire_vertex: Option<(i32, i32)>,
    /// What a rubber band may select, so its live preview honours it.
    pub selection_filter: SchematicSelectionFilter,
    /// What a click here would take, pre-highlighted. The host resolves it
    /// once per frame through the same pointer target a click uses, and
    /// leaves it empty during a drag, a band, a popup or touch input.
    pub hover: Option<PointerTarget>,
    /// A part the host draws itself, which the scene leaves out: the
    /// instance a symbol is edited in place on.
    pub drawn_elsewhere: Option<u64>,
    /// A local net name moving from its start, without moving its anchor.
    pub net_name_motion: Option<(u64, Point)>,
    /// Where the host holds what was painted across frames; `None` paints
    /// all of it afresh every frame.
    pub kept: Option<KeptScene<'a>>,
}

/// What a canvas holds across frames, and the drawing as it stands now.
#[derive(Clone, Copy)]
pub struct KeptScene<'a> {
    pub memo: &'a SceneMemo,
    pub drawing: DrawingInputs,
}

/// What the canvas last painted of a drawing: its still part, and where the
/// values of a run stand on it. A clone holds nothing.
#[derive(Debug, Clone, Default)]
pub struct SceneMemo {
    still: still::StillPicture,
    values: BadgeLayoutMemo,
}

/// The host resolves run provenance and probe materialization. The canvas only
/// consumes display values and narrow probe-status/selected-trace lookups.
pub struct SceneOverlays<'a> {
    pub net_class_colors: &'a Arc<HashMap<u64, egui::Color32>>,
    pub operating_point: SolvedValues,
    /// Whether the drawing changed since the run the badges were read from,
    /// so they are drawn dimmed until the next run replaces them.
    pub operating_point_stale: bool,
    pub probe_status: &'a dyn Fn(&SchematicProbe) -> ProbeVisualStatus,
    pub selected_trace_expression: &'a dyn Fn() -> Option<&'a str>,
    /// The colour each wire takes from its net's trace while the plot shows
    /// it, and whether that trace is the one the reader is on.
    pub wire_traces: &'a Arc<HashMap<u64, (egui::Color32, bool)>>,
    /// The colour of the trace of a probe's signal while the plot shows it.
    pub probe_trace: &'a dyn Fn(&SchematicProbe) -> Option<egui::Color32>,
    /// Each instance's open terminals (nothing meets them), which take the
    /// open-pin mark.
    pub open_pins: &'a Arc<HashMap<u64, Vec<Point>>>,
    /// The instances whose master's interface moved on since they were
    /// placed, which are drawn in the warning colour until updated.
    pub stale_instances: &'a Arc<HashSet<u64>>,
    /// Where each off-sheet connector's partners stand on the other sheets,
    /// such as `p2 B3`, and where by its flag that is lettered, by connector;
    /// absent for one with no partner.
    pub off_sheet_references: &'a Arc<HashMap<u64, PartnerReference>>,
    /// What each part the run set sweeps letters in its value's place, such
    /// as `1k…10k (4)`, in the accent colour; absent for a part not swept.
    pub swept_values: &'a HashMap<u64, String>,
    /// Each source that follows a stimulus, by part id: it is drawn and
    /// lettered as the stimulus drives it, with the stimulus's name beside it.
    /// Absent for every other part.
    pub drives: &'a HashMap<u64, FollowerDrive>,
}

/// One source that follows a stimulus, as the canvas draws it.
#[derive(Debug, Clone, PartialEq)]
pub struct FollowerDrive {
    /// The source as its stimulus drives it: what its symbol and value are
    /// drawn from.
    pub driven: rspice_design::schematic::component::Component,
    /// The stimulus's name, or `None` when the project no longer has the
    /// stimulus the source follows.
    pub stimulus: Option<String>,
}

pub struct SceneSymbols<'a> {
    pub library: Option<&'a SymbolLibrary>,
    pub context: &'a SchematicSymbolContext,
}

pub fn draw_content(
    painter: &Painter,
    available: Rect,
    viewport: &Viewport,
    view: &SceneView<'_>,
    symbols: SceneSymbols<'_>,
    overlays: SceneOverlays<'_>,
    sheet_variables: impl Fn() -> SheetTextVariables,
) {
    let symbol_context = symbols.context;
    // Read once a frame: every element below paints from this context's
    // palette.
    let tokens = Tokens::get(painter.ctx());
    let palette = &tokens.color;
    let band_annotations = live_band(view).filter(|_| view.selection_filter.annotations);

    // Viewport culling: only elements whose bounds intersect the visible
    // world rect are transformed and tessellated.
    let world = viewport.visible_world_rect(CULL_MARGIN);
    let (wx0, wy0, wx1, wy1) = world;

    // The still part of the drawing, layer by layer. The pointer's marks and
    // the values of a run go between the layers.
    let paint = |painters: &still::LayerPainters, world: still::WorldRect| {
        paint_still(
            painters, viewport, view, &symbols, &overlays, palette, world,
        );
    };
    let layers = match view.kept {
        Some(kept) => {
            let key = still_key(painter, viewport, view, &symbols, &overlays, kept.drawing);
            kept.memo.still.layers(painter, viewport, key, paint)
        }
        None => Arc::new(still::record(painter, |painters| paint(painters, world))),
    };
    let paint_layer = |layer: still::Layer| {
        painter.extend(layers[layer as usize].iter().cloned());
    };

    // A filled shape's inside goes beneath everything it may enclose.
    let shape_in_view =
        |shape: &rspice_design::schematic::documentation_shape::DocumentationShape| {
            let (min, max) = documentation_shape_bounds(shape);
            view.design.object_is_visible(shape.id)
                && (max.x as f32) >= wx0
                && (min.x as f32) <= wx1
                && (max.y as f32) >= wy0
                && (min.y as f32) <= wy1
        };
    for shape in view
        .design
        .document
        .documentation_shapes
        .iter()
        .filter(|shape| shape_in_view(shape))
    {
        let selected = view.editor.selection.has_documentation_shape(shape.id)
            || band_annotations.is_some_and(|band| band.takes_documentation_shape(shape));
        draw_documentation_shape_fill(painter, viewport, shape, selected, palette);
    }

    // A hovered conductor's halo goes beneath every conductor.
    let selection = &view.editor.selection;
    draw_conductor_hover(painter, viewport, view, |target| match target {
        PointerTarget::Wire(id) => selection.wires.contains(&id),
        PointerTarget::Bus(id) => selection.has_bus(id),
        PointerTarget::BusTap(id) => selection.has_bus_tap(id),
        _ => false,
    });

    paint_layer(still::Layer::Conductors);
    paint_layer(still::Layer::Parts);
    draw_part_hover(painter, viewport, view, symbol_context, &overlays, palette);

    draw_operating_point_annotations(
        painter,
        available,
        viewport,
        &view.design,
        symbol_context,
        view.hover,
        &overlays,
        view.kept.map(|kept| &kept.memo.values),
    );

    // Presentation geometry is a background documentation layer. It remains
    // selectable, but is intentionally painted below authored text and names.
    for shape in view
        .design
        .document
        .documentation_shapes
        .iter()
        .filter(|shape| shape_in_view(shape))
    {
        let selected = view.editor.selection.has_documentation_shape(shape.id)
            || band_annotations.is_some_and(|band| band.takes_documentation_shape(shape));
        draw_documentation_shape(
            painter,
            viewport,
            shape,
            selected,
            view.hover == Some(PointerTarget::DocumentationShape(shape.id)),
            palette,
        );
    }

    // Net labels are authored text, not derived annotations. Paint them after
    // junction and OP overlays so the source net name always remains legible.
    paint_layer(still::Layer::Names);
    draw_name_hover(painter, viewport, view, &overlays, palette);

    // Documentation objects are painted above electrical names but below
    // validation markers. They never participate in conductor rendering.
    // The sheet's values are read once, and only when a note is drawn.
    let mut note_variables = None;
    for note in &view.design.document.design_notes {
        if !view.design.object_is_visible(note.id) {
            continue;
        }
        let (min, max) = design_note_world_bounds(note);
        if (max.x as f32) < wx0
            || (min.x as f32) > wx1
            || (max.y as f32) < wy0
            || (min.y as f32) > wy1
        {
            continue;
        }
        let selected = view.editor.selection.has_design_note(note.id)
            || band_annotations.is_some_and(|band| band.takes_bounds(min, max));
        let variables = note_variables.get_or_insert_with(&sheet_variables);
        draw_design_note(
            painter,
            viewport,
            note,
            &DesignNoteRenderContext::for_document(view.design.document, variables),
            selected,
            view.hover == Some(PointerTarget::DesignNote(note.id)),
            palette,
        );
    }

    // Probe flags are durable output intent and remain visible above authored
    // conductor/text layers. Their reference is the exact bound expression
    // when resolved, otherwise the stable unbound P<n> marker identity.
    for probe in &view.design.document.probes {
        if !view.design.object_is_visible(probe.id) {
            continue;
        }
        let (min, max) = probe_world_bounds(probe);
        if (max.x as f32) < wx0
            || (min.x as f32) > wx1
            || (max.y as f32) < wy0
            || (min.y as f32) > wy1
        {
            continue;
        }
        // The probe of the trace selected in Results is highlighted, not
        // selected: Delete, Rotate and the inspector act on the selection.
        // The band previews what its release selects, by the drawn marker.
        let emphasis = if view.editor.selection.has_probe(probe.id)
            || band_annotations.is_some_and(|band| {
                let (min, max) = probe.layout_bounds();
                band.takes_bounds(min, max)
            }) {
            ProbeEmphasis::Selected
        } else if view.hover == Some(PointerTarget::Probe(probe.id)) {
            ProbeEmphasis::Hovered
        } else if (overlays.selected_trace_expression)()
            .zip(probe.source_expression.as_deref())
            .is_some_and(|(trace, expression)| {
                normalized_probe_expression(trace) == normalized_probe_expression(expression)
            })
        {
            ProbeEmphasis::Traced
        } else {
            ProbeEmphasis::Plain
        };
        draw_probe(
            painter,
            viewport,
            probe,
            (overlays.probe_status)(probe),
            emphasis,
            (overlays.probe_trace)(probe),
            palette,
        );
    }

    // The wire-vertex drag handle: a fixed-size ring, the same at every zoom.
    if let Some((hx, hy)) = view.hover_wire_vertex {
        let hover_pos = Point::new(hx, hy);
        let is_junction = view.design.active_junction_at(hover_pos).is_some();
        if !is_junction {
            painter.circle_stroke(
                viewport.schematic_to_screen(hover_pos),
                VERTEX_HANDLE_RADIUS,
                Stroke::new(1.0 / painter.pixels_per_point(), palette.canvas_select),
            );
        }
    }
}

/// The window of a live rubber band.
fn live_band(view: &SceneView<'_>) -> Option<SelectionWindow> {
    let band = &view.editor.selection_rect;
    let crossing = view.editor.selection_crossing;
    (band.is_active()).then(|| SelectionWindow::from_band(band.start, band.current, crossing))
}

/// The lit net, while the canvas lights one.
fn lit_net<'a>(view: &SceneView<'a>) -> Option<&'a NetHighlightState> {
    (view.net_highlighting.lights_selected_net()).then_some(&view.editor.net_highlight)
}

/// The palette of what is on the lit net.
fn lit_palette(palette: &Palette) -> Palette {
    Palette {
        wire: palette.canvas_net_highlight,
        net_label: palette.canvas_net_highlight,
        ..*palette
    }
}

/// Everything [`paint_still`] reads, to know what it painted again.
fn still_key<'a>(
    painter: &Painter,
    viewport: &Viewport,
    view: &'a SceneView<'_>,
    symbols: &SceneSymbols<'_>,
    overlays: &'a SceneOverlays<'_>,
    drawing: DrawingInputs,
) -> still::StillKey<'a> {
    let ctx = painter.ctx();
    still::StillKey {
        drawing,
        zoom: viewport.zoom,
        corner: viewport.bounds.min,
        pixels_per_point: painter.pixels_per_point(),
        palette: Tokens::get(ctx).color,
        tessellation: ctx.tessellation_options(|options| *options),
        letters: still::Letters::of(painter),
        library: (symbols.library).map(|library| std::ptr::from_ref(library).addr()),
        parameter_labels: view.parameter_labels,
        net_highlighting: view.net_highlighting,
        net_highlight: Cow::Borrowed(&view.editor.net_highlight),
        selection: Cow::Borrowed(&view.editor.selection),
        band: live_band(view).map(|band| (band, view.selection_filter)),
        drawn_elsewhere: view.drawn_elsewhere,
        moving_name: view.net_name_motion.map(|(label, _)| label),
        net_class_colors: Arc::clone(overlays.net_class_colors),
        wire_traces: Arc::clone(overlays.wire_traces),
        open_pins: Arc::clone(overlays.open_pins),
        stale_instances: Arc::clone(overlays.stale_instances),
        off_sheet_references: Arc::clone(overlays.off_sheet_references),
        swept_values: Cow::Borrowed(overlays.swept_values),
        drives: Cow::Borrowed(overlays.drives),
    }
}

/// Paint what stands still under the pointer, each layer to its own painter:
/// every conductor, part, junction and name that reaches into `world`. What
/// it reads is in [`still_key`].
fn paint_still(
    [conductors, parts, names]: &still::LayerPainters,
    viewport: &Viewport,
    view: &SceneView<'_>,
    symbols: &SceneSymbols<'_>,
    overlays: &SceneOverlays<'_>,
    palette: &Palette,
    (wx0, wy0, wx1, wy1): still::WorldRect,
) {
    let symbol_library = symbols.library;
    let symbol_context = symbols.context;
    let moving_name = view.net_name_motion.map(|(label, _)| label);
    // A live rubber band draws what its release will select, through the
    // same window and the same selection filter.
    let band = live_band(view);
    let filter = view.selection_filter;
    let band_for = |family: bool| band.filter(|_| family);
    let (band_wires, band_instances, band_labels) = (
        band_for(filter.wires),
        band_for(filter.instances),
        band_for(filter.labels),
    );

    let cache = view.design.canvas_cache;
    let visible_wire_indices = cache
        .map(|cache| cache.wire_indices_in_world_rect(wx0, wy0, wx1, wy1))
        .unwrap_or_else(|| (0..view.design.document.wires.len()).collect());

    let painter = conductors;
    // The lit net: its wires, buses and taps, its labels and its pins.
    let lit_net = lit_net(view);
    let lit_palette = lit_palette(palette);

    for bus in &view.design.document.buses {
        if !view.design.object_is_visible(bus.id) {
            continue;
        }
        if !polyline_intersects_view(&bus.points, wx0, wy0, wx1, wy1) {
            continue;
        }
        let selected = view.editor.selection.has_bus(bus.id)
            || band_wires.is_some_and(|band| band.takes_polyline(&bus.points));
        if let Some(&(colour, lit)) = overlays.wire_traces.get(&bus.id) {
            if selected || lit {
                draw_hover_halo(
                    painter,
                    viewport,
                    &bus.points,
                    bus_band_width_pt(viewport.zoom, painter.pixels_per_point()),
                );
            }
            let traced = Palette {
                wire: colour,
                ..*palette
            };
            draw_bus(painter, viewport, bus, false, &traced);
        } else {
            let lit = lit_net.is_some_and(|net| net.is_bus_highlighted(bus));
            let palette = if lit { &lit_palette } else { palette };
            draw_bus(painter, viewport, bus, selected, palette);
        }
    }

    // Wires of one style that meet end to end are painted as one path, so the
    // corner two wires form is a mitered join. Plain wires go down first,
    // then class colours, highlighted nets and the selection, so emphasis
    // stays on top.
    type ConductorStyle = (u8, [u8; 4]);
    let mut conductor_groups: BTreeMap<ConductorStyle, (ConductorInk, Vec<usize>)> =
        BTreeMap::new();
    // The ink of every wire drawn other than plain, by wire index, so a
    // junction takes the colour and the width of what it joins.
    let mut inked_wires: HashMap<usize, ConductorInk> = HashMap::new();
    for index in visible_wire_indices {
        let Some(wire) = view.design.document.wires.get(index) else {
            continue;
        };
        if !view.design.object_is_visible(wire.id) {
            continue;
        }
        if let Some((min, max)) = cache.and_then(|c| c.wire_bounds().get(index))
            && ((max.x as f32) < wx0
                || (min.x as f32) > wx1
                || (max.y as f32) < wy0
                || (min.y as f32) > wy1)
        {
            continue;
        }
        let is_selected = view.editor.selection.wires.contains(&wire.id)
            || band_wires.is_some_and(|band| band.takes_polyline(&wire.points));

        let ink = wire_ink(view, overlays, wire, is_selected);
        if ink != ConductorInk::Plain {
            inked_wires.insert(index, ink);
        }
        if let Some(bridge) = wire.drawn_bridge() {
            draw_wire_bridge(painter, viewport, wire.points[0], bridge, ink, palette);
            continue;
        }
        let colour_key = match ink {
            ConductorInk::Class(colour)
            | ConductorInk::Traced(colour)
            | ConductorInk::TracedLit(colour) => colour.to_array(),
            ConductorInk::Plain | ConductorInk::Highlighted | ConductorInk::Selected => [0; 4],
        };
        conductor_groups
            .entry((ink.rank(), colour_key))
            .or_insert_with(|| (ink, Vec::new()))
            .1
            .push(index);
    }
    // The chains are held across frames while the grouping and the wires
    // stand still.
    let wires = &view.design.document.wires;
    let groups: ConductorGroups = conductor_groups.into_values().collect();
    let chains = match cache {
        Some(cache) => cache.conductor_chains(wires, groups),
        None => std::sync::Arc::new(
            groups
                .into_iter()
                .map(|(ink, indices)| {
                    let polylines = indices.iter().map(|index| wires[*index].points.as_slice());
                    (ink, chain_conductors(polylines))
                })
                .collect(),
        ),
    };
    for (ink, chains) in chains.iter() {
        for chain in chains {
            if matches!(ink, ConductorInk::TracedLit(_)) {
                let width = super::drawing::conductor_width_pt(
                    viewport.zoom,
                    painter.pixels_per_point(),
                    ink.emphasis(),
                );
                draw_hover_halo(painter, viewport, chain, width);
            }
            draw_conductor(painter, viewport, chain, *ink, palette);
        }
    }

    for tap in &view.design.document.bus_taps {
        if !view.design.object_is_visible(tap.id) {
            continue;
        }
        let route = crate::bus_geometry::bus_tap_route_points(tap);
        let Some(first) = route.first() else {
            continue;
        };
        let (mut min_x, mut max_x, mut min_y, mut max_y) = (first.x, first.x, first.y, first.y);
        for point in &route[1..] {
            min_x = min_x.min(point.x);
            max_x = max_x.max(point.x);
            min_y = min_y.min(point.y);
            max_y = max_y.max(point.y);
        }
        if (max_x as f32) < wx0
            || (min_x as f32) > wx1
            || (max_y as f32) < wy0
            || (min_y as f32) > wy1
        {
            continue;
        }
        let selected = view.editor.selection.has_bus_tap(tap.id)
            || band_wires.is_some_and(|band| band.takes_polyline(&route));
        let lit = lit_net.is_some_and(|net| net.is_tap_highlighted(tap));
        let palette = if lit { &lit_palette } else { palette };
        draw_bus_tap(painter, viewport, tap, selected, palette);
    }

    let painter = parts;
    for component in &view.design.document.components {
        if !view.design.object_is_visible(component.id)
            || view.drawn_elsewhere == Some(component.id)
        {
            continue;
        }
        let (min, max) = symbol_context.component_bounds(component);
        if (max.x as f32) < wx0
            || (min.x as f32) > wx1
            || (max.y as f32) < wy0
            || (min.y as f32) > wy1
        {
            continue;
        }
        let is_selected = view.editor.selection.components.contains(&component.id)
            || band_instances.is_some_and(|band| band.takes_bounds(min, max));
        let excluded_palette;
        let palette = if component.is_excluded_from_simulation() {
            excluded_palette = super::drawing::excluded_from_simulation_palette(palette);
            &excluded_palette
        } else {
            palette
        };
        let stale_palette;
        let palette = if overlays.stale_instances.contains(&component.id) {
            stale_palette = stale_instance_palette(palette);
            &stale_palette
        } else {
            palette
        };
        let follower = overlays.drives.get(&component.id);
        let component = follower.map_or(component, |follower| &follower.driven);
        // A swept part letters its values where its value stands, in the
        // accent colour; the drawing keeps the value it holds.
        let swept;
        let (component, palette) = match overlays.swept_values.get(&component.id) {
            Some(text) => {
                let mut lettered = component.clone();
                lettered.value.clone_from(text);
                lettered.value_pieces.clear();
                swept = (
                    lettered,
                    Palette {
                        text_dim: palette.accent,
                        ..*palette
                    },
                );
                (&swept.0, &swept.1)
            }
            None => (component, palette),
        };

        draw_component(
            painter,
            viewport,
            component,
            is_selected,
            symbol_library,
            symbol_context,
            view.parameter_labels,
            palette,
        );
        if let Some(follower) = follower {
            draw_stimulus_name(
                painter,
                viewport,
                component,
                follower.stimulus.as_deref(),
                view.parameter_labels,
                palette,
            );
        }
        if let Some(open) = overlays.open_pins.get(&component.id) {
            draw_open_pin_marks(
                painter,
                viewport,
                open,
                if is_selected {
                    palette.canvas_select
                } else {
                    palette.symbol
                },
            );
        }
        if component.has_no_connects() {
            draw_no_connect_marks(
                painter,
                viewport,
                &symbol_context.no_connect_points(component),
                palette.wire,
            );
        }
        if let Some(net) = lit_net.filter(|net| net.is_on_part(component.id)) {
            for (pin, end) in symbol_context.named_terminal_points(component) {
                if net.is_pin_highlighted(component.id, &pin) {
                    draw_lit_pin(painter, viewport, end, palette);
                }
            }
        }
    }

    for junction in &view.design.document.junctions {
        if !view.design.object_is_visible(junction.id) {
            continue;
        }
        let (jx, jy) = (junction.pos.x as f32, junction.pos.y as f32);
        if jx < wx0 || jx > wx1 || jy < wy0 || jy > wy1 {
            continue;
        }
        draw_junction(
            painter,
            viewport,
            junction.pos,
            JunctionPaint {
                selected: view.editor.selection.has_junction(junction.pos)
                    || band_wires.is_some_and(|band| band.takes_point(junction.pos)),
                hovered: false,
                incident: incident_ink(view, cache, &inked_wires, junction.pos),
            },
            palette,
        );
    }

    let painter = names;
    for label in &view.design.document.net_labels {
        if !view.design.object_is_visible(label.id) || moving_name == Some(label.id) {
            continue;
        }
        let (min, max) = net_label_world_bounds(label);
        if (max.x as f32) < wx0
            || (min.x as f32) > wx1
            || (max.y as f32) < wy0
            || (min.y as f32) > wy1
        {
            continue;
        }
        let banded = band_labels.is_some_and(|band| band.takes_bounds(min, max));
        draw_name(painter, viewport, view, overlays, palette, label, banded);
    }
}

/// The ink `wire` is drawn in, `selected` while it is or a live band takes it.
fn wire_ink(
    view: &SceneView<'_>,
    overlays: &SceneOverlays<'_>,
    wire: &Wire,
    selected: bool,
) -> ConductorInk {
    let net_ink = match view.net_highlighting {
        policy
            if policy.lights_selected_net()
                && view.editor.net_highlight.is_wire_highlighted(wire.id) =>
        {
            ConductorInk::Highlighted
        }
        SchematicNetHighlighting::NetClassColors => overlays
            .net_class_colors
            .get(&wire.id)
            .map_or(ConductorInk::Plain, |colour| ConductorInk::Class(*colour)),
        SchematicNetHighlighting::SelectedNet
        | SchematicNetHighlighting::SelectedNetAcrossHierarchy
        | SchematicNetHighlighting::Off => ConductorInk::Plain,
    };
    match overlays.wire_traces.get(&wire.id) {
        Some(&(colour, lit)) if lit || selected || net_ink == ConductorInk::Highlighted => {
            ConductorInk::TracedLit(colour)
        }
        Some(&(colour, _)) => ConductorInk::Traced(colour),
        None if selected => ConductorInk::Selected,
        None => net_ink,
    }
}

/// Paint one net label's name as it stands, selected while it is or while a
/// live band takes it.
fn draw_name(
    painter: &Painter,
    viewport: &Viewport,
    view: &SceneView<'_>,
    overlays: &SceneOverlays<'_>,
    palette: &Palette,
    label: &NetLabel,
    banded: bool,
) {
    let lit = lit_net(view).is_some_and(|net| net.is_name_highlighted(&label.name));
    let lit_palette = lit_palette(palette);
    draw_net_label_attached(
        painter,
        viewport,
        label,
        NetLabelPaint {
            selected: view.editor.selection.has_net_label(label.id) || banded,
            preview: false,
            partners: overlays.off_sheet_references.get(&label.id),
        },
        if lit { &lit_palette } else { palette },
    );
}

/// The name a drag moves, at its place now, and the outline of the label the
/// pointer is on.
fn draw_name_hover(
    painter: &Painter,
    viewport: &Viewport,
    view: &SceneView<'_>,
    overlays: &SceneOverlays<'_>,
    palette: &Palette,
) {
    let labels = &view.design.document.net_labels;
    let label = |id: u64| {
        let label = labels.iter().find(|label| label.id == id)?;
        view.design.object_is_visible(id).then_some(label)
    };
    if let Some((moving, delta)) = view.net_name_motion
        && let Some(label) = label(moving)
    {
        let mut label = label.clone();
        label.text_offset = super::net_labels::dragged_name_offset(&label, delta);
        draw_name(painter, viewport, view, overlays, palette, &label, false);
    }
    if let Some(PointerTarget::NetLabel(id)) = view.hover
        && !view.editor.selection.has_net_label(id)
        && let Some(label) = label(id)
    {
        super::net_labels::draw_net_label_hover(painter, viewport, label);
    }
}

/// The mark of the part or the junction the pointer is on. A part that is
/// selected already draws nothing extra.
fn draw_part_hover(
    painter: &Painter,
    viewport: &Viewport,
    view: &SceneView<'_>,
    symbol_context: &SchematicSymbolContext,
    overlays: &SceneOverlays<'_>,
    palette: &Palette,
) {
    let document = view.design.document;
    if let Some(PointerTarget::Component(id)) = view.hover
        && view.drawn_elsewhere != Some(id)
        && !view.editor.selection.components.contains(&id)
        && let Some(component) = document.components.iter().find(|part| part.id == id)
    {
        // The hover outline is the pick bounds the click tests.
        let (min, max) = symbol_context.component_bounds(component);
        draw_hover_outline(
            painter,
            Rect::from_two_pos(
                viewport.schematic_to_screen(min),
                viewport.schematic_to_screen(max),
            ),
        );
    }
    let on = match view.hover {
        Some(PointerTarget::Junction(at)) => Some(at),
        _ => view.hover_wire_vertex.map(|(x, y)| Point::new(x, y)),
    };
    if let Some(at) = on.filter(|at| view.design.active_junction_at(*at).is_some())
        && !view.editor.selection.has_junction(at)
    {
        let selected = &view.editor.selection.wires;
        let ink = (view.design.canvas_cache)
            .map_or_else(
                || (0..document.wires.len()).collect(),
                |cache| cache.wire_indices_at_point(at),
            )
            .into_iter()
            .filter_map(|index| document.wires.get(index))
            .filter(|wire| view.design.object_is_visible(wire.id) && wire.contains_point(at))
            .map(|wire| wire_ink(view, overlays, wire, selected.contains(&wire.id)))
            .fold(ConductorInk::Plain, ConductorInk::max);
        draw_junction_hover(painter, viewport, at, ink, palette);
    }
}

/// The wire-vertex drag handle's ring, in points.
pub(crate) const VERTEX_HANDLE_RADIUS: f32 = 3.0;

/// The hover pre-highlight for a conductor or an instance, drawn beneath the
/// conductor it outlines or after the instance family. A hovered object
/// that is already selected draws nothing extra.
fn draw_conductor_hover(
    painter: &Painter,
    viewport: &Viewport,
    view: &SceneView<'_>,
    selected: impl Fn(PointerTarget) -> bool,
) {
    let Some(target) = view.hover.filter(|target| !selected(*target)) else {
        return;
    };
    let document = view.design.document;
    let ppp = painter.pixels_per_point();
    match target {
        PointerTarget::Wire(id) => {
            if let Some(wire) = document.wires.iter().find(|wire| wire.id == id) {
                let width = super::drawing::conductor_width_pt(
                    viewport.zoom,
                    ppp,
                    super::lod::Emphasis::Plain,
                );
                draw_hover_halo(painter, viewport, &wire.points, width);
            }
        }
        PointerTarget::Bus(id) => {
            if let Some(bus) = document.buses.iter().find(|bus| bus.id == id) {
                let width = bus_band_width_pt(viewport.zoom, ppp);
                draw_hover_halo(painter, viewport, &bus.points, width);
            }
        }
        PointerTarget::BusTap(id) => {
            if let Some(tap) = document.bus_taps.iter().find(|tap| tap.id == id) {
                let route = crate::bus_geometry::bus_tap_route_points(tap);
                draw_hover_halo(
                    painter,
                    viewport,
                    &route,
                    bus_tap_width_pt(viewport.zoom, ppp),
                );
            }
        }
        PointerTarget::Component(_)
        | PointerTarget::DesignNote(_)
        | PointerTarget::DocumentationShape(_)
        | PointerTarget::Probe(_)
        | PointerTarget::NetLabel(_)
        | PointerTarget::Junction(_) => {}
    }
}

/// The most emphasized ink among the drawn wires that pass through `point`.
/// Candidates come from the cache's spatial bins when it is fresh.
fn incident_ink(
    view: &SceneView<'_>,
    cache: Option<&crate::session::canvas_cache::CanvasCache>,
    inked_wires: &HashMap<usize, ConductorInk>,
    point: Point,
) -> ConductorInk {
    if inked_wires.is_empty() {
        return ConductorInk::Plain;
    }
    let wires = &view.design.document.wires;
    let candidates: Vec<usize> = cache.map_or_else(
        || inked_wires.keys().copied().collect(),
        |cache| cache.wire_indices_at_point(point),
    );
    candidates
        .into_iter()
        .filter_map(|index| inked_wires.get(&index).map(|ink| (index, *ink)))
        .filter(|(index, _)| {
            wires
                .get(*index)
                .is_some_and(|wire| wire.contains_point(point))
        })
        .fold(ConductorInk::Plain, |ink, (_, other)| ink.max(other))
}

fn polyline_intersects_view(points: &[Point], wx0: f32, wy0: f32, wx1: f32, wy1: f32) -> bool {
    let Some(first) = points.first() else {
        return false;
    };
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (first.x, first.y, first.x, first.y);
    for point in &points[1..] {
        min_x = min_x.min(point.x);
        min_y = min_y.min(point.y);
        max_x = max_x.max(point.x);
        max_y = max_y.max(point.y);
    }
    (max_x as f32) >= wx0 && (min_x as f32) <= wx1 && (max_y as f32) >= wy0 && (min_y as f32) <= wy1
}

pub fn normalized_probe_expression(expression: &str) -> String {
    expression
        .chars()
        .filter(|character| !character.is_ascii_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

/// The colour of a net's class: ground or supply. A signal is painted as a
/// wire: a net colour is an explicit assignment, and a hash of the name
/// lands on the wire, selection and class hues as often as not.
///
/// The class is the design's, so the canvas and the Connectivity dialog
/// agree. Guessing it from the name painted `VSS` as ground, which the deck
/// keeps off node 0, and a signal called `vcc_ok` as a supply.
pub fn net_class_color(
    class: rspice_design::connectivity::summary::NetClass,
    palette: &Palette,
) -> Option<egui::Color32> {
    use rspice_design::connectivity::summary::NetClass;
    match class {
        NetClass::Ground => Some(palette.net_class_ground),
        NetClass::Supply => Some(palette.net_class_supply),
        NetClass::Signal => None,
    }
}

#[cfg(test)]
mod band_tests {
    use super::*;
    use rspice_design::schematic::{
        document::SchematicDocument, document_policy::SelectionCrossingPolicy,
        selection::Selection, wire::Wire,
    };

    /// The ids of the wires a scene paints in the selection colour.
    fn painted_selected(document: &SchematicDocument, editor: &EditorSession) -> usize {
        let ctx = egui::Context::default();
        let bounds = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 200.0));
        let painter = Painter::new(
            ctx,
            egui::LayerId::new(egui::Order::Foreground, egui::Id::new("band-test")),
            bounds,
        );
        let viewport = Viewport {
            offset: egui::Pos2::new(50.0, 100.0),
            zoom: 1.0,
            bounds,
        };
        let context = SchematicSymbolContext::default();
        draw_content(
            &painter,
            bounds,
            &viewport,
            &SceneView {
                design: DesignView {
                    document,
                    canvas_cache: None,
                    sheet_catalog: None,
                    parameter_labels: Default::default(),
                },
                editor,
                net_highlighting: SchematicNetHighlighting::Off,
                parameter_labels: SchematicParameterLabelVisibility::NamesAndValues,
                hover_wire_vertex: None,
                selection_filter: SchematicSelectionFilter::default(),
                hover: None,
                drawn_elsewhere: None,
                net_name_motion: None,
                kept: None,
            },
            SceneSymbols {
                library: None,
                context: &context,
            },
            SceneOverlays {
                net_class_colors: &Arc::default(),
                operating_point: SolvedValues::default(),
                operating_point_stale: false,
                probe_status: &|_| ProbeVisualStatus::Materialized,
                selected_trace_expression: &|| None,
                wire_traces: &Arc::default(),
                probe_trace: &|_| None,
                open_pins: &Arc::default(),
                stale_instances: &Arc::default(),
                off_sheet_references: &Arc::default(),
                swept_values: &HashMap::new(),
                drives: &HashMap::new(),
            },
            SheetTextVariables::default,
        );
        let select = Tokens::get(painter.ctx()).color.canvas_select;
        let mut count = 0;
        painter.for_each_shape(|shape| {
            if let egui::Shape::Path(path) = &shape.shape
                && path.stroke.color == egui::epaint::ColorMode::Solid(select)
            {
                count += 1;
            }
        });
        count
    }

    /// One long wire, and the selection a release of `band` would make.
    fn drag(start: Point, current: Point) -> (usize, Selection) {
        let document = SchematicDocument {
            wires: vec![Wire::segment(1, Point::new(0, 0), Point::new(200, 0))],
            ..SchematicDocument::default()
        };
        // A fresh session selects by drag direction.
        let mut editor = EditorSession::default();
        assert_eq!(
            editor.selection_crossing,
            SelectionCrossingPolicy::Directional
        );
        editor.selection_rect.start_at(start);
        editor.selection_rect.update(current);
        let mut released = Selection::default();
        SchematicSymbolContext::default().select_in_rect(
            &document,
            &mut released,
            SelectionWindow::from_band(start, current, editor.selection_crossing),
            false,
        );
        (painted_selected(&document, &editor), released)
    }

    /// A left-to-right band is a window: over one end of a long wire it
    /// neither shows the wire selected nor selects it. A right-to-left band
    /// is a crossing: across the middle of the wire, with no vertex inside,
    /// it shows the wire selected and selects it. Before, the preview took
    /// any vertex inside the box in both modes.
    #[test]
    fn the_live_band_shows_exactly_what_its_release_selects() {
        let (painted, released) = drag(Point::new(-10, -10), Point::new(50, 10));
        assert_eq!(painted, 0, "a window over one end shows nothing selected");
        assert!(!released.has_wire(1));

        let (painted, released) = drag(Point::new(110, 10), Point::new(90, -10));
        assert!(
            painted > 0,
            "a crossing band over the middle shows the wire"
        );
        assert!(released.has_wire(1));
    }
}

#[cfg(test)]
mod hover_tests {
    use super::*;
    use rspice_design::schematic::{
        component::Component, component_type::ComponentType, document::SchematicDocument,
        rotation::Rotation,
    };
    use rspice_ui_kit::raster::HeadlessContext as _;

    /// Every shape a scene paints, in paint order.
    fn paint(
        document: &SchematicDocument,
        editor: &EditorSession,
        hover: Option<PointerTarget>,
    ) -> Vec<egui::Shape> {
        paint_with_open_pins(document, editor, hover, &HashMap::new())
    }

    fn paint_with_open_pins(
        document: &SchematicDocument,
        editor: &EditorSession,
        hover: Option<PointerTarget>,
        open_pins: &HashMap<u64, Vec<Point>>,
    ) -> Vec<egui::Shape> {
        paint_with_overlays(document, editor, hover, open_pins, HashMap::new())
    }

    fn paint_with_overlays(
        document: &SchematicDocument,
        editor: &EditorSession,
        hover: Option<PointerTarget>,
        open_pins: &HashMap<u64, Vec<Point>>,
        wire_traces: HashMap<u64, (egui::Color32, bool)>,
    ) -> Vec<egui::Shape> {
        let ctx = egui::Context::default();
        rspice_ui_kit::Theme::default().apply(&ctx);
        let _ = ctx.run_headless(egui::RawInput::default(), |_| {});
        let bounds = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 200.0));
        let painter = Painter::new(
            ctx,
            egui::LayerId::new(egui::Order::Foreground, egui::Id::new("hover-test")),
            bounds,
        );
        let viewport = Viewport {
            offset: egui::Pos2::new(50.0, 100.0),
            zoom: 1.0,
            bounds,
        };
        let context = SchematicSymbolContext::default();
        draw_content(
            &painter,
            bounds,
            &viewport,
            &SceneView {
                design: DesignView {
                    document,
                    canvas_cache: None,
                    sheet_catalog: None,
                    parameter_labels: Default::default(),
                },
                editor,
                net_highlighting: SchematicNetHighlighting::Off,
                parameter_labels: SchematicParameterLabelVisibility::NamesAndValues,
                hover_wire_vertex: None,
                selection_filter: SchematicSelectionFilter::default(),
                hover,
                drawn_elsewhere: None,
                net_name_motion: None,
                kept: None,
            },
            SceneSymbols {
                library: None,
                context: &context,
            },
            SceneOverlays {
                net_class_colors: &Arc::default(),
                operating_point: SolvedValues::default(),
                operating_point_stale: false,
                probe_status: &|_| ProbeVisualStatus::Materialized,
                selected_trace_expression: &|| None,
                wire_traces: &Arc::new(wire_traces),
                probe_trace: &|_| None,
                open_pins: &Arc::new(open_pins.clone()),
                stale_instances: &Arc::default(),
                off_sheet_references: &Arc::default(),
                swept_values: &HashMap::new(),
                drives: &HashMap::new(),
            },
            SheetTextVariables::default,
        );
        let mut shapes = Vec::new();
        painter.for_each_shape(|shape| shapes.push(shape.shape.clone()));
        shapes
    }

    #[test]
    fn scalar_label_diamond_keeps_its_ink_above_the_plotted_wire() {
        use rspice_design::schematic::{net_label::NetLabel, wire::Wire};
        let document = SchematicDocument {
            wires: vec![Wire::segment(1, Point::origin(), Point::new(200, 0))],
            net_labels: vec![NetLabel::new(2, Point::new(100, 0), "SCLK")],
            ..Default::default()
        };
        let trace = egui::Color32::from_rgb(31, 174, 255);
        let gold = Tokens::default().color.net_label;
        for (lit, selected) in [(false, false), (true, false), (true, true)] {
            let mut editor = EditorSession::default();
            if selected {
                editor.selection.select_net_label(2);
            }
            let shapes = paint_with_overlays(
                &document,
                &editor,
                None,
                &HashMap::new(),
                HashMap::from([(1, (trace, lit))]),
            );
            let mut visible = false;
            let mut traced = false;
            for shape in shapes {
                let egui::Shape::Path(path) = shape else {
                    continue;
                };
                if path.stroke.color == egui::epaint::ColorMode::Solid(trace) {
                    traced = true;
                    visible = false;
                } else if path.closed
                    && path.points.len() == 4
                    && path.fill == gold
                    && Rect::from_points(&path.points).center() == egui::pos2(150.0, 100.0)
                {
                    visible = true;
                }
            }
            assert!(traced, "the wire keeps the trace colour");
            assert!(visible, "the gold diamond is on top of the trace");
        }
    }

    fn resistor() -> SchematicDocument {
        SchematicDocument {
            components: vec![Component::new(
                1,
                ComponentType::Resistor,
                Point::new(100, 0),
            )],
            ..SchematicDocument::default()
        }
    }

    /// An open terminal takes a hollow square centred on it, 5 pt a side at
    /// zoom 1 (3 wu is under the 4-pt floor, and an odd pixel count keeps
    /// the 1-pt outline crisp and square about the lead), outlined 1 pt in
    /// the symbol colour, or the selection colour when the instance is
    /// selected. A connected terminal takes nothing.
    #[test]
    fn an_open_pin_takes_a_hollow_square_in_the_instance_colour() {
        let document = resistor();
        let terminal =
            SchematicSymbolContext::default().terminal_points(&document.components[0])[0];
        let open = HashMap::from([(1, vec![terminal])]);
        let squares = |shapes: &[egui::Shape]| -> Vec<(Rect, egui::Color32, f32)> {
            shapes
                .iter()
                .filter_map(|shape| match shape {
                    egui::Shape::Rect(mark)
                        if mark.fill == egui::Color32::TRANSPARENT
                            && mark.rect.size() == egui::Vec2::splat(5.0) =>
                    {
                        Some((mark.rect, mark.stroke.color, mark.stroke.width))
                    }
                    _ => None,
                })
                .collect()
        };
        let palette = Tokens::default().color;
        let editor = EditorSession::default();
        let marks = squares(&paint_with_open_pins(&document, &editor, None, &open));
        assert_eq!(marks.len(), 1, "one open terminal, one mark");
        let (mark, colour, width) = marks[0];
        assert_eq!((colour, width), (palette.symbol, 1.0));
        let centre = egui::pos2(terminal.x as f32 + 50.0, terminal.y as f32 + 100.0);
        assert_eq!(mark.center(), centre, "centred on the terminal");
        assert!(
            squares(&paint(&document, &editor, None)).is_empty(),
            "a connected pin has no mark"
        );
        let mut selected = EditorSession::default();
        selected.selection.components.insert(1);
        assert_eq!(
            squares(&paint_with_open_pins(&document, &selected, None, &open))[0].1,
            palette.canvas_select
        );
    }

    /// A pin marked no-connect takes a cross at its end in the wire ink, and
    /// keeps it on that pin when the part turns.
    #[test]
    fn a_no_connect_pin_takes_a_cross_at_its_end_that_turns_with_the_part() {
        let palette = Tokens::default().color;
        let editor = EditorSession::default();
        let crosses = |document: &SchematicDocument| -> Vec<egui::Pos2> {
            let strokes = paint(document, &editor, None)
                .into_iter()
                .filter_map(|shape| match shape {
                    egui::Shape::LineSegment { points, stroke } if stroke.color == palette.wire => {
                        Some(points)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(strokes.len() % 2, 0, "a cross is two strokes");
            strokes
                .chunks(2)
                .map(|pair| {
                    let centre = pair[0][0].lerp(pair[0][1], 0.5);
                    assert_eq!(pair[1][0].lerp(pair[1][1], 0.5), centre, "one centre");
                    centre
                })
                .collect()
        };
        let minus_end = |document: &SchematicDocument| {
            let (_, end) = SchematicSymbolContext::default()
                .named_terminal_points(&document.components[0])
                .into_iter()
                .find(|(pin, _)| pin == "-")
                .expect("a resistor has a minus pin");
            egui::pos2(end.x as f32 + 50.0, end.y as f32 + 100.0)
        };
        let mut document = resistor();
        assert!(crosses(&document).is_empty(), "an unmarked part has none");
        document.components[0].set_no_connect("-", true);
        assert_eq!(crosses(&document), [minus_end(&document)]);
        document.components[0].rotation = Rotation::R90;
        assert_eq!(crosses(&document), [minus_end(&document)]);
    }
}
