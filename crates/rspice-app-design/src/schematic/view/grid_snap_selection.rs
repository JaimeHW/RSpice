//! Snap Selection to Grid: put every selected object's anchor back on the
//! document grid, as KiCad's Align to grid does.
//!
//! A part moves to the nearest grid point with its wires re-routed square,
//! as Move's Shove mode routes them; a net label, a note, a probe or a free
//! wire moves by its own anchor, unless a pin or wire it sits on moved and
//! took it along. Each object moves by its own small step, the whole
//! command is one undo step, and the cell view's other sheets are out of
//! reach while the wiring is carried and tidied.

use super::sheet_visibility::{follow_net_labels_on_active_sheet, with_active_wire_topology_in};
use super::{Model, SchematicSymbolContext, WorkbenchSession, sync_active_schematic};
use crate::state::{MoveSelectionMode, Point, Selection};
use crate::workbench::app::on_grid;
use rspice_design::schematic::movement::MoveSelectionError;

/// One object and the step that lands its anchor on the grid. A label or
/// a probe also keeps where it stood, so that one a part or a wire carried
/// on the way is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Snap {
    Component(u64, Point),
    NetLabel { id: u64, at: Point, delta: Point },
    Wire(u64, Point),
    DesignNote(u64, Point),
    Probe { id: u64, at: Point, delta: Point },
}

/// Snap Selection to Grid as a command runs it, and say what it did: one
/// path for the Design menu, the palette and the canvas menu's Arrange page.
pub(crate) fn run_snap_selection_to_grid(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    symbols: &SchematicSymbolContext,
) {
    match snap_selection_to_grid(model, wb, symbols) {
        Ok(0) => wb.prompt("The selection is on the grid already."),
        Ok(moved) => wb.prompt(format!(
            "Snapped {moved} {} to the grid.",
            if moved == 1 { "object" } else { "objects" }
        )),
        Err(error) => wb.prompt_warning(error),
    }
}

/// Snap what is selected on the active sheet. Returns how many objects
/// moved; nothing selected off the grid moves nothing and records nothing.
pub(crate) fn snap_selection_to_grid(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    symbols: &SchematicSymbolContext,
) -> Result<usize, String> {
    if model.schematic_edit_read_only() {
        return Err("The active schematic is read-only.".to_owned());
    }
    model.retain_selection_on_active_sheet();
    let snaps = snaps(model, symbols);
    if snaps.is_empty() {
        return Ok(0);
    }
    let selection = model.schematic.session.editor.selection.clone();
    // The undo step opens with every sheet present; the other sheets step
    // out of reach only while the wiring is carried and tidied.
    model.schematic.begin_operation("snap selection to grid");
    let moved = with_active_wire_topology_in(
        &model.workspace,
        &mut model.schematic,
        |schematic, scope| {
            let terminal_points =
                |component: &crate::state::Component| symbols.terminal_points(component);
            let before = schematic.before_move(terminal_points);
            // Each object moves alone, and the wires attached to it are
            // re-routed square rather than stretched on a slant.
            let carry =
                |schematic: &mut crate::state::SchematicState, only: Selection, delta: Point| {
                    schematic.session.editor.selection = only;
                    schematic.move_selection_with_mode_resolved(
                        delta,
                        MoveSelectionMode::Shove,
                        terminal_points,
                        scope,
                    )
                };
            for snap in &snaps {
                let mut only = Selection::default();
                match *snap {
                    Snap::Component(id, delta) => {
                        only.select_component(id);
                        carry(schematic, only, delta)?;
                    }
                    // A label or probe on a pin or wire that moved went with
                    // it; its own step would take it off again.
                    Snap::NetLabel { id, at, delta } => {
                        let stays = schematic
                            .document()
                            .net_labels
                            .iter()
                            .any(|label| label.id == id && label.pos == at);
                        if stays {
                            only.select_net_label(id);
                            carry(schematic, only, delta)?;
                        }
                    }
                    Snap::Wire(id, delta) => {
                        only.select_wire(id);
                        carry(schematic, only, delta)?;
                    }
                    Snap::DesignNote(id, delta) => {
                        schematic.translate_layout_design_note(id, delta)
                    }
                    Snap::Probe { id, at, delta } => {
                        let stays = schematic
                            .document()
                            .probes
                            .iter()
                            .any(|probe| probe.id == id && probe.position == at);
                        if stays {
                            schematic.translate_layout_probe(id, delta);
                        }
                    }
                }
            }
            let parts = snaps.iter().filter_map(|snap| match snap {
                Snap::Component(id, _) => Some(*id),
                _ => None,
            });
            schematic
                .settle_moved_selection(&before, &parts.collect(), terminal_points, scope)
                .map_err(MoveSelectionError::NetsChanged)?;
            Ok(snaps.len())
        },
    );
    model.schematic.session.editor.selection = selection;
    match moved {
        Ok(moved) => {
            // A pin snapped onto a label turns its name in the same step.
            follow_net_labels_on_active_sheet(model, symbols);
            model.schematic.session.is_dirty = true;
            if model.schematic.end_operation() {
                sync_active_schematic(model, wb);
            }
            Ok(moved)
        }
        Err(error) => {
            model.schematic.cancel_operation();
            Err(match error {
                MoveSelectionError::NetsChanged(change) => {
                    model.net_change_refusal(symbols, change)
                }
                error => format!("Snap to grid was not applied: {error}."),
            })
        }
    }
}

/// The step each selected object's anchor needs, parts first so the wires
/// they carry are settled before a free wire is looked at, and labels and
/// probes after both, so one a part or wire carried is not moved twice.
fn snaps(model: &Model, symbols: &SchematicSymbolContext) -> Vec<Snap> {
    let document = model.schematic.document();
    let grid = document.grid_size;
    let selection = &model.schematic.session.editor.selection;
    let step = |anchor: Point| {
        let delta = on_grid(anchor, grid) - anchor;
        (delta != Point::origin()).then_some(delta)
    };
    let mut snaps: Vec<Snap> = document
        .components
        .iter()
        .filter(|component| selection.has_component(component.id))
        .filter_map(|component| {
            step(component.pos).map(|delta| Snap::Component(component.id, delta))
        })
        .collect();
    let pins: Vec<Point> = document
        .components
        .iter()
        .flat_map(|component| symbols.terminal_points(component))
        .collect();
    // A wire that ends on a pin follows its part; one that does not is
    // carried by its first vertex.
    snaps.extend(
        document
            .wires
            .iter()
            .filter(|wire| selection.has_wire(wire.id) && wire.points.len() >= 2)
            .filter(|wire| {
                let ends = [wire.points[0], wire.points[wire.points.len() - 1]];
                !ends.iter().any(|end| pins.contains(end))
            })
            .filter_map(|wire| step(wire.points[0]).map(|delta| Snap::Wire(wire.id, delta))),
    );
    snaps.extend(
        document
            .net_labels
            .iter()
            .filter(|label| selection.has_net_label(label.id))
            .filter_map(|label| {
                step(label.pos).map(|delta| Snap::NetLabel {
                    id: label.id,
                    at: label.pos,
                    delta,
                })
            }),
    );
    snaps.extend(
        document
            .design_notes
            .iter()
            .filter(|note| selection.has_design_note(note.id))
            .filter_map(|note| step(note.pos).map(|delta| Snap::DesignNote(note.id, delta))),
    );
    snaps.extend(
        document
            .probes
            .iter()
            .filter(|probe| selection.has_probe(probe.id))
            .filter_map(|probe| {
                step(probe.position).map(|delta| Snap::Probe {
                    id: probe.id,
                    at: probe.position,
                    delta,
                })
            }),
    );
    snaps
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Component, ComponentType, Wire};
    use crate::workbench::design::test_host::DesignTestHost;

    /// A part placed off the grid, with a wire from its pin, lands on the
    /// nearest grid point; the wire follows square; one undo puts it back
    /// (audit G-8).
    #[test]
    fn an_off_grid_part_lands_on_the_grid_and_its_wire_follows_square() {
        let mut state = DesignTestHost::default();
        let grid = state.model.schematic.document().grid_size;
        let part = Component::new(1, ComponentType::Resistor, Point::new(103, 47));
        let symbols = super::super::schematic_symbol_context(&state);
        let pin = symbols.terminal_points(&part)[0];
        let wire = Wire::segment(2, Point::new(pin.x - 200, pin.y), pin);
        let document = state.model.schematic.document_mut_for_test();
        document.components = vec![part];
        document.wires = vec![wire];
        document.junctions.clear();
        state.model.schematic.init_undo_history();
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_component(1);

        assert_eq!(
            snap_selection_to_grid(&mut state.model, &mut state.workbench, &symbols),
            Ok(1)
        );

        let document = state.model.schematic.document();
        let pos = document.components[0].pos;
        assert_eq!(pos, on_grid(Point::new(103, 47), grid));
        assert!(pos.x % grid == 0 && pos.y % grid == 0);
        let pin = symbols.terminal_points(&document.components[0])[0];
        assert!(
            document.wires.iter().any(|wire| wire.points.contains(&pin)),
            "the wire left the pin: {:?}",
            document.wires
        );
        assert!(
            document.wires.iter().all(|wire| wire
                .points
                .windows(2)
                .all(|pair| pair[0].x == pair[1].x || pair[0].y == pair[1].y)),
            "a wire went slanted: {:?}",
            document.wires
        );
        assert!(state.model.schematic.undo(), "snap is one undo step");
        assert_eq!(
            state.model.schematic.document().components[0].pos,
            Point::new(103, 47)
        );
        assert!(!state.model.schematic.can_undo());
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_component(1);
        assert_eq!(
            snap_selection_to_grid(&mut state.model, &mut state.workbench, &symbols),
            Ok(1)
        );
        assert_eq!(
            snap_selection_to_grid(&mut state.model, &mut state.workbench, &symbols),
            Ok(0),
            "on the grid already"
        );
    }

    /// Sheet 2 has a wire ending where Sheet 1's off-grid pin sits: it stays
    /// where it is when the part is snapped.
    #[test]
    fn snapping_leaves_another_sheets_wire_whole() {
        let mut state = super::super::sheet_visibility::two_sheet_host(&[1], &[2]);
        let part = Component::new(1, ComponentType::Resistor, Point::new(103, 47));
        let symbols = super::super::schematic_symbol_context(&state);
        let pin = symbols.terminal_points(&part)[0];
        let there = Wire::segment(2, Point::new(pin.x - 200, pin.y), pin);
        let document = state.model.schematic.document_mut_for_test();
        document.components = vec![part];
        document.wires = vec![there.clone()];
        document.junctions.clear();
        state.model.schematic.init_undo_history();
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_component(1);

        assert_eq!(
            snap_selection_to_grid(&mut state.model, &mut state.workbench, &symbols),
            Ok(1)
        );
        assert_eq!(state.model.schematic.document().wires, vec![there]);
    }
}
