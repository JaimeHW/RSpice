//! Component-shelf drag-and-drop contract for the schematic canvas.
//!
//! Shelf drags are deliberately ephemeral egui payloads. They do not arm a
//! placement tool or alter the open document until the pointer is released
//! over an editable schematic canvas. Releasing elsewhere or pressing Escape
//! is therefore a true cancellation with no state to roll back.

use std::sync::Arc;

use egui::{InputState, Key, Modifiers, Popup, Response};

use super::interaction::connect_pins_inside_wires;
use super::parts::{CanvasFacts, CanvasParts};
use crate::state::part_placement::PartPlacement;
use crate::state::{
    ComponentType, LibraryCellInstance, NetLabel, NetLabelKind, PendingStimulusPlacement, Point,
};
use rspice_design::schematic::component_edit::{ComponentModelOverride, Orientation};

use super::selection_transform::SelectionTransform;

/// Typed payload shared by component-shelf drag sources and the schematic
/// canvas drop target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchematicShelfDragPayload {
    Primitive(ComponentType),
    /// Boxed: a bound cell instance dwarfs a primitive's component type, and
    /// this payload rides in drag state alongside the primitive case.
    LibraryCell(Box<LibraryCellInstance>),
    /// A stimulus definition dragged off the Component shelf. Boxed for the
    /// same reason the cell binding is: it carries the copied card.
    Stimulus(Box<PendingStimulusPlacement>),
    /// A native device with its own model card and symbol skin: a variant
    /// row (Zener Diode, Battery) or a library part's card.
    NativeDevice {
        kind: ComponentType,
        variant: Option<String>,
        model: String,
        /// The source the placed part names for the card.
        library: Option<String>,
    },
    /// A supply rail: a net label named for the rail, attached to the pin or
    /// wire it lands on.
    Supply {
        name: &'static str,
        kind: NetLabelKind,
    },
    /// A part of a library folder, by its key in the parts index: the drop
    /// copies its file into the project, then places the project's copy.
    FolderPart {
        key: String,
        /// The part as its file has it, which the drag draws.
        part: Box<SchematicShelfDragPayload>,
    },
}

impl SchematicShelfDragPayload {
    /// What the drop puts on the sheet.
    pub(crate) fn part_placed(&self) -> &Self {
        match self {
            Self::FolderPart { part, .. } => part,
            other => other,
        }
    }

    /// Build a directly placeable primitive payload.
    ///
    /// Interface ports are intentionally excluded: a pin has a name, and only
    /// Create pins can supply one before the drop lands.
    pub fn primitive(kind: ComponentType) -> Option<Self> {
        (!matches!(kind, ComponentType::Port | ComponentType::CellInstance))
            .then_some(Self::Primitive(kind))
    }

    pub(crate) fn library_cell(binding: LibraryCellInstance) -> Self {
        Self::LibraryCell(Box::new(binding))
    }

    /// Carry one armed stimulus definition to the canvas.
    pub(crate) fn stimulus(placement: PendingStimulusPlacement) -> Self {
        Self::Stimulus(Box::new(placement))
    }

    /// Carry a library part's placement: its card on a native device, or
    /// its cell instance.
    pub(crate) fn part(placement: &PartPlacement) -> Self {
        match placement {
            PartPlacement::NativeDevice {
                component_type,
                variant,
                model,
                library,
            } => Self::NativeDevice {
                kind: *component_type,
                variant: variant.clone(),
                model: model.clone(),
                library: library.clone(),
            },
            PartPlacement::CellInstance(binding) => Self::LibraryCell(binding.clone()),
        }
    }

    /// The part the drag ghost draws; a supply rail draws none.
    pub(crate) fn component_type(&self) -> Option<ComponentType> {
        match self {
            Self::FolderPart { part, .. } => part.component_type(),
            Self::Primitive(kind) | Self::NativeDevice { kind, .. } => Some(*kind),
            Self::LibraryCell(_) => Some(ComponentType::CellInstance),
            Self::Stimulus(placement) => Some(placement.component_type),
            Self::Supply { .. } => None,
        }
    }

    pub(crate) fn binding(&self) -> Option<&LibraryCellInstance> {
        match self {
            Self::FolderPart { part, .. } => part.binding(),
            Self::LibraryCell(binding) => Some(binding),
            Self::Primitive(_)
            | Self::Stimulus(_)
            | Self::NativeDevice { .. }
            | Self::Supply { .. } => None,
        }
    }

    fn placement_label(&self) -> String {
        match self {
            Self::FolderPart { part, .. } => part.placement_label(),
            Self::Primitive(kind) => rspice_schematic_editor::primitive_name(*kind).to_owned(),
            Self::LibraryCell(binding) => binding.part_name().map_or_else(
                || format!("{}/{}", binding.library, binding.cell),
                str::to_owned,
            ),
            Self::Stimulus(placement) => placement.definition().to_owned(),
            // The row's own name, and the card when it carries one: "Zener
            // Diode", "Diode 1N4148".
            Self::NativeDevice {
                kind,
                variant,
                model,
                ..
            } => {
                let name = rspice_design::schematic::component_palette::part_kind_name(
                    *kind,
                    variant.as_deref(),
                );
                match model.trim() {
                    "" => name.into_owned(),
                    model => format!("{name} {model}"),
                }
            }
            Self::Supply { name, .. } => (*name).to_owned(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ShelfDropOutcome {
    Placed,
    ReadOnly,
    RequiresConfiguration,
    /// The drop placed nothing and a notice says why.
    Refused,
}

pub(super) fn can_accept_shelf_drop(
    state: &CanvasFacts<'_>,
    payload: &SchematicShelfDragPayload,
) -> bool {
    !state.model.schematic.session.read_only
        && !state.active_view_read_only()
        && !matches!(
            payload,
            SchematicShelfDragPayload::Primitive(ComponentType::Port | ComponentType::CellInstance)
        )
}

/// Commit one shelf payload at an already grid-snapped point.
///
/// This is a single undo transaction and does not replace the user's current
/// non-placement tool. If a click-to-arm placement tool was already active,
/// the one-shot shelf drop retires it exactly as the mockup does.
pub(super) fn commit_shelf_drop(
    state: &mut CanvasParts<'_>,
    payload: &SchematicShelfDragPayload,
    grid_pos: Point,
) -> ShelfDropOutcome {
    if state.deny_on_read_only_drawing() {
        return ShelfDropOutcome::ReadOnly;
    }
    if matches!(
        payload,
        SchematicShelfDragPayload::Primitive(ComponentType::Port | ComponentType::CellInstance)
    ) {
        return ShelfDropOutcome::RequiresConfiguration;
    }
    // A library folder's part is placed from the copy the project takes of
    // its file, which the status line says beside where the part landed.
    if let SchematicShelfDragPayload::FolderPart { key, .. } = payload {
        return match crate::workbench::design::navigator::shelf::copy_into_project(state.model, key)
        {
            Ok((placement, receipt)) => {
                let copy = SchematicShelfDragPayload::part(&placement);
                let outcome = commit_shelf_drop(state, &copy, grid_pos);
                if outcome == ShelfDropOutcome::Placed {
                    state.prompt(format!("{receipt} {}", placed(&copy, grid_pos)));
                }
                outcome
            }
            Err(refusal) => {
                state.prompt_warning(refusal);
                ShelfDropOutcome::Refused
            }
        };
    }
    // A rail's name answers to the drawing's naming rule, as a typed one does.
    if let SchematicShelfDragPayload::Supply { name, .. } = payload {
        let policy = state.model.schematic.document().document_policy.net_naming;
        if let Err(reason) = NetLabel::validate_name(name, policy) {
            state.prompt_warning(format!("{name}: net name: {reason}."));
            return ShelfDropOutcome::Refused;
        }
    }

    let label = payload.placement_label();
    // A drop is a placement: a pin that lands inside a wire is connected
    // there exactly as a click with the armed tool connects it, so a part
    // dropped across a wire sits in series instead of shorting both pins.
    let symbols = state.model.schematic_symbol_context();
    let workspace = &state.model.workspace;
    let changed = match payload {
        SchematicShelfDragPayload::Primitive(kind) => state.model.schematic.with_undo(
            format!("drop {}", rspice_schematic_editor::primitive_name(*kind)),
            |schematic| {
                let at = super::interaction::held_place(schematic, *kind, grid_pos);
                let id = schematic.add_component(*kind, at);
                connect_pins_inside_wires(workspace, schematic, id, &symbols);
            },
        ),
        SchematicShelfDragPayload::LibraryCell(binding) => {
            let binding = (**binding).clone();
            state
                .model
                .schematic
                .with_undo("drop library cell", |schematic| {
                    let id = schematic.add_library_cell_component(grid_pos, binding);
                    connect_pins_inside_wires(workspace, schematic, id, &symbols);
                })
        }
        SchematicShelfDragPayload::Stimulus(placement) => {
            let placement = (**placement).clone();
            state.model.schematic.with_undo(
                format!("drop {}", placement.definition()),
                |schematic| {
                    let id = schematic.add_stimulus_component(&placement, grid_pos);
                    connect_pins_inside_wires(workspace, schematic, id, &symbols);
                },
            )
        }
        SchematicShelfDragPayload::NativeDevice {
            kind,
            variant,
            model,
            library,
        } => state
            .model
            .schematic
            .with_undo(format!("drop {label}"), |schematic| {
                let id = schematic.add_component_with_model(
                    *kind,
                    grid_pos,
                    ComponentModelOverride {
                        model,
                        symbol_variant: variant.as_deref(),
                        library: library.as_deref(),
                    },
                );
                connect_pins_inside_wires(workspace, schematic, id, &symbols);
            }),
        // A rail lands as the Label tool places it: on the pin or wire
        // under it, reading away from it.
        SchematicShelfDragPayload::Supply { name, kind } => {
            let hidden = super::sheet_visibility::off_active_sheet(workspace);
            state
                .model
                .schematic
                .with_undo("place net label", |schematic| {
                    let id = schematic.add_net_label_with_kind(grid_pos, (*name).to_owned(), *kind);
                    schematic.turn_net_labels_to_attachment(&[id], &hidden, |part| {
                        symbols.resolved_symbol(part)
                    });
                })
        }
        // Placed above, as the project's copy.
        SchematicShelfDragPayload::FolderPart { .. } => false,
    };
    if !changed {
        return ShelfDropOutcome::ReadOnly;
    }
    state.model.schematic.session.editor.selection.clear();

    if state.model.schematic.session.editor.tool.is_place_tool() {
        state.model.schematic.cancel_tool();
        state.model.schematic.session.editor.pending_library_cell = None;
    }
    state.prompt(placed(payload, grid_pos));
    ShelfDropOutcome::Placed
}

/// What the status line says once `payload` is placed at `at`.
fn placed(payload: &SchematicShelfDragPayload, at: Point) -> String {
    let label = payload.placement_label();
    format!("Placed {label} at ({}, {}).", at.x, at.y)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PlacementTransform {
    RotateClockwise,
    RotateCounterClockwise,
    ToggleHorizontalMirror,
    ToggleVerticalMirror,
}

fn consume_placement_transform(input: &mut InputState) -> Option<PlacementTransform> {
    if input.consume_key(Modifiers::NONE, Key::R) {
        Some(PlacementTransform::RotateClockwise)
    } else if input.consume_key(Modifiers::NONE, Key::M) {
        Some(PlacementTransform::ToggleHorizontalMirror)
    } else {
        None
    }
}

/// Let a part just picked up off the shelf stand as a new one does. R and M
/// turn it from there while it is carried.
pub(super) fn start_shelf_drag(ctx: &egui::Context, state: &mut CanvasParts<'_>) {
    let id = egui::Id::new("schematic.shelf-drag.carried");
    let carried = egui::DragAndDrop::payload::<SchematicShelfDragPayload>(ctx);
    let new = ctx.data_mut(|data| {
        let known = data.get_temp_mut_or_default::<Option<Arc<SchematicShelfDragPayload>>>(id);
        let same = match (&*known, &carried) {
            (Some(known), Some(carried)) => Arc::ptr_eq(known, carried),
            (known, carried) => known.is_none() && carried.is_none(),
        };
        known.clone_from(&carried);
        !same
    });
    if let Some(payload) = carried.filter(|_| new) {
        let editor = &mut state.model.schematic.session.editor;
        editor.stand_as_new(payload.component_type());
    }
}

/// Turn or flip the part on the pointer, as the same command turns a placed
/// one.
fn apply_placement_transform(
    schematic: &mut crate::state::SchematicState,
    transform: PlacementTransform,
) {
    let editor = &mut schematic.session.editor;
    let stands = selection_transform(transform)
        .turned(Orientation {
            rotation: editor.preview_rotation,
            mirror_h: editor.preview_mirror_h,
            mirror_v: false,
        })
        .without_mirror_v();
    editor.preview_rotation = stands.rotation;
    editor.preview_mirror_h = stands.mirror_h;
}

/// Whether something floats under the pointer for R and M to turn: a
/// floating paste or duplicate, a selection Move is carrying, or the
/// placement ghost.
pub(super) fn something_floats(state: &CanvasFacts<'_>) -> bool {
    super::selection_transform::something_floats(state.design, &state.model.schematic)
}

/// Turn what floats under the pointer. R and M take this path, and so do
/// Rotate and Mirror on the touch strip and the canvas menu while something
/// floats, since a tablet has no R or M key. Returns whether anything did.
pub(super) fn turn_what_floats(state: &mut CanvasParts<'_>, transform: PlacementTransform) -> bool {
    if state.design.floating_paste.is_some() {
        crate::workbench::app::turn_floating_paste(
            &mut state.design.floating_paste,
            selection_transform(transform),
        )
    } else if state.design.move_selection.armed {
        turn_the_move(state, transform);
        true
    } else if state.model.schematic.session.editor.tool.carries_a_part() {
        apply_placement_transform(&mut state.model.schematic, transform);
        true
    } else {
        false
    }
}

const fn selection_transform(transform: PlacementTransform) -> SelectionTransform {
    match transform {
        PlacementTransform::RotateClockwise => SelectionTransform::RotateClockwise,
        PlacementTransform::RotateCounterClockwise => SelectionTransform::RotateCounterClockwise,
        PlacementTransform::ToggleHorizontalMirror => SelectionTransform::MirrorHorizontal,
        PlacementTransform::ToggleVerticalMirror => SelectionTransform::MirrorVertical,
    }
}

/// Consume an R/M transform before the application-wide shortcut resolver.
///
/// Shortcut resolution runs before the schematic canvas is rendered. Without
/// this boundary, the global `R` placement shortcut can replace an active
/// ghost with a resistor before the canvas gets a chance to rotate it.
pub fn handle_pre_render_placement_transform(
    ctx: &egui::Context,
    state: &mut CanvasParts<'_>,
    canvas_has_focus: bool,
) -> bool {
    if crate::schematic::symbol_editor::interaction::symbol_keys_before_shortcuts(
        ctx,
        state,
        canvas_has_focus,
    ) {
        return true;
    }
    if canvas_has_focus
        && let Some(typed) = armed_transform_typed_distance(state)
        && ctx.input_mut(|input| {
            rspice_schematic_editor::view::transform_input::capture_typed_distance(input, typed)
        })
    {
        ctx.request_repaint();
        return true;
    }
    let pointer_over_canvas = rspice_schematic_editor::view::canvas::contains_pointer(ctx);
    // A floating paste, or the selection Move carries, turns about its own
    // middle and keeps floating. Neither is on the sheet until it lands, and
    // a turn of what Move carries lands with the move.
    let carried = state.design.floating_paste.is_some() || state.design.move_selection.armed;
    if carried && (canvas_has_focus || pointer_over_canvas) {
        let Some(transform) = ctx.input_mut(consume_placement_transform) else {
            return false;
        };
        turn_what_floats(state, transform);
        ctx.request_repaint();
        return true;
    }
    let click_placement_active = state.model.schematic.session.editor.tool.carries_a_part()
        && (canvas_has_focus || pointer_over_canvas);
    let shelf_drag_over_canvas = super::shelf_drag_over_schematic_canvas(ctx);
    if !click_placement_active && !shelf_drag_over_canvas {
        return false;
    }
    let Some(transform) = ctx.input_mut(consume_placement_transform) else {
        return false;
    };
    apply_placement_transform(&mut state.model.schematic, transform);
    ctx.request_repaint();
    true
}

/// The typed distance of the transform armed on the canvas: Move, Stretch,
/// or Create array placing copies at a pitch. A radial array is placed by
/// its centre, a point the pointer gives, so it takes no typed distance.
fn armed_transform_typed_distance<'a>(state: &'a mut CanvasParts<'_>) -> Option<&'a mut String> {
    if state.schematic_edit_read_only() {
        return None;
    }
    let design = &mut *state.design;
    match state.model.schematic.session.editor.tool {
        crate::state::Tool::MoveSelection if design.move_selection.armed => {
            Some(&mut design.move_selection.canvas.typed)
        }
        crate::state::Tool::StretchSelection if design.stretch_selection.armed => {
            Some(&mut design.stretch_selection.canvas.gesture.typed)
        }
        crate::state::Tool::ArraySelection
            if design.array_selection.armed
                && design.array_selection.kind
                    != crate::state::SchematicArrayKind::RadialDocumentation =>
        {
            Some(&mut design.array_selection.canvas.typed)
        }
        _ => None,
    }
}

/// While Move carries the selection, a turn floats with it about its own
/// middle and the move carries on from where the pointer is. The sheet is
/// not touched: the turn lands with the move as one undo step, and Esc
/// drops it with the move.
fn turn_the_move(state: &mut CanvasParts<'_>, transform: PlacementTransform) {
    state
        .design
        .move_selection
        .turns
        .push(selection_transform(transform));
}

/// Handle the mockup's direct R/M placement gestures.
///
/// A click-armed placement owns these keys while the canvas is focused or the
/// pointer is over it. An active shelf drag owns them while it is over the
/// canvas, even though the drag source necessarily owns pointer focus.
pub(super) fn handle_placement_transform_keys(
    response: &Response,
    state: &mut CanvasParts<'_>,
    shelf_drag_over_canvas: bool,
) -> bool {
    let click_placement_active = state.model.schematic.session.editor.tool.carries_a_part()
        && (response.has_focus() || response.contains_pointer());
    if (!click_placement_active && !shelf_drag_over_canvas)
        || state.application_modal_open()
        || Popup::is_any_open(&response.ctx)
    {
        return false;
    }

    let transform = response.ctx.input_mut(consume_placement_transform);
    let Some(transform) = transform else {
        return false;
    };
    apply_placement_transform(&mut state.model.schematic, transform);
    response.ctx.request_repaint();
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Component, Rotation, SchematicState, Tool, Wire};
    use crate::workbench::design::test_host::{DesignTestHost, canvas_parts};
    use egui::{Context, Event, Id, RawInput, Rect, Sense, pos2, vec2};
    use rspice_design::connectivity::extract_with_hierarchy;
    use rspice_ui_kit::raster::HeadlessContext as _;

    fn placement_key_input(key: Key, modifiers: Modifiers) -> RawInput {
        RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(640.0, 480.0))),
            events: vec![Event::Key {
                key,
                physical_key: Some(key),
                pressed: true,
                repeat: false,
                modifiers,
            }],
            ..RawInput::default()
        }
    }

    fn run_transform_frame(
        ctx: &Context,
        input: RawInput,
        state: &mut DesignTestHost,
        shelf_drag_over_canvas: bool,
    ) -> (bool, bool) {
        let mut outcome = (false, false);
        let _ = ctx.run_headless(input, |root| {
            egui::CentralPanel::default().show(root, |ui| {
                // accessibility-pointer-shim: test-only placement canvas harness.
                let response =
                    ui.interact(ui.max_rect(), Id::new("placement-canvas"), Sense::click());
                response.request_focus();
                let handled = handle_placement_transform_keys(
                    &response,
                    &mut canvas_parts(state),
                    shelf_drag_over_canvas,
                );
                let m_still_available = ui
                    .ctx()
                    .input_mut(|input| input.consume_key(Modifiers::NONE, Key::M));
                outcome = (handled, m_still_available);
            });
        });
        outcome
    }

    /// R and M pressed while the Junction tool is armed are not banked: the
    /// part armed next starts unturned and lands as drawn. Rotate asked for
    /// by its command with the Junction tool armed turns the selected part,
    /// since a junction has nothing on the cursor to turn.
    #[test]
    fn a_tool_with_nothing_on_the_cursor_leaves_the_turn_to_the_selection() {
        let ctx = Context::default();
        let mut state = DesignTestHost::default();
        state.model.schematic.arm_tool(Tool::Junction);
        for key in [Key::R, Key::M] {
            run_transform_frame(
                &ctx,
                placement_key_input(key, Modifiers::NONE),
                &mut state,
                false,
            );
        }
        state
            .model
            .schematic
            .arm_tool(Tool::Place(ComponentType::Resistor));
        crate::schematic::view::interaction::place_component(
            &mut canvas_parts(&mut state),
            ComponentType::Resistor,
            Point::new(40, 40),
        );
        let placed = state.model.schematic.document().components[0].clone();
        assert_eq!(
            (placed.rotation, placed.mirror_h),
            (Rotation::R0, false),
            "the part armed after the Junction tool lands unturned"
        );

        state.model.schematic.arm_tool(Tool::Junction);
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_only_component(placed.id);
        crate::schematic::view::selection_transform::turn_what_floats_or_selection(
            &mut canvas_parts(&mut state),
            crate::schematic::view::selection_transform::SelectionTransform::RotateClockwise,
        );
        let turned = &state.model.schematic.document().components[0];
        assert_ne!(
            turned.rotation,
            Rotation::R0,
            "Rotate turns the selected part"
        );
        assert_eq!(
            state.model.schematic.session.editor.preview_rotation,
            Rotation::R0,
            "and banks nothing for the next part"
        );
    }

    #[test]
    fn typed_payload_excludes_ports_that_require_a_configuration_transaction() {
        assert_eq!(
            SchematicShelfDragPayload::primitive(ComponentType::Resistor),
            Some(SchematicShelfDragPayload::Primitive(
                ComponentType::Resistor
            ))
        );
        assert_eq!(
            SchematicShelfDragPayload::primitive(ComponentType::Port),
            None
        );
        assert_eq!(
            SchematicShelfDragPayload::primitive(ComponentType::CellInstance),
            None
        );
    }

    #[test]
    fn primitive_drop_commits_rotation_and_mirror_as_one_undoable_placement() {
        let mut state = DesignTestHost::default();
        state.model.schematic.session.editor.preview_rotation = Rotation::R90;
        state.model.schematic.session.editor.preview_mirror_h = true;
        state.model.schematic.session.editor.tool = Tool::Place(ComponentType::Capacitor);
        state.model.schematic.session.editor.pending_library_cell = Some(
            rspice_schematic_editor::session::placement::PendingLibraryCellPlacement::new(
                LibraryCellInstance::new("work", "stale", "schematic"),
                crate::workbench::app::schematic_editor_request_source(&state),
            ),
        );
        let payload =
            SchematicShelfDragPayload::primitive(ComponentType::Resistor).expect("placeable");

        assert_eq!(
            commit_shelf_drop(&mut canvas_parts(&mut state), &payload, Point::new(30, 40)),
            ShelfDropOutcome::Placed
        );

        assert_eq!(state.model.schematic.document().components.len(), 1);
        let placed = &state.model.schematic.document().components[0];
        assert_eq!(placed.kind, ComponentType::Resistor);
        assert_eq!(placed.pos, Point::new(30, 40));
        assert_eq!(placed.rotation, Rotation::R90);
        assert!(placed.mirror_h);
        assert_eq!(state.model.schematic.session.editor.tool, Tool::Select);
        assert!(
            state
                .model
                .schematic
                .session
                .editor
                .pending_library_cell
                .is_none()
        );
        assert!(state.model.schematic.can_undo());
        state.model.schematic.undo();
        assert!(state.model.schematic.document().components.is_empty());
    }

    /// A resistor dropped across a wire is inserted into it: the wire splits
    /// at each pin, the piece under the body goes, and the two pins sit on
    /// two nets, as they do when the armed tool places the part by click.
    #[test]
    fn a_resistor_dropped_across_a_wire_sits_in_series_with_it() {
        let mut state = DesignTestHost::default();
        let pins = Component::new(0, ComponentType::Resistor, Point::origin()).terminal_positions();
        let (first, second) = (pins[0].1, pins[1].1);
        // A wire along the line through both pins, running on past each.
        let (start, end) = if first.y == second.y {
            (
                Point::new(first.x.min(second.x) - 100, first.y),
                Point::new(first.x.max(second.x) + 100, first.y),
            )
        } else {
            assert_eq!(first.x, second.x, "the pins share a row or a column");
            (
                Point::new(first.x, first.y.min(second.y) - 100),
                Point::new(first.x, first.y.max(second.y) + 100),
            )
        };
        state
            .model
            .schematic
            .document_mut_for_test()
            .wires
            .push(Wire::segment(1, start, end));
        state.model.schematic.init_undo_history();
        let payload =
            SchematicShelfDragPayload::primitive(ComponentType::Resistor).expect("placeable");

        assert_eq!(
            commit_shelf_drop(&mut canvas_parts(&mut state), &payload, Point::origin()),
            ShelfDropOutcome::Placed
        );

        let resistor = state.model.schematic.document().components[0].id;
        let connectivity = extract_with_hierarchy(&state.model.schematic, None);
        let nets: Vec<&str> = connectivity
            .terminals
            .iter()
            .filter(|terminal| terminal.component_id == resistor)
            .map(|terminal| {
                assert!(terminal.attached, "pin {} meets the wire", terminal.pin);
                terminal.net_name.as_str()
            })
            .collect();
        assert_eq!(nets.len(), 2);
        assert_ne!(nets[0], nets[1], "the resistor is not shorted by the wire");
        assert!(
            state
                .model
                .schematic
                .document()
                .wires
                .iter()
                .all(|wire| !wire.points.contains(&first) || !wire.points.contains(&second)),
            "no wire runs on under the body"
        );

        assert!(state.model.schematic.undo());
        assert!(state.model.schematic.document().components.is_empty());
        assert_eq!(
            state.model.schematic.document().wires.len(),
            1,
            "the drop and the split are one undo step"
        );
    }

    #[test]
    fn library_drop_uses_payload_binding_and_preserves_a_non_placement_tool() {
        let mut state = DesignTestHost::default();
        state.model.schematic.session.editor.tool = Tool::Wire;
        let binding = LibraryCellInstance::new("work", "ota", "schematic");
        let payload = SchematicShelfDragPayload::library_cell(binding.clone());

        assert_eq!(
            commit_shelf_drop(&mut canvas_parts(&mut state), &payload, Point::new(10, 20)),
            ShelfDropOutcome::Placed
        );

        assert_eq!(
            state.model.schematic.document().components[0]
                .library_cell
                .as_ref(),
            Some(&binding)
        );
        assert_eq!(state.model.schematic.session.editor.tool, Tool::Wire);
    }

    #[test]
    fn read_only_drop_is_a_no_op_and_preserves_the_active_tool() {
        let mut state = DesignTestHost::default();
        state.model.schematic.session.read_only = true;
        state.model.schematic.session.editor.tool = Tool::Place(ComponentType::Resistor);
        let payload =
            SchematicShelfDragPayload::primitive(ComponentType::Capacitor).expect("placeable");

        assert_eq!(
            commit_shelf_drop(&mut canvas_parts(&mut state), &payload, Point::origin()),
            ShelfDropOutcome::ReadOnly
        );
        assert!(state.model.schematic.document().components.is_empty());
        assert_eq!(
            state.model.schematic.session.editor.tool,
            Tool::Place(ComponentType::Resistor)
        );
        assert!(!state.model.schematic.can_undo());
    }

    #[test]
    fn placement_transforms_update_only_ephemeral_orientation_state() {
        let mut schematic = SchematicState::default();
        apply_placement_transform(&mut schematic, PlacementTransform::RotateClockwise);
        apply_placement_transform(&mut schematic, PlacementTransform::ToggleHorizontalMirror);

        // A part flips as it stands, so one turned a quarter to the right is
        // mirrored into one turned a quarter to the left.
        assert_eq!(schematic.session.editor.preview_rotation, Rotation::R270);
        assert!(schematic.session.editor.preview_mirror_h);
        assert!(schematic.document().components.is_empty());
        assert!(!schematic.session.is_dirty);
        assert!(!schematic.can_undo());
    }

    /// A variant row dropped on the sheet places its device with the
    /// row's own skin and card, as a click on the row and then the sheet
    /// does, and one undo takes it back.
    #[test]
    fn a_variant_row_dropped_on_the_sheet_places_its_skin_and_card() {
        let mut state = DesignTestHost::default();
        state.model.schematic.init_undo_history();
        let payload = SchematicShelfDragPayload::NativeDevice {
            kind: ComponentType::Diode,
            variant: Some("zener".to_owned()),
            model: ComponentType::Diode.default_value().to_owned(),
            library: None,
        };

        assert_eq!(
            commit_shelf_drop(&mut canvas_parts(&mut state), &payload, Point::new(40, 40)),
            ShelfDropOutcome::Placed
        );

        let placed = &state.model.schematic.document().components[0];
        assert_eq!(placed.kind, ComponentType::Diode);
        assert_eq!(placed.symbol_variant.as_deref(), Some("zener"));
        assert_eq!(placed.value, ComponentType::Diode.default_value());
        assert_eq!(placed.pos, Point::new(40, 40));
        assert_eq!(state.prompt_text(), Some("Placed Zener Diode at (40, 40)."));
        assert!(state.model.schematic.undo());
        assert!(state.model.schematic.document().components.is_empty());
    }

    /// A library part whose card a native device carries drops as that
    /// device with the card as its value, not as a generic instance, and
    /// names the file it was picked from where another defines the card too.
    #[test]
    fn a_library_parts_card_dropped_places_the_device_it_names() {
        let mut state = DesignTestHost::default();
        let payload = SchematicShelfDragPayload::part(&PartPlacement::NativeDevice {
            component_type: ComponentType::Diode,
            variant: None,
            model: "1N4148".to_owned(),
            library: Some("vendor diodes".to_owned()),
        });

        assert_eq!(
            commit_shelf_drop(&mut canvas_parts(&mut state), &payload, Point::new(20, 0)),
            ShelfDropOutcome::Placed
        );

        let placed = &state.model.schematic.document().components[0];
        assert_eq!(placed.kind, ComponentType::Diode);
        assert_eq!(placed.value, "1N4148");
        assert_eq!(
            rspice_design::parameters::parse_params_string(&placed.params)
                .get("model_library")
                .map(String::as_str),
            Some("vendor diodes")
        );
        assert!(placed.library_cell.is_none());
        assert!(placed.symbol_variant.is_none());
        assert_eq!(state.prompt_text(), Some("Placed Diode 1N4148 at (20, 0)."));
    }

    /// A rail dropped on a resistor's pin names the pin's net for the rail,
    /// as the armed rail does when the pin is clicked; one undo takes the
    /// label back.
    #[test]
    fn a_rail_dropped_on_a_pin_names_the_pins_net() {
        let mut state = DesignTestHost::default();
        state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .push(
                Component::new(1, ComponentType::Resistor, Point::origin())
                    .with_name_value("R1", "1k"),
            );
        state.model.schematic.init_undo_history();
        let pin = state.model.schematic.document().components[0].terminal_positions()[0].1;
        let payload = SchematicShelfDragPayload::Supply {
            name: "VDD",
            kind: NetLabelKind::supply(rspice_design::schematic::net_label::SupplyGlyph::Bar),
        };

        assert_eq!(
            commit_shelf_drop(&mut canvas_parts(&mut state), &payload, pin),
            ShelfDropOutcome::Placed
        );

        let connectivity = extract_with_hierarchy(&state.model.schematic, None);
        let nets = connectivity
            .terminals
            .iter()
            .filter(|terminal| terminal.component_id == 1)
            .map(|terminal| terminal.net_name.as_str())
            .collect::<Vec<_>>();
        assert!(nets.contains(&"VDD"), "the pin's net is the rail: {nets:?}");
        assert!(state.model.schematic.undo());
        assert!(state.model.schematic.document().net_labels.is_empty());
    }

    #[test]
    fn focused_click_placement_consumes_direct_r_and_m_canvas_gestures() {
        let ctx = Context::default();
        let mut state = DesignTestHost::default();
        state.model.schematic.session.editor.tool = Tool::Place(ComponentType::Resistor);

        let (handled, _) = run_transform_frame(
            &ctx,
            placement_key_input(Key::R, Modifiers::NONE),
            &mut state,
            false,
        );
        assert!(handled);
        assert_eq!(
            state.model.schematic.session.editor.preview_rotation,
            Rotation::R90
        );

        let (handled, m_still_available) = run_transform_frame(
            &ctx,
            placement_key_input(Key::M, Modifiers::NONE),
            &mut state,
            false,
        );
        assert!(handled);
        assert!(!m_still_available);
        assert!(state.model.schematic.session.editor.preview_mirror_h);
    }

    /// Turned any way and mirrored or not, the part on the pointer turns and
    /// flips on the sheet as the command says, and as a placed one does.
    #[test]
    fn a_turned_part_on_the_pointer_flips_as_the_sheet_does() {
        let mut state = DesignTestHost::default();
        let origin = Point::new(0, 0);
        let held = |editor: &rspice_schematic_editor::session::EditorSession| {
            Component::new(0, ComponentType::Pmos, origin)
                .with_rotation(editor.preview_rotation)
                .with_mirror_h(editor.preview_mirror_h)
        };
        for rotation in [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270] {
            for mirrored in [false, true] {
                for transform in [
                    PlacementTransform::RotateClockwise,
                    PlacementTransform::RotateCounterClockwise,
                    PlacementTransform::ToggleHorizontalMirror,
                    PlacementTransform::ToggleVerticalMirror,
                ] {
                    let editor = &mut state.model.schematic.session.editor;
                    editor.preview_rotation = rotation;
                    editor.preview_mirror_h = mirrored;
                    let turn = selection_transform(transform);
                    let wanted = held(editor)
                        .terminal_positions()
                        .into_iter()
                        .map(|(pin, at)| (pin, turn.apply(at, origin)))
                        .collect::<Vec<_>>();
                    apply_placement_transform(&mut state.model.schematic, transform);
                    assert_eq!(
                        held(&state.model.schematic.session.editor).terminal_positions(),
                        wanted,
                        "{transform:?} of {rotation:?}, mirrored {mirrored}"
                    );
                }
            }
        }
    }

    /// Each part picked up off the shelf starts as a new one stands, a PMOS
    /// with its source at the top, and keeps the turns it is given.
    #[test]
    fn a_part_dragged_off_the_shelf_starts_as_a_new_one_stands() {
        let ctx = Context::default();
        let mut state = DesignTestHost::default();
        let mut stands = |payload: Option<ComponentType>, turn: bool| {
            if let Some(kind) = payload {
                let payload = SchematicShelfDragPayload::primitive(kind).expect("a part");
                egui::DragAndDrop::set_payload(&ctx, payload);
            }
            start_shelf_drag(&ctx, &mut canvas_parts(&mut state));
            if turn {
                let turn = PlacementTransform::RotateClockwise;
                apply_placement_transform(&mut state.model.schematic, turn);
            }
            let editor = &state.model.schematic.session.editor;
            (editor.preview_rotation, editor.preview_mirror_h)
        };

        assert_eq!(
            stands(Some(ComponentType::Pmos), false),
            (Rotation::R180, true)
        );
        assert_eq!(stands(None, true), (Rotation::R270, true));
        assert_eq!(
            stands(None, false),
            (Rotation::R270, true),
            "the turn stays"
        );
        assert_eq!(
            stands(Some(ComponentType::Nmos), false),
            (Rotation::R0, false)
        );
    }

    #[test]
    fn shelf_drag_owns_transform_keys_without_canvas_pointer_focus() {
        let ctx = Context::default();
        let mut state = DesignTestHost::default();
        state.model.schematic.session.editor.tool = Tool::Select;

        let (handled, _) = run_transform_frame(
            &ctx,
            placement_key_input(Key::M, Modifiers::NONE),
            &mut state,
            true,
        );

        assert!(handled);
        assert!(state.model.schematic.session.editor.preview_mirror_h);
        assert_eq!(state.model.schematic.session.editor.tool, Tool::Select);
    }

    #[test]
    fn pre_render_transform_wins_before_the_global_r_shortcut() {
        let ctx = Context::default();
        let mut state = DesignTestHost::default();
        state.model.schematic.session.editor.tool = Tool::Place(ComponentType::Capacitor);

        let mut handled = false;
        let _ = ctx.run_headless(placement_key_input(Key::R, Modifiers::NONE), |ctx| {
            handled =
                handle_pre_render_placement_transform(ctx, &mut canvas_parts(&mut state), true);
        });

        assert!(handled);
        assert_eq!(
            state.model.schematic.session.editor.tool,
            Tool::Place(ComponentType::Capacitor)
        );
        assert_eq!(
            state.model.schematic.session.editor.preview_rotation,
            Rotation::R90
        );
        assert!(!ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::R)));
    }
}
