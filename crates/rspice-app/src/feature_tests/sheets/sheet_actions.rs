//! What the sheet actions promise the strip, the chords and the menus.

use super::apply_drawing_sheet_edit;
use crate::workbench::app_state::AppState;
use rspice_app_sheets::workbench::app::actions::sheets::*;
use rspice_app_sheets::workbench::app::dialogs::delete_sheet::PendingSheetDelete;
use rspice_app_sheets::workbench::app::drawing_sheet_edit::DrawingSheetEdit;
use rspice_app_state::state::{
    Component, ComponentType, CrossSheetPortDirection, DrawingSheetTitleFieldId, NetLabel, Point,
    SheetDefinition, SheetId,
};
use rspice_app_state::workbench::app_state::model::Model;
use rspice_app_workbench::workbench::framework::feature::CanvasGesturePort;
use rspice_app_workbench::workbench::state::workbench_session::WorkbenchSession;
use rspice_design_model::design_management::{
    DrawingSheetTitleBlockTemplate, drawing_sheet_title_layout,
};

/// [`Model::go_to_sheet`], stated on the status bar. Page navigation reaches
/// it through [`next_sheet`] and [`previous_sheet`].
fn go_to_sheet(
    model: &mut Model,
    workbench: &mut WorkbenchSession,
    gesture: &mut (impl CanvasGesturePort + ?Sized),
    index: usize,
) -> Result<String, String> {
    let outcome = model.go_to_sheet(index, |model| gesture.let_go_of_canvas_gesture(model));
    workbench.report(outcome)
}

/// One cell view with two governed sheets, and one component on each.
fn two_sheet_state() -> (AppState, SheetId, SheetId) {
    let mut state = AppState::default();
    let (first, second) = two_sheets_on(&mut state);
    (state, first, second)
}

/// [`two_sheet_state`] on `state`.
fn two_sheets_on(state: &mut AppState) -> (SheetId, SheetId) {
    state.model.schematic.document_mut_for_test().components = vec![
        Component::new(10, ComponentType::Resistor, Point::new(10, 10)),
        Component::new(20, ComponentType::Capacitor, Point::new(40, 10)),
    ];
    let key = state
        .model
        .workspace
        .content
        .active_schematic_reference()
        .key();
    let first = state
        .model
        .workspace
        .content
        .design_management
        .bootstrap_for_cell_view(&key, "Sheet 1", [10, 20])
        .expect("first sheet");
    let catalog = state
        .model
        .workspace
        .content
        .design_management
        .sheet_catalog_mut(&key)
        .expect("sheet catalog");
    let second = catalog
        .create_sheet(
            SheetDefinition {
                name: "Sheet 2".to_owned(),
            },
            Some(first),
        )
        .expect("second sheet");
    catalog
        .assign_objects(catalog.revision(), second, [20])
        .expect("second sheet assignment");
    catalog.set_active(first).expect("active sheet");
    (first, second)
}

#[test]
fn the_strip_projects_every_sheet_in_catalog_order() {
    let (state, first, second) = two_sheet_state();
    let entries = sheet_entries(&state);

    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].id, first);
    assert_eq!(entries[0].name, "Sheet 1");
    assert_eq!(entries[0].page, 1);
    assert_eq!(entries[1].id, second);
    assert_eq!(entries[1].page, 2);
    assert_eq!(active_sheet_id(&state), Some(first));
}

#[test]
fn activating_a_sheet_retires_the_selection_and_frames_the_new_drawing() {
    let (mut state, _, second) = two_sheet_state();
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(10);
    state.model.schematic.session.editor.needs_drawing_sheet_fit = false;

    activate_sheet(
        &mut state.model,
        &mut state.workbench,
        &mut *state.design,
        second,
    )
    .expect("activation publishes");

    assert_eq!(active_sheet_id(&state), Some(second));
    assert!(state.model.schematic.session.editor.selection.is_empty());
    assert!(!state.model.schematic.session.editor.net_highlight.active);
    assert!(state.model.schematic.session.editor.needs_drawing_sheet_fit);
    assert!(!state.model.schematic.session.editor.needs_fit);
}

/// A sheet comes back as it was left, however it is reached, and one not
/// shown yet is framed whole. What is asked for on it is still centred.
#[test]
fn a_sheet_comes_back_with_the_view_it_was_left_with() {
    let (mut state, first, second) = two_sheet_state();
    // The canvas notes the view each frame ends on.
    let shown = |state: &mut AppState, view: (f64, (f64, f64)), time: f64| {
        let sheet = active_sheet_id(state);
        let editor = &mut state.model.schematic.session.editor;
        (editor.zoom, editor.pan) = view;
        editor.needs_drawing_sheet_fit = false;
        editor.view_history.observe_on(sheet, view, time);
    };
    let turn_to = |state: &mut AppState, sheet| {
        activate_sheet(
            &mut state.model,
            &mut state.workbench,
            &mut *state.design,
            sheet,
        )
        .expect("activation publishes");
        let editor = &state.model.schematic.session.editor;
        let framed = editor.needs_drawing_sheet_fit;
        (!framed).then_some((editor.zoom, editor.pan))
    };
    let (corner, detail) = ((6.0, (-900.0, -400.0)), (3.0, (12.0, 40.0)));

    shown(&mut state, corner, 1.0);
    assert_eq!(turn_to(&mut state, second), None, "its first visit");
    shown(&mut state, detail, 2.0);
    assert_eq!(turn_to(&mut state, first), Some(corner));
    shown(&mut state, corner, 3.0);
    assert_eq!(turn_to(&mut state, second), Some(detail));
}

#[test]
fn re_activating_the_current_sheet_publishes_nothing() {
    let (mut state, first, _) = two_sheet_state();
    let revision = state.model.workspace.content.design_management.revision();
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(10);

    activate_sheet(
        &mut state.model,
        &mut state.workbench,
        &mut *state.design,
        first,
    )
    .expect("an inert activation still succeeds");

    assert_eq!(
        state.model.workspace.content.design_management.revision(),
        revision
    );
    assert!(
        state
            .model
            .schematic
            .session
            .editor
            .selection
            .has_component(10),
        "a chip redrawn every frame must not clear the selection"
    );
}

/// Moving between sheets is navigation, not an edit: activating a sheet,
/// Next sheet and a jump to an object on another sheet leave the project
/// unmodified, as its title says, and give Undo nothing to take back.
#[test]
fn moving_between_sheets_leaves_the_project_unmodified_with_nothing_to_undo() {
    use rspice_app_services::workbench::lifecycle::project_lifecycle::{
        has_unsaved_changes_fresh, mark_pristine,
    };
    use rspice_app_workbench::workbench::framework::requests::ShowOnSchematic;

    let mut state = AppState::default();
    state.open_project_session();
    let (first, second) = two_sheets_on(&mut state);
    mark_pristine(&mut state);
    state.model.schematic.init_undo_history();
    let unedited = |state: &AppState| {
        !has_unsaved_changes_fresh(state)
            && !state.model.can_undo_project_design()
            && !state.model.schematic.can_undo()
    };
    assert!(unedited(&state), "the project starts unmodified");

    activate_sheet(
        &mut state.model,
        &mut state.workbench,
        &mut *state.design,
        second,
    )
    .expect("the sheet comes forward");
    assert_eq!(active_sheet_id(&state), Some(second));
    assert!(unedited(&state), "activating a sheet is no edit");

    next_sheet(&mut state.model, &mut state.workbench, &mut *state.design).expect("Next sheet");
    assert_eq!(active_sheet_id(&state), Some(first));
    assert!(unedited(&state), "Next sheet is no edit");

    let cell_view = state.model.workspace.content.active_schematic_reference();
    let shown = state
        .design
        .navigation_parts(&mut state.model, &mut state.workbench, &state.runs)
        .show_on_schematic(ShowOnSchematic {
            cell_view,
            sheet: Some(second),
            point: Point::new(40, 10),
            selection: Default::default(),
        });
    assert!(shown);
    assert_eq!(active_sheet_id(&state), Some(second));
    assert!(
        unedited(&state),
        "showing an object on another sheet is no edit"
    );
}

#[test]
fn page_navigation_wraps_around_both_ends() {
    let (mut state, first, second) = two_sheet_state();

    next_sheet(&mut state.model, &mut state.workbench, &mut *state.design).expect("forward");
    assert_eq!(active_sheet_id(&state), Some(second));
    next_sheet(&mut state.model, &mut state.workbench, &mut *state.design).expect("forward wraps");
    assert_eq!(active_sheet_id(&state), Some(first));
    previous_sheet(&mut state.model, &mut state.workbench, &mut *state.design)
        .expect("backward wraps");
    assert_eq!(active_sheet_id(&state), Some(second));
    go_to_sheet(
        &mut state.model,
        &mut state.workbench,
        &mut *state.design,
        0,
    )
    .expect("indexed");
    assert_eq!(active_sheet_id(&state), Some(first));
}

#[test]
fn a_single_sheet_catalog_offers_no_navigation() {
    let mut state = AppState::default();
    let key = state
        .model
        .workspace
        .content
        .active_schematic_reference()
        .key();
    state
        .model
        .workspace
        .content
        .design_management
        .bootstrap_for_cell_view(&key, "Sheet 1", [10])
        .expect("first sheet");

    assert_eq!(sheet_count(&state), 1);
    assert!(next_sheet(&mut state.model, &mut state.workbench, &mut *state.design).is_err());
    assert!(previous_sheet(&mut state.model, &mut state.workbench, &mut *state.design).is_err());
}

#[test]
fn a_new_sheet_lands_after_the_active_one_and_becomes_current() {
    let (mut state, first, second) = two_sheet_state();

    new_sheet(&mut state.model, &mut state.workbench, &mut *state.design)
        .expect("creation publishes");

    let entries = sheet_entries(&state);
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].id, first);
    assert_eq!(entries[1].name, "Sheet 3");
    assert_eq!(entries[2].id, second);
    assert_eq!(active_sheet_id(&state), Some(entries[1].id));
}

/// A schematic with no sheet catalog is one drawing. "New sheet" refused
/// it, sending the user to Design management first; it now keeps what is
/// drawn as Sheet 1 and enters an empty Sheet 2, and one undo gives the
/// single drawing back.
#[test]
fn a_new_sheet_on_a_single_drawing_keeps_the_drawing_as_sheet_1() {
    let mut state = AppState::default();
    state.model.schematic.document_mut_for_test().components = vec![
        Component::new(10, ComponentType::Resistor, Point::new(10, 10)),
        Component::new(20, ComponentType::Capacitor, Point::new(40, 10)),
    ];
    assert!(active_sheet_catalog(&state).is_none());

    new_sheet(&mut state.model, &mut state.workbench, &mut *state.design)
        .expect("the first new sheet creates the catalog");

    let entries = sheet_entries(&state);
    let names = entries
        .iter()
        .map(|entry| entry.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, ["Sheet 1", "Sheet 2"]);
    assert_eq!(active_sheet_id(&state), Some(entries[1].id));
    let catalog = active_sheet_catalog(&state).expect("catalog");
    for object in [10, 20] {
        assert_eq!(
            catalog.sheet_for_object(object),
            Some(entries[0].id),
            "object {object} stays on Sheet 1"
        );
    }

    state
        .undo_project_design()
        .expect("one guarded transaction");
    assert!(
        active_sheet_catalog(&state).is_none(),
        "one undo gives back the single drawing"
    );
    assert_eq!(state.model.schematic.document().components.len(), 2);
}

/// A sheet's name and its Title are its own two facts: a rename leaves a
/// typed Title on the block, and an untitled sheet's block keeps lettering
/// the design's name through a rename.
#[test]
fn renaming_a_sheet_leaves_its_typed_title_on_the_block() {
    let (mut state, first, second) = two_sheet_state();
    let key = state
        .model
        .workspace
        .content
        .active_schematic_reference()
        .key();
    let catalog = state
        .model
        .workspace
        .content
        .design_management
        .sheet_catalog_mut(&key)
        .expect("sheet catalog");
    let sheet = catalog.find(first).expect("first sheet");
    let revision = sheet.revision();
    let titled = sheet
        .page_format()
        .try_update(|draft| {
            draft
                .title_block
                .fields
                .get_mut(&DrawingSheetTitleFieldId::SheetTitle)
                .unwrap()
                .value = "5 V buck converter".to_owned();
        })
        .unwrap();
    catalog
        .update_sheet_page_format(first, revision, titled)
        .unwrap();
    rename_sheet(
        &mut state.model,
        &mut state.workbench,
        first,
        "  PSU  ".to_owned(),
    )
    .expect("rename publishes");

    let catalog = active_sheet_catalog(&state).expect("catalog");
    assert_eq!(catalog.find(first).expect("renamed sheet").name(), "PSU");
    assert_eq!(lettered_title(&state), "5 V buck converter");

    rename_sheet(
        &mut state.model,
        &mut state.workbench,
        second,
        "Output".to_owned(),
    )
    .expect("rename publishes");
    activate_sheet(
        &mut state.model,
        &mut state.workbench,
        &mut *state.design,
        second,
    )
    .expect("activation publishes");
    assert_eq!(
        lettered_title(&state),
        state.model.workspace.content.active_view.cell
    );
}

/// The title block lettered by the open sheet.
fn lettered_title(state: &AppState) -> String {
    let sheet = state.model.active_drawing_sheet();
    state
        .model
        .title_block_fields(&sheet)
        .into_iter()
        .find(|field| field.id == DrawingSheetTitleFieldId::SheetTitle)
        .map(|field| field.value)
        .expect("the block letters a Title")
}

/// An untitled block letters the design's name on every sheet, as ISO 7200
/// titles a multi-sheet drawing: adding a second sheet changes nothing on the
/// first sheet's block, and the new sheet reads the same Title.
#[test]
fn an_untitled_block_reads_the_design_name_on_every_sheet() {
    let mut state = AppState::default();
    state.model.schematic.document_mut_for_test().components = vec![Component::new(
        10,
        ComponentType::Resistor,
        Point::new(10, 10),
    )];
    let design = state.model.workspace.content.active_view.cell.clone();
    assert_eq!(lettered_title(&state), design);

    new_sheet(&mut state.model, &mut state.workbench, &mut *state.design)
        .expect("the first new sheet creates the catalog");
    assert_eq!(lettered_title(&state), design, "the new sheet");

    let first = sheet_entries(&state)[0].id;
    activate_sheet(
        &mut state.model,
        &mut state.workbench,
        &mut *state.design,
        first,
    )
    .expect("activation publishes");
    assert_eq!(lettered_title(&state), design, "the first sheet");
}

/// A new schematic starts on the compact block. Untitled, the block letters
/// the design's name as its Title, and its Sheet reads `n of N`: `1 of 1`
/// alone, `2 of 2` on the sheet a second one adds.
#[test]
fn a_new_schematic_letters_its_name_and_sheet_on_the_compact_block() {
    let mut state = AppState::default();
    state.model.schematic.document_mut_for_test().components = vec![Component::new(
        10,
        ComponentType::Resistor,
        Point::new(10, 10),
    )];
    let design = state.model.workspace.content.active_view.cell.clone();
    let lettered = |state: &AppState| {
        let sheet = state.model.active_drawing_sheet();
        let layout = drawing_sheet_title_layout(&sheet.format, &sheet.geometry.physical)
            .expect("the sheet carries a title block");
        let lines = layout
            .lettering(&state.model.title_block_fields(&sheet))
            .into_iter()
            .map(|line| line.text)
            .collect::<Vec<_>>();
        (
            sheet.geometry.physical.effective_title_block_template,
            lines,
        )
    };

    let (template, lines) = lettered(&state);
    assert_eq!(template, DrawingSheetTitleBlockTemplate::Compact);
    for expected in ["Title:", design.as_str(), "Sheet:", "1 of 1"] {
        assert!(
            lines.iter().any(|line| line == expected),
            "{expected} in {lines:?}"
        );
    }

    new_sheet(&mut state.model, &mut state.workbench, &mut *state.design)
        .expect("the first new sheet creates the catalog");
    let (template, lines) = lettered(&state);
    assert_eq!(
        template,
        DrawingSheetTitleBlockTemplate::Compact,
        "the new sheet"
    );
    for expected in [design.as_str(), "2 of 2"] {
        assert!(
            lines.iter().any(|line| line == expected),
            "{expected} in {lines:?}"
        );
    }
}

/// The delete a sheet that holds objects asks for.
fn confirm(state: &mut AppState, pending: &PendingSheetDelete) {
    rspice_app_sheets::workbench::app::dialogs::delete_sheet::confirm_sheet_delete(
        &mut state.model,
        &mut state.workbench,
        pending,
    );
}

fn component_ids(state: &AppState) -> Vec<u64> {
    state
        .model
        .schematic
        .document()
        .components
        .iter()
        .map(|component| component.id)
        .collect()
}

/// An empty sheet goes at once: nothing on it needs a decision.
#[test]
fn deleting_an_empty_sheet_asks_nothing() {
    let (mut state, first, second) = two_sheet_state();
    let key = state
        .model
        .workspace
        .content
        .active_schematic_reference()
        .key();
    let catalog = state
        .model
        .workspace
        .content
        .design_management
        .sheet_catalog_mut(&key)
        .expect("sheet catalog");
    catalog
        .assign_objects(catalog.revision(), first, [20])
        .expect("the capacitor moves to the first sheet");
    assert_eq!(plan_delete(&state.model, second), SheetDeletePlan::Empty);

    let outcome = delete_sheet(
        &mut state.sheets.delete_sheet,
        &mut state.model,
        &mut state.workbench,
        second,
    )
    .expect("the sheet goes at once");

    assert!(state.sheets.delete_sheet.is_none());
    assert_eq!(outcome, "Deleted sheet \u{201c}Sheet 2\u{201d}.");
    assert_eq!(sheet_count(&state), 1);
}

/// A sheet that holds objects asks what becomes of them, offering first to
/// delete them with it. Confirmed so, the sheet and its objects go together
/// and one undo gives both back, showing the sheet.
#[test]
fn deleting_a_sheet_with_its_objects_is_one_undo_step() {
    let (mut state, first, second) = two_sheet_state();
    assert_eq!(
        plan_delete(&state.model, second),
        SheetDeletePlan::HasObjects { objects: 1 }
    );

    delete_sheet(
        &mut state.sheets.delete_sheet,
        &mut state.model,
        &mut state.workbench,
        second,
    )
    .expect("the delete waits for confirmation");
    assert_eq!(
        sheet_count(&state),
        2,
        "nothing went before the confirmation"
    );
    let pending = state.sheets.delete_sheet.take().expect("the confirmation");
    assert_eq!((pending.objects, pending.destination), (1, None));
    confirm(&mut state, &pending);

    assert_eq!(sheet_count(&state), 1);
    assert_eq!(active_sheet_id(&state), Some(first));
    assert_eq!(
        component_ids(&state),
        [10],
        "the capacitor went with its sheet"
    );

    state
        .undo_project_design()
        .expect("one guarded transaction");
    let catalog = active_sheet_catalog(&state).expect("catalog");
    assert_eq!(catalog.sheets().len(), 2);
    assert_eq!(catalog.sheet_for_object(20), Some(second));
    assert_eq!(component_ids(&state), [10, 20]);
    assert_eq!(
        active_sheet_id(&state),
        Some(second),
        "Undo shows the sheet it gives back"
    );
}

/// Moving the objects to a sheet the engineer picked keeps every one of them,
/// on that sheet, and one undo puts the sheet back with them on it.
#[test]
fn deleting_a_sheet_can_move_its_objects_to_a_picked_sheet() {
    let (mut state, first, second) = two_sheet_state();
    delete_sheet(
        &mut state.sheets.delete_sheet,
        &mut state.model,
        &mut state.workbench,
        second,
    )
    .expect("the delete waits for confirmation");
    let mut pending = state.sheets.delete_sheet.take().expect("the confirmation");
    pending.destination = Some(first);
    confirm(&mut state, &pending);

    let catalog = active_sheet_catalog(&state).expect("catalog");
    assert_eq!(catalog.sheets().len(), 1);
    assert_eq!(catalog.sheet_for_object(20), Some(first));
    assert_eq!(component_ids(&state), [10, 20], "nothing was deleted");

    state
        .undo_project_design()
        .expect("one guarded transaction");
    let catalog = active_sheet_catalog(&state).expect("catalog");
    assert_eq!(catalog.sheets().len(), 2);
    assert_eq!(catalog.sheet_for_object(20), Some(second));
}

/// A part moved to another sheet leaves its wire to the part that stays: an
/// off-sheet connector on each sheet carries the net, and one Undo puts the
/// drawing and its sheets back as they were.
#[test]
fn moving_a_part_leaves_connectors_and_one_undo_takes_it_all_back() {
    let (mut state, first, second) = two_sheet_state();
    let schematic = &mut state.model.schematic;
    schematic.add_component(ComponentType::Resistor, Point::new(30, 60));
    let part = schematic.add_component(ComponentType::Resistor, Point::new(110, 60));
    let wire = schematic
        .add_wire(vec![Point::new(50, 60), Point::new(90, 60)])
        .expect("the wire between them");
    state.sync_active_schematic_to_workspace();
    let drawing = |state: &AppState| {
        let drawn = state.model.schematic.document().clone();
        (drawn.components, drawn.wires, drawn.net_labels)
    };
    let drawn = drawing(&state);
    (state.model.schematic.session.editor.selection).select_component(part);

    (state.model)
        .move_selection_to_sheet(second)
        .expect("the part moves");

    let catalog = active_sheet_catalog(&state).expect("catalog");
    assert_eq!(catalog.sheet_for_object(part), Some(second));
    assert_eq!(catalog.sheet_for_object(wire), Some(first));
    let labels = &state.model.schematic.document().net_labels;
    let connectors = (labels.iter())
        .map(|label| {
            let sheet = catalog.sheet_for_object(label.id);
            (sheet, label.kind.is_off_sheet())
        })
        .collect::<Vec<_>>();
    assert_eq!(connectors.len(), 2);
    assert!(connectors.contains(&(Some(first), true)));
    assert!(connectors.contains(&(Some(second), true)));
    assert_eq!(labels[0].name, labels[1].name);

    state
        .undo_project_design()
        .expect("one guarded transaction");
    assert_eq!(drawing(&state), drawn);
    let catalog = active_sheet_catalog(&state).expect("catalog");
    assert_eq!(catalog.sheet_for_object(part), Some(first));
}

/// The status line names the one part a reader moved and counts several, and
/// never counts the connectors and wires that came of the move.
#[test]
fn a_move_to_another_sheet_says_what_the_reader_moved() {
    let (mut state, first, second) = two_sheet_state();
    let schematic = &mut state.model.schematic;
    let left = schematic.add_component(ComponentType::Resistor, Point::new(30, 60));
    let right = schematic.add_component(ComponentType::Inductor, Point::new(110, 60));
    schematic
        .add_wire(vec![Point::new(50, 60), Point::new(90, 60)])
        .expect("the wire between them");
    state.sync_active_schematic_to_workspace();
    let name = |state: &AppState, id| {
        let parts = &state.model.schematic.document().components;
        let part = parts.iter().find(|part| part.id == id);
        part.expect("the part").name.clone()
    };
    let moved = name(&state, right);
    (state.model.schematic.session.editor.selection).select_component(right);

    let said = move_selection_to_sheet(&mut state.model, &mut state.workbench, second)
        .expect("the part moves");

    assert_eq!(
        said,
        format!(
            "Moved {moved} to \u{201c}Sheet 2\u{201d}. Off-sheet connectors join one net on both \
             sheets."
        )
    );
    state
        .undo_project_design()
        .expect("one guarded transaction");
    let catalog = active_sheet_catalog(&state).expect("catalog");
    assert_eq!(catalog.active_sheet_id(), Some(first));
    let selection = &mut state.model.schematic.session.editor.selection;
    selection.clear();
    selection.select_component(left);
    selection.select_component(right);
    let said = move_selection_to_sheet(&mut state.model, &mut state.workbench, second)
        .expect("both parts move");
    assert_eq!(said, "Moved 2 parts to \u{201c}Sheet 2\u{201d}.");
}

/// A confirmation is for the outcome it showed. When the sheet's objects
/// change while it is open, the confirmed delete is not run on the new
/// outcome.
#[test]
fn a_confirmed_delete_whose_outcome_changed_deletes_nothing() {
    let (mut state, _, second) = two_sheet_state();
    delete_sheet(
        &mut state.sheets.delete_sheet,
        &mut state.model,
        &mut state.workbench,
        second,
    )
    .expect("the delete waits for confirmation");
    let mut pending = state.sheets.delete_sheet.take().expect("pending");
    pending.objects += 1;

    confirm(&mut state, &pending);

    assert_eq!(sheet_count(&state), 2);
}

#[test]
fn the_last_sheet_of_a_catalog_is_retained() {
    let mut state = AppState::default();
    let key = state
        .model
        .workspace
        .content
        .active_schematic_reference()
        .key();
    let only = state
        .model
        .workspace
        .content
        .design_management
        .bootstrap_for_cell_view(&key, "Sheet 1", [10])
        .expect("first sheet");

    assert_eq!(plan_delete(&state.model, only), SheetDeletePlan::LastSheet);
    let error = delete_sheet(
        &mut state.sheets.delete_sheet,
        &mut state.model,
        &mut state.workbench,
        only,
    )
    .expect_err("the catalog keeps a sheet");
    assert!(error.contains("last sheet"), "{error}");
}

#[test]
fn moving_a_sheet_publishes_the_whole_order() {
    let (mut state, first, second) = two_sheet_state();

    move_sheet(&mut state.model, &mut state.workbench, second, 0).expect("reorder publishes");

    let entries = sheet_entries(&state);
    assert_eq!(entries[0].id, second);
    assert_eq!(entries[1].id, first);
    assert_eq!(entries[0].page, 1, "print order follows catalog order");
    assert_eq!(entries[1].page, 2);
}

/// What the open sheet's block letters for `field`.
fn lettered(state: &AppState, field: DrawingSheetTitleFieldId) -> String {
    let sheet = state.model.active_drawing_sheet();
    state
        .model
        .title_block_fields(&sheet)
        .into_iter()
        .find(|lettered| lettered.id == field)
        .map(|lettered| lettered.value)
        .unwrap_or_default()
}

/// A sheet's own value for `field`, as the catalog keeps it.
fn own_value(state: &AppState, id: SheetId, field: DrawingSheetTitleFieldId) -> String {
    let key = state
        .model
        .workspace
        .content
        .active_schematic_reference()
        .key();
    state
        .model
        .workspace
        .content
        .design_management
        .sheet_catalog(&key)
        .and_then(|catalog| catalog.find(id))
        .map(|sheet| sheet.page_format().title_block.fields[&field].value.clone())
        .expect("the sheet is in the catalog")
}

/// A signer's name applied to all sheets becomes the project's: every sheet
/// letters it, a sheet added afterwards too, until a sheet types its own,
/// which stands on that sheet alone.
#[test]
fn a_projects_created_by_shows_on_every_sheet_until_a_sheet_overrides_it() {
    let (mut state, first, second) = two_sheet_state();
    let created_by = DrawingSheetTitleFieldId::DrawnBy;
    for edit in [
        DrawingSheetEdit::TitleField(created_by, "J. Whitfield".to_owned()),
        DrawingSheetEdit::ApplyToAllSheets(created_by, "J. Whitfield".to_owned()),
    ] {
        apply_drawing_sheet_edit(&mut state, edit).unwrap();
    }
    assert_eq!(lettered(&state, created_by), "J. Whitfield");
    assert_eq!(own_value(&state, first, created_by), "");

    activate_sheet(
        &mut state.model,
        &mut state.workbench,
        &mut *state.design,
        second,
    )
    .unwrap();
    assert_eq!(lettered(&state, created_by), "J. Whitfield");
    apply_drawing_sheet_edit(
        &mut state,
        DrawingSheetEdit::TitleField(created_by, "A. Checker".to_owned()),
    )
    .unwrap();
    assert_eq!(lettered(&state, created_by), "A. Checker");

    activate_sheet(
        &mut state.model,
        &mut state.workbench,
        &mut *state.design,
        first,
    )
    .unwrap();
    assert_eq!(lettered(&state, created_by), "J. Whitfield");
    new_sheet(&mut state.model, &mut state.workbench, &mut *state.design).unwrap();
    assert_eq!(
        lettered(&state, created_by),
        "J. Whitfield",
        "a sheet added afterwards"
    );
}

/// Apply to all sheets writes one sheet's value onto every sheet of the
/// drawing, and one undo takes it off them all.
#[test]
fn apply_to_all_sheets_letters_a_value_on_every_sheet_in_one_undo_step() {
    let (mut state, first, second) = two_sheet_state();
    let document_type = DrawingSheetTitleFieldId::DocumentType;
    apply_drawing_sheet_edit(
        &mut state,
        DrawingSheetEdit::ApplyToAllSheets(document_type, "Wiring diagram".to_owned()),
    )
    .unwrap();
    assert_eq!(own_value(&state, first, document_type), "Wiring diagram");
    assert_eq!(own_value(&state, second, document_type), "Wiring diagram");

    assert!(state.undo_project_design().unwrap().is_some());
    assert_eq!(own_value(&state, first, document_type), "");
    assert_eq!(own_value(&state, second, document_type), "");
}

/// Duplicate sheet puts a copy of the sheet, drawing and all, after it as
/// the next free `Sheet N` and enters it. The copy stands where the original
/// does, under fresh identities, and one undo takes the sheet and its copy
/// away together.
#[test]
fn duplicate_sheet_copies_the_drawing_as_one_undo_step_and_numbers_the_new_sheet() {
    let (mut state, first, second) = two_sheet_state();
    let key = state
        .model
        .workspace
        .content
        .active_schematic_reference()
        .key();
    let on_sheet = |state: &AppState, id: SheetId| {
        let catalog = state
            .model
            .workspace
            .content
            .design_management
            .sheet_catalog(&key)
            .expect("sheet catalog");
        let objects = catalog.objects_on_sheet(id).collect::<Vec<_>>();
        state
            .model
            .schematic
            .document()
            .components
            .iter()
            .filter(|component| objects.contains(&component.id))
            .map(|component| (component.id, component.kind, component.pos))
            .collect::<Vec<_>>()
    };

    duplicate_sheet(
        &mut state.model,
        &mut state.workbench,
        &mut *state.design,
        Some(first),
    )
    .expect("the duplicate publishes");

    let entries = sheet_entries(&state);
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        ["Sheet 1", "Sheet 3", "Sheet 2"]
    );
    assert_eq!(entries[0].id, first);
    assert_eq!(entries[2].id, second);
    let copy = entries[1].id;
    assert_eq!(active_sheet_id(&state), Some(copy));
    let copied = on_sheet(&state, copy);
    assert_eq!(copied.len(), 1, "{copied:?}");
    let (copied_id, component_type, pos) = copied[0];
    assert_ne!(copied_id, 10);
    assert_eq!(component_type, ComponentType::Resistor);
    assert_eq!(pos, Point::new(10, 10));
    assert_eq!(
        on_sheet(&state, first),
        [(10, ComponentType::Resistor, Point::new(10, 10))]
    );

    state
        .undo_project_design()
        .expect("one guarded transaction");
    assert_eq!(sheet_entries(&state).len(), 2);
    assert_eq!(state.model.schematic.document().components.len(), 2);
    assert_eq!(active_sheet_id(&state), Some(first));

    state.redo_project_design().expect("the duplicate redoes");
    assert_eq!(sheet_entries(&state).len(), 3);
    assert_eq!(active_sheet_id(&state), Some(copy));
    assert_eq!(on_sheet(&state, copy), copied);
}

/// An off-sheet connector letters the page and zone of each partner on
/// another sheet, and the zone is the one the status bar reads with the
/// pointer on that partner. Names join as the netlister joins them, without
/// regard to case; a connector with no partner elsewhere letters nothing.
#[test]
fn an_off_sheet_connector_names_its_partners_sheet_and_zone() {
    let (mut state, first, second) = two_sheet_state();
    let key = state
        .model
        .workspace
        .content
        .active_schematic_reference()
        .key();
    let on_first = Point::new(10, 30);
    let on_second = Point::new(600, 300);
    state.model.schematic.document_mut_for_test().net_labels = vec![
        NetLabel::off_sheet(30, on_first, "CLK", CrossSheetPortDirection::Output),
        NetLabel::off_sheet(40, on_second, "clk", CrossSheetPortDirection::Input),
        NetLabel::off_sheet(
            50,
            Point::new(10, 60),
            "DATA",
            CrossSheetPortDirection::Output,
        ),
    ];
    let catalog = state
        .model
        .workspace
        .content
        .design_management
        .sheet_catalog_mut(&key)
        .expect("sheet catalog");
    catalog
        .assign_objects(catalog.revision(), first, [30, 50])
        .expect("first sheet assignment");
    catalog
        .assign_objects(catalog.revision(), second, [40])
        .expect("second sheet assignment");
    let zone_read_at = |state: &AppState, point: Point| {
        let status = state
            .model
            .active_drawing_sheet()
            .cursor_status(f64::from(point.x), f64::from(point.y));
        status
            .split(" zone ")
            .nth(1)
            .unwrap_or_else(|| panic!("a zone in {status:?}"))
            .to_owned()
    };
    let first_zone = zone_read_at(&state, on_first);

    let references = state.model.off_sheet_partner_references();
    assert_eq!(references.get(&30).map(String::as_str), Some("p2 B4"));
    assert_eq!(references.get(&50), None, "DATA has no partner");
    assert_eq!(references.len(), 1, "{references:?}");

    activate_sheet(
        &mut state.model,
        &mut state.workbench,
        &mut *state.design,
        second,
    )
    .expect("the second sheet opens");
    assert_eq!(zone_read_at(&state, on_second), "B4");
    let references = state.model.off_sheet_partner_references();
    assert_eq!(
        references.get(&40).map(String::as_str),
        Some(format!("p1 {first_zone}").as_str())
    );
    assert_eq!(references.len(), 1, "{references:?}");
}

/// Sheet, Duplicate sheet copies the sheet in view: the copy follows it as
/// the next free sheet and becomes the sheet in view.
#[test]
fn the_duplicate_sheet_command_copies_the_sheet_in_view() {
    use rspice_app_sheets::workbench::sheets::commands::SheetsCommand;

    let mut app = crate::workbench::RSpiceApp::test_instance();
    app.state.open_project_session();
    let (first, second) = two_sheets_on(&mut app.state);

    app.execute_command_key(SheetsCommand::DuplicateSheet.key());

    let entries = sheet_entries(&app.state);
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].id, first);
    assert_eq!(entries[2].id, second);
    assert_eq!(active_sheet_id(&app.state), Some(entries[1].id));
    assert_eq!(entries[1].name, "Sheet 3");
}
