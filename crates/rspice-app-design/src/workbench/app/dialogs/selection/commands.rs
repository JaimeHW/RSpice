//! Delete, Cut, Paste, Duplicate, Select all and Join collinear wires,
//! acting immediately.
//!
//! Every professional schematic editor treats these as direct commands
//! with undo as the safety net; a modal in front of Ctrl+D is a modal the
//! reader dismisses without reading. What the old review surface computed and
//! showed up front is still computed — which nets a deletion touches, which
//! saved outputs and probes still name them, which nets a cut leaves open —
//! and is reported on the status bar afterwards, as the answer to the gesture.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};

use crate::schematic::view::sheet_visibility::{
    SchematicObjectKind, follow_net_labels_on_active_sheet, objects_of_kind_on_active_sheet,
    off_active_sheet, pasted_labels, selectable_objects_on_active_sheet,
    settle_pasted_labels_on_active_sheet, with_active_wire_topology, with_active_wire_topology_in,
};
use crate::state::{
    CellViewRef, DuplicateExternalNets, Point, SchematicSelectionFilter, SchematicState, Selection,
};
use rspice_design::connectivity::summary::{
    DesignNet, design_nets_with_hierarchy, projection_nets,
};
use rspice_design::hierarchy::HierarchySource;
use rspice_design::schematic::clipboard::ClipboardData;
use rspice_design::stimulus_library::exchange::{Arrival, ClashChoice};
use rspice_schematic_editor::view::design_view::object_is_on_active_sheet;

use crate::workbench::app::actions::pasting::offer_copy;
use crate::workbench::app::actions::stimulus::exchange as stimulus_exchange;
use crate::workbench::app::actions::workspace::{
    capture_active_schematic_selection, sync_active_schematic,
};
use crate::workbench::app::dialogs::selection::commands::floating::{
    FloatingCopyParts, FloatingPasteOrigin, float_schematic_objects,
};
use crate::workbench::app_state::Model;
use crate::workbench::state::WorkbenchSession;

pub mod floating;

/// Make `selection` the active sheet's selection. Selecting changes no
/// document, so the buffer's selection is written on its own rather than
/// through the whole save-and-revalidate path an edit takes.
pub(crate) fn replace_schematic_selection(model: &mut Model, selection: Selection) {
    model.schematic.session.editor.selection = selection;
    let active_key = model.workspace.content.active_schematic_reference().key();
    if let Some(mut buffer) = model.workspace.schematic_editor_mut(&active_key) {
        buffer.editor.session.editor.selection = model.schematic.session.editor.selection.clone();
    }
}

/// Select every object of `kind` on the active sheet in place of what was
/// selected: Edit ▸ Select ▸. Returns whether the sheet had any.
pub(in crate::workbench) fn select_schematic_objects_of_kind(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    kind: SchematicObjectKind,
) -> bool {
    let selection = objects_of_kind_on_active_sheet(model, kind);
    let count = selection.count();
    if count == 0 {
        let absent = kind.absent();
        wb.prompt(format!("{}{}.", absent[..1].to_uppercase(), &absent[1..]));
        return false;
    }
    replace_schematic_selection(model, selection);
    wb.prompt(format!("Selected {}.", kind.counted(count)));
    true
}

/// Delete what is selected on the active sheet.
///
/// What the deletion could take away is read before the objects are gone,
/// the only moment the design still knows which nets they were on; what it
/// did take away, and what still names it, is read once it has landed.
pub fn delete_schematic_selection(model: &mut Model, wb: &mut WorkbenchSession) -> bool {
    if refuse_read_only(model, wb) {
        return false;
    }
    let mut target = model.selection_on_active_sheet(&model.schematic.session.editor.selection);
    promote_wire_handles_to_complete_wires(&model.schematic, &mut target);
    let count = complete_selection_count(&model.schematic, &target);
    if count == 0 {
        refuse_empty(wb);
        return false;
    }

    let candidates = delete_candidates(model, &target);
    let previous_selection =
        std::mem::replace(&mut model.schematic.session.editor.selection, target);
    if !delete_on_active_sheet(model, "delete selection") {
        model.schematic.session.editor.selection = previous_selection;
        wb.prompt("Nothing was deleted.");
        return false;
    }
    sync_active_schematic(model, wb);
    let impact = delete_dependency_impact(model, candidates);

    let headline = format!("Deleted {}.", object_count(count));
    wb.prompt(match impact.detail() {
        Some(detail) => format!("{headline} {detail}"),
        None => headline,
    });
    true
}

/// Copy what is selected on the active sheet into `clipboard`, then delete
/// it.
pub fn cut_schematic_selection(
    clipboard: &mut ClipboardData,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) -> bool {
    if refuse_read_only(model, wb) {
        return false;
    }
    let target = model.selection_on_active_sheet(&model.schematic.session.editor.selection);
    let count = complete_selection_count(&model.schematic, &target);
    if count == 0 {
        refuse_empty(wb);
        return false;
    }

    let open_nets = cut_open_net_count(model, &target);
    let previous_selection =
        std::mem::replace(&mut model.schematic.session.editor.selection, target);
    let Some(copy) = capture_active_schematic_selection(model).filter(|copy| !copy.is_empty())
    else {
        model.schematic.session.editor.selection = previous_selection;
        refuse_empty(wb);
        return false;
    };
    if !delete_on_active_sheet(model, "cut") {
        model.schematic.session.editor.selection = previous_selection;
        wb.prompt("Nothing was cut.");
        return false;
    }
    // The clipboard changes only once the cut has landed.
    *clipboard = copy;
    offer_copy(clipboard.to_text(), wb);
    sync_active_schematic(model, wb);

    wb.prompt(match open_nets {
        Ok(0) | Err(_) => format!("Cut {}.", object_count(count)),
        Ok(open) => format!("Cut {}; {}.", object_count(count), open_nets_clause(open)),
    });
    true
}

/// Duplicate what is selected: the copy floats one grid step off the
/// current paste anchor until a click places it.
pub fn duplicate_schematic_selection(
    design: FloatingCopyParts<'_>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) -> bool {
    let anchor = design.paste_anchor(model) + schematic_grid_step(model);
    duplicate_schematic_selection_at(design, model, wb, anchor)
}

/// One grid step down and to the right: where a duplicate lands from the
/// point it was asked for, so it is seen beside its source and stays on
/// the grid.
pub fn schematic_grid_step(model: &Model) -> Point {
    let grid = model.schematic.document().grid_size.max(1);
    Point::new(grid, grid)
}

/// Duplicate what is selected: the copy floats at `anchor` and follows
/// the pointer until a click places it.
///
/// The user's clipboard is theirs: Duplicate carries its own copy and never
/// touches it.
pub fn duplicate_schematic_selection_at(
    mut design: FloatingCopyParts<'_>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    anchor: Point,
) -> bool {
    if model.drawing_in_front_read_only() {
        return false;
    }
    let target = model.selection_on_active_sheet(&model.schematic.session.editor.selection);
    let count = complete_selection_count(&model.schematic, &target);
    if count == 0 {
        refuse_empty(wb);
        return false;
    }

    let previous_selection =
        std::mem::replace(&mut model.schematic.session.editor.selection, target);
    let Some(mut copy) = capture_active_schematic_selection(model).filter(|copy| !copy.is_empty())
    else {
        model.schematic.session.editor.selection = previous_selection;
        refuse_empty(wb);
        return false;
    };

    // A design whose hierarchy does not resolve cannot name its nets, and a
    // Duplicate that refuses for that reason is a Duplicate that stops working
    // on exactly the designs a reader is trying to repair. It copies anyway and
    // says the connections were not carried.
    let mut unresolved_nets = false;
    let kept =
        if design.duplicate_external_nets == DuplicateExternalNets::PreserveNamedNetAttachment {
            match named_external_attachments(model, &copy) {
                Ok(attachments) => copy.preserve_named_net_attachments(attachments),
                Err(_) => {
                    unresolved_nets = true;
                    0
                }
            }
        } else {
            0
        };

    let origin = FloatingPasteOrigin::Duplicate {
        count,
        kept,
        unresolved_nets,
    };
    // A duplicate stays in the project it was taken from, following what
    // its sources follow.
    let float = float_schematic_objects(&mut design, model, wb, &copy, anchor, origin, Vec::new());
    if let Err(reason) = float {
        model.schematic.session.editor.selection = previous_selection;
        wb.prompt_warning(reason);
        return false;
    }
    true
}

/// Float the app's clipboard at `anchor`, whichever cell view it was
/// copied from, until a click places it. Returns whether anything floats,
/// or is asked about first.
///
/// Sources copied in another project bring the stimuli they follow. When a
/// name one of them has is in use here for another stimulus, the stimulus
/// exchange asks what it does before anything floats.
pub fn paste_schematic_clipboard_at(
    design: FloatingCopyParts<'_>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    anchor: Point,
) -> Result<bool, String> {
    if model.drawing_in_front_read_only() || !design.clipboard.has_content() {
        return Ok(false);
    }
    // A paste that would be refused is refused before the clash question
    // asks anything.
    if let Some(refusal) = schematic_paste_refusal(model, design.clipboard) {
        return Err(refusal);
    }
    let bringing = stimulus_exchange::stimuli_a_paste_brings(model, design.clipboard);
    if bringing.iter().any(Arrival::asks) {
        design.stimulus_exchange.ask_for_paste(bringing, anchor);
        return Ok(true);
    }
    let bringing = bringing
        .into_iter()
        .map(|arrival| (arrival, ClashChoice::Rename))
        .collect();
    paste_bringing(design, model, wb, anchor, bringing)?;
    Ok(true)
}

/// Why a paste of `clipboard` into the active cell view is refused before
/// anything floats: the stimuli its sources follow cannot come into a
/// read-only project, or it holds an instance of the cell being edited,
/// which cannot contain itself. Nothing changes here.
fn schematic_paste_refusal(model: &Model, clipboard: &ClipboardData) -> Option<String> {
    if let Some(refusal) = model.stimuli_refusal()
        && stimulus_exchange::stimuli_a_paste_brings(model, clipboard)
            .iter()
            .any(Arrival::asks)
    {
        return Some(refusal.to_owned());
    }
    bound_to_active_cell(model, clipboard).err()
}

/// Float the app's clipboard at `anchor`, bringing the stimuli its sources
/// follow as `bringing` chose, when it lands.
pub fn paste_bringing(
    mut design: FloatingCopyParts<'_>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    anchor: Point,
    bringing: Vec<(Arrival, ClashChoice)>,
) -> Result<(), String> {
    let clipboard = design.clipboard.clone();
    float_schematic_objects(
        &mut design,
        model,
        wb,
        &clipboard,
        anchor,
        FloatingPasteOrigin::Paste,
        bringing,
    )
}

/// Float the app's clipboard at `at`, or at the pointer, or at the middle of
/// the view, and say on the prompt line why nothing floats when nothing does.
pub fn paste_schematic_clipboard(
    design: FloatingCopyParts<'_>,
    model: &mut Model,
    wb: &mut WorkbenchSession,
    at: Option<Point>,
) {
    let anchor = at.unwrap_or_else(|| design.paste_anchor(model));
    match paste_schematic_clipboard_at(design, model, wb, anchor) {
        Ok(true) => {}
        Ok(false) => wb.prompt_warning("Nothing was pasted."),
        Err(reason) => wb.prompt_warning(reason),
    }
}

/// Select every object on the active sheet that `filter` admits. An empty
/// sheet selects nothing and says nothing; the filter is named only when it
/// kept out what the sheet holds.
pub fn select_all_schematic_objects(
    filter: SchematicSelectionFilter,
    model: &mut Model,
    wb: &mut WorkbenchSession,
) -> bool {
    let selection = selectable_objects_on_active_sheet(filter, model);
    let count = selection.count();
    if count == 0 {
        if let Some(refusal) = select_all_refusal(filter, model) {
            wb.prompt_warning(refusal);
        }
        return false;
    }
    replace_schematic_selection(model, selection);
    wb.prompt(format!("Selected {}.", object_count(count)));
    true
}

/// Why Select all selects nothing on a sheet that holds objects: `filter`
/// keeps out every one of them. An empty sheet has nothing to say. Nothing
/// changes here: Select all is greyed with it.
pub fn select_all_refusal(filter: SchematicSelectionFilter, model: &Model) -> Option<&'static str> {
    let keeps_out_everything = filter != SchematicSelectionFilter::default()
        && selectable_objects_on_active_sheet(filter, model).count() == 0
        && selectable_objects_on_active_sheet(SchematicSelectionFilter::default(), model).count()
            != 0;
    keeps_out_everything
        .then_some("Nothing selected: Edit, Selection filter keeps out everything on this sheet.")
}

/// Paste `objects` at `anchor` into the active cell view as one undo step,
/// named `step`, joined to the wiring they land on. The pasted objects
/// become the selection. `copied` is the copy as it was taken, before R or M
/// turned `objects` while they floated.
pub(super) fn paste_schematic_objects_at(
    model: &mut Model,
    wb: &mut WorkbenchSession,
    objects: &ClipboardData,
    copied: &ClipboardData,
    anchor: Point,
    step: &str,
) -> Result<bool, String> {
    if model.drawing_in_front_read_only() {
        return Ok(false);
    }
    let objects = bound_to_active_cell(model, objects)?;
    let symbols = model.schematic_symbol_context();
    // The undo step opens with every sheet present; the cell view's other
    // sheets, which share these coordinates, step out of reach only while
    // the pasted wires and pins are joined to this one. The paste itself
    // names its parts against every sheet and places its dots on this one.
    model.schematic.begin_operation(step);
    let labels_before = model.schematic.document().net_labels.len();
    let pasted =
        model
            .schematic
            .paste_at_checked(&objects, anchor, off_active_sheet(&model.workspace));
    if matches!(pasted, Ok(true)) {
        let laid = pasted_labels(&objects, &model.schematic, labels_before);
        with_active_wire_topology(model, |schematic, scope| {
            schematic
                .connect_pasted_selection(|component| symbols.terminal_points(component), scope);
        });
        // A label already on the sheet turns where a pasted pin lands on
        // it. A pasted label reads as the copy it came from did, unless R or
        // M turned its pin or it landed on something that reads another way.
        follow_net_labels_on_active_sheet(model, &symbols);
        settle_pasted_labels_on_active_sheet(
            &model.workspace,
            &mut model.schematic,
            copied,
            &laid,
            &symbols,
        );
    }
    model.schematic.end_operation();
    if matches!(pasted, Ok(true)) {
        sync_active_schematic(model, wb);
    }
    pasted
}

/// Repair crowded names on this sheet, leaving the wires and anchors alone.
pub(crate) fn arrange_net_labels(model: &mut Model, wb: &mut WorkbenchSession) {
    if refuse_read_only(model, wb) {
        return;
    }
    let symbols = model.schematic_symbol_context();
    let count = model
        .schematic
        .arrange_net_labels(off_active_sheet(&model.workspace), |part| {
            symbols.resolved_symbol(part)
        });
    match count {
        0 => wb.prompt("No clearer positions found for net labels on this sheet."),
        n => {
            sync_active_schematic(model, wb);
            wb.prompt(format!(
                "Repositioned {n} net label{}.",
                if n == 1 { "" } else { "s" }
            ));
        }
    }
}

/// Join Collinear Wires on the active sheet, as one undo step: every pair of
/// wires that runs on one line, end to end or overlapping, becomes one wire,
/// and the junction policy tidies what is left. Returns whether anything was
/// joined.
pub fn join_collinear_wires_on_active_sheet(model: &mut Model, wb: &mut WorkbenchSession) -> bool {
    if refuse_read_only(model, wb) {
        return false;
    }
    let automatic_junctions = model.schematic.session.editor.automatic_junctions;
    // The undo step opens with every sheet present; the cell view's other
    // sheets, which share these coordinates, step out of reach only while
    // this one's wires are joined.
    model.schematic.begin_operation("join collinear wires");
    with_active_wire_topology_in(
        &model.workspace,
        &mut model.schematic,
        |schematic, scope| {
            if schematic.join_collinear_wires(scope) {
                schematic.cleanup_wire_topology_with_junction_policy(automatic_junctions, scope);
            }
        },
    );
    let joined = model.schematic.end_operation();
    if joined {
        sync_active_schematic(model, wb);
    }
    wb.prompt(if joined {
        "Joined collinear wires."
    } else {
        "No collinear wires to join on this sheet."
    });
    joined
}

/// Whether the schematic refuses edits. Silent on a read-only schematic: every
/// place these commands are offered, the menu, the context menu and the canvas
/// keys, already greys them there. Somebody else in a live session can come to
/// change what is selected at any moment, so that is said.
fn refuse_read_only(model: &Model, wb: &mut WorkbenchSession) -> bool {
    if let Some(says) = model.held_by_somebody_else() {
        wb.prompt_warning(says);
        return true;
    }
    model.schematic_edit_read_only()
}

fn refuse_empty(wb: &mut WorkbenchSession) {
    wb.prompt_warning("Select something first.");
}

/// Delete the selection as one undo step. The step opens with every sheet
/// present, so undo puts every sheet back; the cell view's other sheets,
/// which share these coordinates, are out of reach while the objects go, so
/// the dots the deletion tidies are judged by this sheet's wires alone.
///
/// Taking a wire or a part away can also make a dot due: a wire that ran
/// through a crossing leaves a T behind, or a pin on a wire with nothing
/// else crossing there. Under automatic junctions those dots are placed in
/// the same step.
fn delete_on_active_sheet(model: &mut Model, step: &str) -> bool {
    let selection = &model.schematic.session.editor.selection;
    let removes_conductors = !selection.wires.is_empty() || !selection.components.is_empty();
    model.schematic.begin_operation(step);
    with_active_wire_topology_in(
        &model.workspace,
        &mut model.schematic,
        |schematic, scope| {
            schematic.delete_selection();
            if removes_conductors && schematic.session.editor.automatic_junctions {
                schematic.update_wire_junctions(scope);
            }
        },
    );
    model.schematic.end_operation()
}

/// `objects` as the active cell view may receive them. A copy can come from
/// another cell view, so each hierarchical instance is bound again to its
/// master's interface as this project now holds it, and an instance of the
/// cell being edited is refused: the cell would contain itself. Names are
/// drawn fresh by the paste itself.
fn bound_to_active_cell<'a>(
    model: &Model,
    objects: &'a ClipboardData,
) -> Result<Cow<'a, ClipboardData>, String> {
    let active = &model.workspace.content.active_view;
    let mut bound = Cow::Borrowed(objects);
    for (index, component) in objects.components.iter().enumerate() {
        let Some(binding) = component.library_cell.as_ref() else {
            continue;
        };
        let master = CellViewRef::new(&binding.library, &binding.cell, &binding.view);
        let buffer = model.workspace.content.schematic_buffers.get(&master.key());
        if binding.library == active.library
            && binding.cell == active.cell
            && (binding.view == active.view || buffer.is_some())
        {
            return Err(format!(
                "Cannot paste {}: it is an instance of {}/{}, the cell being edited, which cannot contain itself.",
                component.name, binding.library, binding.cell
            ));
        }
        let Some(buffer) = buffer else {
            continue;
        };
        let mut rebound = binding.clone();
        rebound.bind_interface(&buffer.document().interface_ports());
        bound.to_mut().components[index].library_cell = Some(rebound);
    }
    Ok(bound)
}

pub(crate) fn object_count(count: usize) -> String {
    if count == 1 {
        "1 object".to_owned()
    } else {
        format!("{count} objects")
    }
}

fn open_nets_clause(open: usize) -> String {
    if open == 1 {
        "1 net is now open".to_owned()
    } else {
        format!("{open} nets are now open")
    }
}

fn named_net_connections(kept: usize) -> String {
    if kept == 1 {
        "1 named-net connection".to_owned()
    } else {
        format!("{kept} named-net connections")
    }
}

/// Promote fine-grained wire edit handles to the complete conductor that owns
/// them. A corner handle is a way of grabbing a wire, not an object of its own,
/// so Delete removes the wire rather than inventing a partial one.
fn promote_wire_handles_to_complete_wires(
    schematic: &SchematicState,
    selection: &mut Selection,
) -> usize {
    let mut wire_ids = selection
        .wire_segments
        .iter()
        .filter_map(|selected| {
            schematic
                .document()
                .wires
                .iter()
                .find(|wire| {
                    wire.id == selected.wire_id && selected.segment_index < wire.segment_count()
                })
                .map(|wire| wire.id)
        })
        .chain(selection.wire_vertices.iter().filter_map(|selected| {
            schematic
                .document()
                .wires
                .iter()
                .find(|wire| {
                    wire.id == selected.wire_id && selected.vertex_index < wire.vertex_count()
                })
                .map(|wire| wire.id)
        }))
        .collect::<Vec<_>>();
    wire_ids.sort_unstable();
    wire_ids.dedup();
    let promoted_wire_count = wire_ids
        .iter()
        .filter(|wire_id| !selection.has_wire(**wire_id))
        .count();
    selection.wires.extend(wire_ids);
    selection.wire_segments.clear();
    selection.wire_vertices.clear();
    promoted_wire_count
}

/// Whether the selection holds at least one object the open schematic
/// still has.
pub(in crate::workbench) fn schematic_selection_has_live_object(
    schematic: &SchematicState,
) -> bool {
    let selection = &schematic.session.editor.selection;
    schematic
        .document()
        .components
        .iter()
        .any(|component| selection.has_component(component.id))
        || schematic
            .document()
            .wires
            .iter()
            .any(|wire| selection.has_wire(wire.id))
        || schematic
            .document()
            .junctions
            .iter()
            .any(|junction| selection.has_junction(junction.pos))
        || schematic
            .document()
            .net_labels
            .iter()
            .any(|label| selection.has_net_label(label.id))
        || schematic
            .document()
            .buses
            .iter()
            .any(|bus| selection.has_bus(bus.id))
        || schematic
            .document()
            .bus_taps
            .iter()
            .any(|tap| selection.has_bus_tap(tap.id))
        || schematic
            .document()
            .design_notes
            .iter()
            .any(|note| selection.has_design_note(note.id))
        || schematic
            .document()
            .documentation_shapes
            .iter()
            .any(|shape| selection.has_documentation_shape(shape.id))
        || schematic
            .document()
            .probes
            .iter()
            .any(|probe| selection.has_probe(probe.id))
}

/// Return whether Delete can resolve at least one selected identity to a live
/// complete object. Segment and vertex handles are edit subobjects rather than
/// independently persisted conductors, so the destructive review promotes a
/// live handle to its owning wire before commit.
pub(in crate::workbench) fn schematic_selection_has_deletable_object(
    schematic: &SchematicState,
) -> bool {
    schematic_selection_has_live_object(schematic)
        || schematic.document().wires.iter().any(|wire| {
            schematic
                .session
                .editor
                .selection
                .wire_segments
                .iter()
                .any(|selected| {
                    selected.wire_id == wire.id && selected.segment_index < wire.segment_count()
                })
                || schematic
                    .session
                    .editor
                    .selection
                    .wire_vertices
                    .iter()
                    .any(|selected| {
                        selected.wire_id == wire.id && selected.vertex_index < wire.vertex_count()
                    })
        })
}

/// Whether Duplicate has something to copy: no wire segment or vertex
/// handle is selected, and the selection holds at least one complete
/// object the open schematic still has.
pub(in crate::workbench) fn schematic_selection_has_duplicable_object(
    schematic: &SchematicState,
) -> bool {
    let selection = &schematic.session.editor.selection;
    selection.wire_segments.is_empty()
        && selection.wire_vertices.is_empty()
        && (schematic
            .document()
            .components
            .iter()
            .any(|component| selection.has_component(component.id))
            || schematic
                .document()
                .wires
                .iter()
                .any(|wire| selection.has_wire(wire.id))
            || schematic
                .document()
                .net_labels
                .iter()
                .any(|label| selection.has_net_label(label.id))
            || schematic
                .document()
                .buses
                .iter()
                .any(|bus| selection.has_bus(bus.id))
            || schematic
                .document()
                .bus_taps
                .iter()
                .any(|tap| selection.has_bus_tap(tap.id))
            || schematic
                .document()
                .design_notes
                .iter()
                .any(|note| selection.has_design_note(note.id))
            || schematic
                .document()
                .documentation_shapes
                .iter()
                .any(|shape| selection.has_documentation_shape(shape.id))
            || schematic
                .document()
                .probes
                .iter()
                .any(|probe| selection.has_probe(probe.id)))
}

fn complete_selection_count(schematic: &SchematicState, selection: &Selection) -> usize {
    schematic
        .document()
        .components
        .iter()
        .filter(|object| selection.has_component(object.id))
        .count()
        .saturating_add(
            schematic
                .document()
                .wires
                .iter()
                .filter(|object| selection.has_wire(object.id))
                .count(),
        )
        .saturating_add(
            schematic
                .document()
                .junctions
                .iter()
                .filter(|object| selection.has_junction(object.pos))
                .count(),
        )
        .saturating_add(
            schematic
                .document()
                .buses
                .iter()
                .filter(|object| selection.has_bus(object.id))
                .count(),
        )
        .saturating_add(
            schematic
                .document()
                .bus_taps
                .iter()
                .filter(|object| selection.has_bus_tap(object.id))
                .count(),
        )
        .saturating_add(
            schematic
                .document()
                .net_labels
                .iter()
                .filter(|object| selection.has_net_label(object.id))
                .count(),
        )
        .saturating_add(
            schematic
                .document()
                .design_notes
                .iter()
                .filter(|object| selection.has_design_note(object.id))
                .count(),
        )
        .saturating_add(
            schematic
                .document()
                .documentation_shapes
                .iter()
                .filter(|object| selection.has_documentation_shape(object.id))
                .count(),
        )
        .saturating_add(
            schematic
                .document()
                .probes
                .iter()
                .filter(|object| selection.has_probe(object.id))
                .count(),
        )
}

/// What a deletion touches beyond the objects themselves.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct DeleteDependencyImpact {
    nets: Vec<String>,
    saved_outputs: usize,
    probes: usize,
    specifications: usize,
}

impl DeleteDependencyImpact {
    /// The sentence the console adds after the headline, or `None` when the
    /// deletion touched nothing beyond itself.
    fn detail(&self) -> Option<String> {
        let mut parts = Vec::new();
        if !self.nets.is_empty() {
            parts.push(format!("Nets removed: {}.", name_list(&self.nets)));
        }
        let dependents = [
            (self.saved_outputs, "saved output", "saved outputs"),
            (self.probes, "probe", "probes"),
            (self.specifications, "specification", "specifications"),
        ]
        .into_iter()
        .filter(|(count, _, _)| *count > 0)
        .map(|(count, one, many)| format!("{count} {}", if count == 1 { one } else { many }))
        .collect::<Vec<_>>();
        if !dependents.is_empty() {
            parts.push(format!("Still referenced by {}.", clause_list(&dependents)));
        }
        (!parts.is_empty()).then(|| parts.join(" "))
    }
}

/// `vout, n7`, with a tail count once the list stops being readable.
fn name_list(names: &[String]) -> String {
    const LIMIT: usize = 5;
    if names.len() <= LIMIT {
        return names.join(", ");
    }
    format!(
        "{} and {} more",
        names[..LIMIT].join(", "),
        names.len() - LIMIT
    )
}

/// `2 saved outputs and 1 probe`.
fn clause_list(clauses: &[String]) -> String {
    match clauses.split_last() {
        None => String::new(),
        Some((last, [])) => last.clone(),
        Some((last, head)) => format!("{} and {last}", head.join(", ")),
    }
}

/// Nets of the open view as the configured design resolves it.
fn design_nets(model: &Model) -> Result<std::sync::Arc<Vec<DesignNet>>, String> {
    let projection = model
        .workspace
        .design_projection(
            &model.library_manager,
            &model.workspace.content.active_view,
            &model.schematic,
        )
        .map_err(|error| error.to_string())?;
    Ok(projection_nets(
        model.library_manager.catalog(),
        &projection,
        &model.workspace.content.active_view.key(),
    ))
}

/// A net a deletion touches, as it stood before the deletion.
#[derive(Debug, Clone)]
struct TouchedNet {
    name: String,
    /// A label or a port gives the net its name, so references to that name
    /// outlast the deletion exactly when the name does.
    authored: bool,
    /// Some wire or pin of the net is not deleted, so the net itself
    /// outlasts the deletion, whatever the netlist then numbers it.
    outlasts: bool,
}

/// What a deletion could take away, read before the objects go: the nets it
/// touches and the names its objects carry.
#[derive(Debug, Clone, Default)]
struct DeleteCandidates {
    nets: Vec<TouchedNet>,
    component_names: BTreeSet<String>,
    label_names: BTreeSet<String>,
    bus_names: BTreeSet<String>,
    tap_names: BTreeSet<String>,
    /// Probes standing on a wire the deletion takes.
    probes_on_deleted_wires: BTreeSet<u64>,
}

/// What deleting `selection` could take away beyond the objects in it.
///
/// A design whose hierarchy does not resolve cannot name its nets; the
/// identities the drawing itself carries — instance names, bus
/// declarations and tap slices — are still enough to find the saved
/// outputs, probes and specifications that name them.
fn delete_candidates(model: &Model, selection: &Selection) -> DeleteCandidates {
    let document = model.schematic.document();
    let sheets = model.active_sheet_catalog();
    let on_sheet = |id| object_is_on_active_sheet(sheets, id);
    let resolved_nets = design_nets(model).ok();
    let selected_junctions = selection
        .junctions
        .iter()
        .map(|junction| junction.pos)
        .collect::<HashSet<_>>();
    let label_names = document
        .net_labels
        .iter()
        .filter(|label| selection.has_net_label(label.id))
        .map(|label| label.name.clone())
        .collect::<BTreeSet<_>>();
    let nets = resolved_nets
        .iter()
        .flat_map(|nets| nets.iter())
        .filter(|net| {
            net.terminals
                .iter()
                .any(|terminal| selection.components.contains(&terminal.component_id))
                || net
                    .wire_ids
                    .iter()
                    .any(|wire_id| selection.wires.contains(wire_id))
                || document.wires.iter().any(|wire| {
                    net.wire_ids.contains(&wire.id)
                        && on_sheet(wire.id)
                        && selected_junctions
                            .iter()
                            .any(|position| wire.contains_point(*position))
                })
                || label_names
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&net.name))
        })
        .map(|net| TouchedNet {
            name: net.name.clone(),
            authored: net.authored_name,
            outlasts: net
                .wire_ids
                .iter()
                .any(|wire_id| !selection.wires.contains(wire_id))
                || net
                    .terminals
                    .iter()
                    .any(|terminal| !selection.components.contains(&terminal.component_id)),
        })
        .collect();
    let deleted_wires = document
        .wires
        .iter()
        .filter(|wire| selection.wires.contains(&wire.id))
        .collect::<Vec<_>>();
    DeleteCandidates {
        nets,
        component_names: document
            .components
            .iter()
            .filter(|component| selection.has_component(component.id))
            .map(|component| component.name.clone())
            .collect(),
        label_names,
        bus_names: document
            .buses
            .iter()
            .filter(|bus| selection.has_bus(bus.id))
            .filter_map(|bus| bus.declaration.as_ref().map(ToString::to_string))
            .collect(),
        tap_names: document
            .bus_taps
            .iter()
            .filter(|tap| selection.has_bus_tap(tap.id))
            .map(|tap| tap.slice.to_string())
            .collect(),
        probes_on_deleted_wires: document
            .probes
            .iter()
            .filter(|probe| on_sheet(probe.id))
            .filter(|probe| {
                deleted_wires
                    .iter()
                    .any(|wire| wire.contains_point(probe.position))
            })
            .map(|probe| probe.id)
            .collect(),
    }
}

/// What a deletion took away that something still names, read after it
/// landed: the nets that are gone (every wire and pin deleted, or the label
/// that named them), and the saved outputs, probes and specifications that
/// still name what went. A net the deletion only
/// touched, which outlasts it under the same name, is not reported, and
/// neither is anything that names it.
fn delete_dependency_impact(model: &Model, candidates: DeleteCandidates) -> DeleteDependencyImpact {
    let document = model.schematic.document();
    let sheets = model.active_sheet_catalog();
    let surviving_names = design_nets(model).ok().map(|nets| {
        nets.iter()
            .map(|net| net.name.to_ascii_lowercase())
            .collect::<HashSet<_>>()
    });
    let mut gone = BTreeSet::new();
    for net in candidates.nets {
        let outlasts = match &surviving_names {
            Some(names) if net.authored => names.contains(&net.name.to_ascii_lowercase()),
            _ => net.outlasts,
        };
        if !outlasts {
            gone.insert(net.name);
        }
    }
    let gone_buses = candidates
        .bus_names
        .into_iter()
        .filter(|name| {
            !document.buses.iter().any(|bus| {
                bus.declaration
                    .as_ref()
                    .is_some_and(|declaration| declaration.to_string() == *name)
            })
        })
        .collect::<Vec<_>>();
    let gone_taps = candidates
        .tap_names
        .into_iter()
        .filter(|name| {
            !document
                .bus_taps
                .iter()
                .any(|tap| tap.slice.to_string() == *name)
        })
        .collect::<Vec<_>>();
    // A label's name went when neither a net nor another label carries it
    // now, whether or not it named a net before.
    let gone_labels = candidates.label_names.into_iter().filter(|name| {
        !surviving_names
            .as_ref()
            .is_some_and(|names| names.contains(&name.to_ascii_lowercase()))
            && !document
                .net_labels
                .iter()
                .any(|label| label.name.eq_ignore_ascii_case(name))
    });

    let gone_symbols = gone
        .iter()
        .cloned()
        .chain(candidates.component_names)
        .chain(gone_labels)
        .chain(gone_buses.iter().cloned())
        .chain(gone_taps.iter().cloned())
        .collect::<BTreeSet<_>>();

    let probes = document
        .probes
        .iter()
        .filter(|probe| {
            let names_what_went = probe
                .source_expression
                .as_deref()
                .is_some_and(|expression| references_any_symbol(expression, &gone_symbols));
            let lost_its_wire = candidates.probes_on_deleted_wires.contains(&probe.id)
                && !document
                    .wires
                    .iter()
                    .filter(|wire| object_is_on_active_sheet(sheets, wire.id))
                    .any(|wire| wire.contains_point(probe.position));
            names_what_went || lost_its_wire
        })
        .count();

    let mut affected_output_names = BTreeSet::new();
    for record in &model.workspace.content.simulation_plan_payloads {
        for output in &record.payload.saved_outputs {
            if references_any_symbol(&output.source_expression, &gone_symbols) {
                affected_output_names.insert(output.name.clone());
            }
        }
    }
    let mut affected_specifications = BTreeSet::new();
    for spec in &model.workspace.content.specs {
        if affected_output_names
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&spec.measurement))
        {
            affected_specifications.insert(spec.measurement.clone());
        }
    }
    for record in &model.workspace.content.simulation_plan_payloads {
        for spec in &record.payload.specs {
            if affected_output_names
                .iter()
                .any(|name| name.eq_ignore_ascii_case(&spec.measurement))
            {
                affected_specifications.insert(spec.measurement.clone());
            }
        }
    }

    let nets = gone
        .into_iter()
        .chain(gone_buses)
        .chain(gone_taps)
        .collect::<BTreeSet<_>>();

    DeleteDependencyImpact {
        nets: nets.into_iter().collect(),
        saved_outputs: affected_output_names.len(),
        probes,
        specifications: affected_specifications.len(),
    }
}

fn references_any_symbol(value: &str, symbols: &BTreeSet<String>) -> bool {
    let value = value.to_ascii_lowercase();
    symbols.iter().any(|symbol| {
        let symbol = symbol.to_ascii_lowercase();
        if symbol.is_empty() {
            return false;
        }
        value.match_indices(&symbol).any(|(start, _)| {
            let end = start + symbol.len();
            let before = (start > 0).then(|| value.as_bytes()[start - 1]);
            let after = (end < value.len()).then(|| value.as_bytes()[end]);
            !before.is_some_and(identifier_byte) && !after.is_some_and(identifier_byte)
        })
    })
}

const fn identifier_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

/// How many nets the removal leaves open, or the reason the design cannot
/// answer. Both the sheet before the cut and the sheet after it are resolved
/// against the same projection, so the difference is the cut's doing and
/// nothing else's.
fn cut_open_net_count(model: &Model, selection: &Selection) -> Result<usize, String> {
    let selected_components = &selection.components;
    let selected_wires = &selection.wires;
    let selected_junctions = selection
        .junctions
        .iter()
        .map(|junction| junction.pos)
        .collect::<HashSet<_>>();
    let projection = model
        .workspace
        .design_projection(
            &model.library_manager,
            &model.workspace.content.active_view,
            &model.schematic,
        )
        .map_err(|error| error.to_string())?;
    let before = projection_nets(
        model.library_manager.catalog(),
        &projection,
        &model.workspace.content.active_view.key(),
    );
    let mut after_schematic = model.schematic.clone();
    after_schematic.session.editor.selection = selection.clone();
    let _ = with_active_wire_topology_in(&model.workspace, &mut after_schematic, |after, _| {
        after.delete_selection()
    });
    let hierarchy =
        HierarchySource::from_design_projection(model.library_manager.catalog(), &projection);
    let sheets = model.active_sheet_catalog();
    let after = design_nets_with_hierarchy(&after_schematic, sheets, &hierarchy);

    Ok(before
        .iter()
        .filter(|net| {
            let touched = net
                .terminals
                .iter()
                .any(|terminal| selected_components.contains(&terminal.component_id))
                || net
                    .wire_ids
                    .iter()
                    .any(|wire_id| selected_wires.contains(wire_id))
                || model.schematic.document().wires.iter().any(|wire| {
                    net.wire_ids.contains(&wire.id)
                        && object_is_on_active_sheet(sheets, wire.id)
                        && selected_junctions
                            .iter()
                            .any(|point| wire.contains_point(*point))
                });
            if !touched {
                return false;
            }
            let remaining = net
                .terminals
                .iter()
                .filter(|terminal| !selected_components.contains(&terminal.component_id))
                .map(terminal_identity)
                .collect::<HashSet<_>>();
            if remaining.is_empty() {
                return false;
            }
            let largest_retained_group = after
                .iter()
                .map(|candidate| {
                    candidate
                        .terminals
                        .iter()
                        .map(terminal_identity)
                        .filter(|terminal| remaining.contains(terminal))
                        .count()
                })
                .max()
                .unwrap_or(0);
            remaining.len() == 1 || largest_retained_group < remaining.len()
        })
        .count())
}

fn terminal_identity(
    terminal: &rspice_design::connectivity::summary::NetTerminal,
) -> (u64, String) {
    (terminal.component_id, terminal.pin.clone())
}

/// Points where the duplicated set leaves a net that keeps existing outside
/// it, paired with that net's name — or the reason the configured design
/// cannot name them.
///
/// The attachment carries a name into the duplicate, so the name has to be
/// the one the design gives the conductor. A duplicate stamped with an
/// editor-buffer name would attach to a net the run does not have.
fn named_external_attachments(
    model: &Model,
    copy: &ClipboardData,
) -> Result<Vec<(Point, String)>, String> {
    let selected_components = &model.schematic.session.editor.selection.components;
    let captured_wires = copy
        .wires
        .iter()
        .map(|wire| wire.id)
        .collect::<HashSet<_>>();
    let captured_names = copy
        .net_labels
        .iter()
        .map(|label| label.name.as_str())
        .collect::<HashSet<_>>();
    let symbols = model.schematic_symbol_context();
    let terminal_points = model
        .schematic
        .document()
        .components
        .iter()
        .filter(|component| selected_components.contains(&component.id))
        .flat_map(|component| {
            symbols
                .named_terminal_points(component)
                .into_iter()
                .map(move |(pin, point)| ((component.id, pin), point))
        })
        .collect::<HashMap<_, _>>();

    let nets = design_nets(model)?;
    let mut attachments = Vec::new();
    for net in nets.iter() {
        if !net.authored_name
            || crate::state::NetLabel::validate_name(
                &net.name,
                model.schematic.document().document_policy.net_naming,
            )
            .is_err()
        {
            continue;
        }
        let selected_terminals = net
            .terminals
            .iter()
            .filter(|terminal| selected_components.contains(&terminal.component_id))
            .collect::<Vec<_>>();
        if selected_terminals.is_empty() {
            continue;
        }
        let external = net
            .terminals
            .iter()
            .any(|terminal| !selected_components.contains(&terminal.component_id))
            || net
                .wire_ids
                .iter()
                .any(|wire_id| !captured_wires.contains(wire_id))
            || !captured_names.contains(net.name.as_str());
        if !external {
            continue;
        }
        for terminal in selected_terminals {
            if let Some(point) = terminal_points.get(&(terminal.component_id, terminal.pin.clone()))
            {
                attachments.push((*point, net.name.clone()));
            }
        }
    }
    attachments.sort_by(|left, right| {
        (left.0.x, left.0.y, left.1.as_str()).cmp(&(right.0.x, right.0.y, right.1.as_str()))
    });
    attachments.dedup();
    Ok(attachments)
}

#[cfg(test)]
mod tests;
