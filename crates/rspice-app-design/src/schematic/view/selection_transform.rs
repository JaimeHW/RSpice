//! Turn or flip the selection on the active sheet.
//!
//! The Rotate and Mirror commands and the canvas context menu share this one
//! route, so the pivot, the sheet scope and the undo step cannot differ by
//! how the edit was asked for. While something floats under the pointer the
//! commands turn that instead, as R and M do, and the turns the Move tool
//! carries land about the same pivot, inside the Move's own undo step.

use super::parts::CanvasParts;
use super::sheet_visibility::{follow_net_labels_on_active_sheet, with_active_wire_topology_in};
use super::shelf_drag::PlacementTransform;
use super::{Model, SchematicSymbolContext, WorkbenchSession, sync_active_schematic};
use crate::state::{ActiveSheetTopology, Component, Point, SchematicState};
use crate::workbench::slots::DesignState;
pub use rspice_design::schematic::component_edit::SelectionTransform;
use rspice_design::schematic::component_edit::SelectionTurn;
use rspice_design::schematic::kept_nets::NetChange;

/// The middle of `bounds`, snapped to the nearest point of a `grid` pitch.
fn snapped_middle((min_x, min_y, max_x, max_y): (i32, i32, i32, i32), grid: i32) -> Point {
    let snap = |value: f64| {
        let grid = f64::from(grid.max(1));
        ((value / grid).round() * grid) as i32
    };
    Point::new(
        snap((f64::from(min_x) + f64::from(max_x)) / 2.0),
        snap((f64::from(min_y) + f64::from(max_y)) / 2.0),
    )
}

/// The point a turn of the selection is made about, or `None` when nothing
/// is selected: a part's own place where it alone is selected, and otherwise
/// the grid-snapped middle of what is selected.
fn selection_pivot(
    schematic: &SchematicState,
    symbol_context: &SchematicSymbolContext,
) -> Option<Point> {
    let selection = &schematic.session.editor.selection;
    let document = schematic.document();
    if let Some(id) = selection.single_component()
        && let Some(part) = document.components.iter().find(|part| part.id == id)
    {
        return Some(part.pos);
    }
    let bounds = symbol_context.turned_bounds(document, selection)?;
    Some(snapped_middle(bounds, document.grid_size))
}

/// Make `turns` of the selection about its middle and move it by `travel`,
/// within the undo step and sheet scope the caller holds. The Move tool lands
/// the turns it carries through this, so they are part of the Move and a pin
/// is never joined to what it passed on the way.
pub(crate) fn turn_selection_in_scope(
    schematic: &mut SchematicState,
    scope: &ActiveSheetTopology,
    symbol_context: &SchematicSymbolContext,
    turns: &[SelectionTransform],
    travel: Point,
) -> Result<bool, NetChange> {
    let Some(pivot) = selection_pivot(schematic, symbol_context) else {
        return Ok(false);
    };
    schematic.transform_selection(
        SelectionTurn {
            turns,
            pivot,
            travel,
        },
        |component| symbol_context.terminal_points(component),
        scope,
    )
}

/// Turn or flip everything selected on the active sheet as one body about
/// its pivot, in one undo step. Turns made one after another are laid as one
/// turn of the drawing before the first. Returns whether anything moved.
pub fn transform_selection_on_active_sheet(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    symbol_context: &SchematicSymbolContext,
    transform: SelectionTransform,
) -> bool {
    if model.schematic_edit_read_only() {
        return false;
    }
    model.retain_selection_on_active_sheet();
    let row_pivot = model.schematic.turn_row_pivot();
    let Some(pivot) = row_pivot.or_else(|| selection_pivot(&model.schematic, symbol_context))
    else {
        return false;
    };
    // The undo step opens with every sheet present; the other sheets step
    // out of reach only while the wires are rerouted and tidied.
    model.schematic.begin_operation(transform.description());
    let turns = model.schematic.begin_turn(transform, pivot);
    if !turns.is_empty() {
        let turned = with_active_wire_topology_in(
            &model.workspace,
            &mut model.schematic,
            |schematic, scope| {
                let turn = SelectionTurn {
                    turns: &turns,
                    pivot,
                    travel: Point::origin(),
                };
                let pins = |component: &Component| symbol_context.terminal_points(component);
                schematic.transform_selection(turn, pins, scope)
            },
        );
        if let Err(change) = turned {
            model.schematic.cancel_operation();
            wb.prompt_warning(model.net_change_refusal(symbol_context, change));
            return false;
        }
        follow_net_labels_on_active_sheet(model, symbol_context);
    }
    let recorded = model.schematic.end_operation();
    if recorded {
        sync_active_schematic(model, wb);
        model.schematic.end_turn(turns);
    }
    recorded
}

/// Whether something floats under the pointer for a turn to act on: a
/// floating paste or duplicate, the selection Move carries, or the part an
/// armed placement tool holds.
pub fn something_floats(design: &DesignState, schematic: &SchematicState) -> bool {
    design.floating_paste.is_some()
        || design.move_selection.armed
        || schematic.session.editor.tool.carries_a_part()
}

/// The Rotate and Mirror commands: turn what floats under the pointer as R
/// and M turn it, else the selection on the active sheet in one undo step.
/// The toolbar, the menus, the palette and the chords all dispatch these
/// commands, so a part on the cursor and what Move carries turn however the
/// turn is asked for.
pub fn turn_what_floats_or_selection(state: &mut CanvasParts<'_>, transform: SelectionTransform) {
    if !super::shelf_drag::turn_what_floats(state, placement_transform(transform)) {
        let symbols = state.model.schematic_symbol_context();
        transform_selection_on_active_sheet(state.model, state.workbench, &symbols, transform);
    }
}

const fn placement_transform(transform: SelectionTransform) -> PlacementTransform {
    match transform {
        SelectionTransform::RotateClockwise => PlacementTransform::RotateClockwise,
        SelectionTransform::RotateCounterClockwise => PlacementTransform::RotateCounterClockwise,
        SelectionTransform::MirrorHorizontal => PlacementTransform::ToggleHorizontalMirror,
        SelectionTransform::MirrorVertical => PlacementTransform::ToggleVerticalMirror,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::design::test_host::DesignTestHost;

    #[test]
    fn the_pivot_is_the_middle_of_the_bounds_on_the_grid() {
        assert_eq!(snapped_middle((0, 0, 30, 20), 10), Point::new(20, 10));
        assert_eq!(snapped_middle((-40, -10, 0, 10), 10), Point::new(-20, 0));
    }

    /// A resistor with a wire on each pin, or an op-amp with one on each of
    /// its three, the wires leaving the part and then turning off.
    fn wired_part(kind: crate::state::ComponentType) -> DesignTestHost {
        use crate::state::Wire;

        let mut state = DesignTestHost::default();
        let part = Component::new(1, kind, Point::new(200, 200));
        let symbols = super::super::schematic_symbol_context(&state);
        let pins = symbols.terminal_points(&part);
        let document = state.model.schematic.document_mut_for_test();
        for (id, pin) in (2..).zip(pins) {
            let away = if pin.x < part.pos.x { -60 } else { 60 };
            let down = if pin.y < part.pos.y { -80 } else { 80 };
            let corner = Point::new(pin.x + away, pin.y);
            let end = Point::new(corner.x, corner.y + down);
            document.wires.push(Wire::new(id, vec![end, corner, pin]));
        }
        document.components.push(part);
        state.model.schematic.init_undo_history();
        let editor = &mut state.model.schematic.session.editor;
        editor.selection.select_component(1);
        state
    }

    fn turn(state: &mut DesignTestHost, transform: SelectionTransform) -> bool {
        let symbols = super::super::schematic_symbol_context(state);
        transform_selection_on_active_sheet(
            &mut state.model,
            &mut state.workbench,
            &symbols,
            transform,
        )
    }

    fn corners(state: &DesignTestHost) -> usize {
        let wires = &state.model.schematic.document().wires;
        wires.iter().map(|wire| wire.points.len()).sum()
    }

    /// R pressed again and again: the wires are laid as one turn lays them,
    /// not wound round the part, and the fourth gives back the drawing. Each
    /// press is a step of its own to undo.
    #[test]
    fn quarter_turns_one_after_another_do_not_wind_the_wires_round_the_part() {
        use crate::state::ComponentType::{OpAmp, Resistor};
        use SelectionTransform::RotateClockwise;

        for kind in [Resistor, OpAmp] {
            let mut state = wired_part(kind);
            let before = state.model.schematic.document().clone();
            let mut half_turned = wired_part(kind);
            let symbols = super::super::schematic_symbol_context(&half_turned);
            let model = &mut half_turned.model;
            let turned = with_active_wire_topology_in(
                &model.workspace,
                &mut model.schematic,
                |schematic, scope| {
                    let half = [RotateClockwise; 2];
                    turn_selection_in_scope(schematic, scope, &symbols, &half, Point::origin())
                },
            );
            assert_eq!(turned, Ok(true));

            assert!(turn(&mut state, RotateClockwise));
            let quarter = state.model.schematic.document().clone();
            assert!(turn(&mut state, RotateClockwise));
            assert!(corners(&state) <= corners(&half_turned), "{kind:?}");

            assert!(state.model.schematic.undo());
            assert_eq!(state.model.schematic.document().wires, quarter.wires);
            for _ in 0..3 {
                assert!(turn(&mut state, RotateClockwise));
            }
            let after = state.model.schematic.document();
            assert_eq!(after.components, before.components, "{kind:?}");
            assert_eq!(after.wires, before.wires, "{kind:?}");

            assert!(turn(&mut state, RotateClockwise));
            assert_eq!(
                state.model.schematic.document().components,
                quarter.components
            );
            assert_eq!(
                corners(&state),
                quarter.wires.iter().map(|w| w.points.len()).sum::<usize>()
            );
        }
    }

    /// A turn after a move turns the part where it now stands.
    #[test]
    fn a_move_between_two_turns_is_kept() {
        let mut state = wired_part(crate::state::ComponentType::Resistor);
        let place = |state: &DesignTestHost| state.model.schematic.document().components[0].pos;
        assert!(turn(&mut state, SelectionTransform::RotateClockwise));
        state.model.schematic.begin_operation("move");
        state.model.schematic.move_selection(Point::new(0, 40));
        assert!(state.model.schematic.end_operation());
        let moved = place(&state);
        for _ in 0..4 {
            assert!(turn(&mut state, SelectionTransform::RotateClockwise));
        }
        assert_eq!(place(&state), moved);
    }

    /// Four quarter turns, and two flips, put the selection back where it
    /// stood: a part whose value is long, a wire whose middle falls between
    /// two points of the grid, and the two together.
    #[test]
    fn four_quarter_turns_bring_the_selection_back() {
        use crate::state::{Component, ComponentType, Wire};
        use SelectionTransform::{MirrorHorizontal, MirrorVertical, RotateClockwise};

        for (part, wire) in [(true, false), (false, true), (true, true)] {
            for turns in [
                [RotateClockwise; 4].as_slice(),
                &[MirrorHorizontal; 2],
                &[MirrorVertical; 2],
            ] {
                let mut state = crate::workbench::design::test_host::DesignTestHost::default();
                let document = state.model.schematic.document_mut_for_test();
                document.components.push(
                    Component::new(1, ComponentType::VoltageSource, Point::new(100, 100))
                        .with_name_value("V1", "PULSE(0 5 1u 10n 10n 5u 10u)"),
                );
                let corner = [(200, 0), (210, 0), (210, 10)];
                document
                    .wires
                    .push(Wire::new(2, corner.map(|(x, y)| Point::new(x, y)).to_vec()));
                state.model.schematic.init_undo_history();
                let selection = &mut state.model.schematic.session.editor.selection;
                if part {
                    selection.select_component(1);
                }
                if wire {
                    selection.select_wire(2);
                }
                let before = state.model.schematic.document().clone();
                for (index, turn) in turns.iter().enumerate() {
                    let symbols = super::super::schematic_symbol_context(&state);
                    assert!(transform_selection_on_active_sheet(
                        &mut state.model,
                        &mut state.workbench,
                        &symbols,
                        *turn,
                    ));
                    if part && !wire {
                        let place = state.model.schematic.document().components[0].pos;
                        assert_eq!(place, before.components[0].pos, "turn {index}");
                    }
                }
                let after = state.model.schematic.document();
                assert_eq!(after.components, before.components, "{turns:?}");
                let ends = |wire: &Wire| {
                    let mut points = wire.points.clone();
                    let place = |point: &Point| (point.x, point.y);
                    if points.last().map(place) < points.first().map(place) {
                        points.reverse();
                    }
                    points
                };
                let wires = |wires: &[Wire]| wires.iter().map(ends).collect::<Vec<_>>();
                assert_eq!(wires(&after.wires), wires(&before.wires), "{turns:?}");
            }
        }
    }

    /// Sheet 2 shares Sheet 1's coordinates: one of its wires ends on the
    /// pin of Sheet 1's resistor, and another runs through where the turned
    /// pins land. Neither follows, splits or gains a dot, and one undo puts
    /// the resistor back with Sheet 2 still whole.
    #[test]
    fn turning_a_part_leaves_another_sheets_wires_whole() {
        use crate::state::{Component, ComponentType, Rotation, Wire};

        let mut state = super::super::sheet_visibility::two_sheet_host(&[10], &[20, 21]);
        let part = Component::new(10, ComponentType::Resistor, Point::new(100, 100));
        let symbols = super::super::schematic_symbol_context(&state);
        let pin = symbols.terminal_points(&part)[0];
        let ending_on_the_pin = Wire::segment(20, Point::new(pin.x - 200, pin.y), pin);
        let through_the_middle = Wire::segment(21, Point::new(100, -1000), Point::new(100, 1000));
        let document = state.model.schematic.document_mut_for_test();
        document.components.push(part);
        document.wires = vec![ending_on_the_pin.clone(), through_the_middle.clone()];
        state.model.schematic.init_undo_history();
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_component(10);

        let symbols = super::super::schematic_symbol_context(&state);
        assert!(transform_selection_on_active_sheet(
            &mut state.model,
            &mut state.workbench,
            &symbols,
            SelectionTransform::RotateClockwise,
        ));

        let document = state.model.schematic.document();
        assert_eq!(document.components[0].rotation, Rotation::R90);
        assert_eq!(
            document.wires,
            vec![ending_on_the_pin.clone(), through_the_middle.clone()]
        );
        assert!(document.junctions.is_empty());

        assert!(state.model.schematic.undo());
        let document = state.model.schematic.document();
        assert_eq!(document.components[0].rotation, Rotation::R0);
        assert_eq!(document.wires, vec![ending_on_the_pin, through_the_middle]);
    }
}
