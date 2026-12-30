//! Creating a hierarchy block through the whole application: its commit is undone and
//! redone as one step of the project's design history.

use crate::workbench::app_state::AppState;
use rspice_app_design::workbench::app::dialogs::hierarchy::create::*;
use rspice_app_state::state::CellViewRef;
use rspice_app_state::state::{ComponentType, Point, SymbolDocument};

#[test]
fn commit_publishes_synchronized_cell_and_exact_project_history() {
    let mut state = AppState::default();
    let r1 = state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::origin());
    let r2 = state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(80, 0));
    state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(160, 0));
    state
        .model
        .schematic
        .add_wire(vec![Point::new(20, 0), Point::new(60, 0)]);
    state
        .model
        .schematic
        .add_wire(vec![Point::new(100, 0), Point::new(140, 0)]);
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(r1);
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(r2);
    let parent_ref = state.model.workspace.content.active_view.clone();
    let library_name = parent_ref.library.clone();

    open_create_hierarchy_dialog(&mut state.design.create_hierarchy, &mut state.model);
    assert!(state.design.create_hierarchy.open);
    let child = state.design.create_hierarchy.cell_name.clone();
    state.design.create_hierarchy.descend = true;
    commit_create_hierarchy(
        &mut state.design.create_hierarchy,
        &mut state.design.symbol,
        &mut state.model,
        &state.workbench,
    )
    .expect("transaction commits");

    let target_ref = CellViewRef::new(&library_name, &child, "schematic");
    assert_eq!(state.model.workspace.content.active_view, target_ref);
    let target_cell = state
        .model
        .library_manager
        .get_library(&library_name)
        .and_then(|library| library.get_cell(&child))
        .expect("target cell");
    let symbol_view = target_cell.get_view("symbol").expect("symbol view");
    assert_eq!(
        symbol_view.metadata.get("generated").map(String::as_str),
        Some("ports")
    );
    let symbol = SymbolDocument::load_from_view(symbol_view).expect("generated symbol");
    assert_eq!(
        symbol.pins.len(),
        state.model.schematic.interface_ports().len()
    );
    assert!(
        state
            .model
            .workspace
            .content
            .schematic_buffers
            .get(&parent_ref.key())
            .expect("parent buffer")
            .document()
            .components
            .iter()
            .any(|component| component.kind == ComponentType::CellInstance)
    );

    state
        .model
        .library_manager
        .get_library_mut(&library_name)
        .and_then(|library| library.get_cell_mut(&child))
        .expect("target cell")
        .views
        .values_mut()
        .for_each(|view| {
            view.modified = false;
            view.saved_at = Some(1);
            view.file_path = Some("project.rspice".into());
        });
    state.model.schematic.session.is_dirty = false;
    assert!(
        state.model.can_undo_project_design(),
        "saving must not disable undo"
    );
    assert_eq!(
        state.undo_project_design().expect("undo"),
        Some("create hierarchical cell".to_owned())
    );
    assert_eq!(state.model.workspace.content.active_view, parent_ref);
    assert!(
        state
            .model
            .library_manager
            .get_library(&library_name)
            .and_then(|library| library.get_cell(&child))
            .is_none()
    );
    assert!(state.model.can_redo_project_design());
    assert_eq!(
        state.redo_project_design().expect("redo"),
        Some("create hierarchical cell".to_owned())
    );
    assert_eq!(state.model.workspace.content.active_view, target_ref);
}

/// A drawing of two resistors in series, one of them made a cell of its own
/// with Create, or Create and descend. Answers the drawing and the new cell's
/// schematic.
fn one_resistor_made_a_cell(descend: bool) -> (AppState, CellViewRef, CellViewRef) {
    let mut state = AppState::default();
    let schematic = &mut state.model.schematic;
    let r1 = schematic.add_component(ComponentType::Resistor, Point::origin());
    schematic.add_component(ComponentType::Resistor, Point::new(80, 0));
    schematic.add_wire(vec![Point::new(20, 0), Point::new(60, 0)]);
    schematic.session.editor.selection.select_component(r1);
    let parent = state.model.workspace.content.active_view.clone();

    open_create_hierarchy_dialog(&mut state.design.create_hierarchy, &mut state.model);
    let child = CellViewRef::new(
        &parent.library,
        &state.design.create_hierarchy.cell_name,
        "schematic",
    );
    state.design.create_hierarchy.descend = descend;
    commit_create_hierarchy(
        &mut state.design.create_hierarchy,
        &mut state.design.symbol,
        &mut state.model,
        &state.workbench,
    )
    .expect("the cell is created");
    (state, parent, child)
}

/// Whether the project holds the cell `reference` names.
fn holds_cell(state: &AppState, reference: &CellViewRef) -> bool {
    state
        .model
        .library_manager
        .get_library(&reference.library)
        .is_some_and(|library| library.get_cell(&reference.cell).is_some())
}

/// Create leaves the drawing in front. Its step undoes and redoes there.
#[test]
fn create_without_descending_undoes_and_redoes() {
    let (mut state, parent, child) = one_resistor_made_a_cell(false);
    assert_eq!(state.model.workspace.content.active_view, parent);
    assert_eq!(state.model.schematic.document().components.len(), 2);
    let instances = |state: &AppState| {
        state
            .model
            .schematic
            .document()
            .components
            .iter()
            .filter(|component| component.kind == ComponentType::CellInstance)
            .count()
    };
    assert_eq!(instances(&state), 1);

    assert!(state.undo_project_design().expect("undo").is_some());
    assert!(!holds_cell(&state, &child));
    assert_eq!(state.model.workspace.content.active_view, parent);
    assert_eq!(instances(&state), 0);

    assert!(state.redo_project_design().expect("redo").is_some());
    assert!(holds_cell(&state, &child));
    assert_eq!(state.model.workspace.content.active_view, parent);
    assert_eq!(instances(&state), 1);
}

/// Closing the tab the step opened changes no design, so the step still
/// undoes, and the drawing taken up again in front is still the one it left.
#[test]
fn create_and_descend_undoes_after_the_new_cells_tab_was_closed() {
    let (mut state, parent, child) = one_resistor_made_a_cell(true);
    assert_eq!(state.model.workspace.content.active_view, child);
    state.activate_history_document(&parent, "Test");
    state.sync_active_schematic_to_workspace();
    state.model.workspace.content.close_view(&child);
    assert_eq!(state.model.workspace.content.active_view, parent);

    assert!(
        state.model.can_undo_project_design(),
        "a closed tab is no change of the design"
    );
    assert!(state.undo_project_design().expect("undo").is_some());
    assert!(!holds_cell(&state, &child));
    assert_eq!(state.model.workspace.content.active_view, parent);
    assert!(
        state
            .model
            .schematic
            .document()
            .components
            .iter()
            .all(|component| component.kind == ComponentType::Resistor)
    );
}

#[test]
fn the_new_cell_draws_inside_its_sheet_clear_of_the_frame_and_title_block() {
    let mut state = AppState::default();
    let schematic = &mut state.model.schematic;
    let r1 = schematic.add_component(ComponentType::Resistor, Point::origin());
    let r2 = schematic.add_component(ComponentType::Resistor, Point::new(80, 0));
    schematic.add_component(ComponentType::Resistor, Point::new(160, 0));
    schematic.add_wire(vec![Point::new(20, 0), Point::new(60, 0)]);
    schematic.add_wire(vec![Point::new(100, 0), Point::new(140, 0)]);
    schematic.session.editor.selection.select_component(r1);
    schematic.session.editor.selection.select_component(r2);
    open_create_hierarchy_dialog(&mut state.design.create_hierarchy, &mut state.model);
    state.design.create_hierarchy.descend = true;
    commit_create_hierarchy(
        &mut state.design.create_hierarchy,
        &mut state.design.symbol,
        &mut state.model,
        &state.workbench,
    )
    .expect("transaction commits");

    let (min_x, min_y, max_x, max_y) = state
        .model
        .schematic_symbol_context()
        .content_bounds(state.model.schematic.document())
        .expect("the new cell draws its parts and ports");
    let sheet = state.model.active_drawing_sheet().geometry;
    let area = sheet.drawing_area;
    assert!(
        f64::from(min_x) > area.min_x
            && f64::from(min_y) > area.min_y
            && f64::from(max_x) < area.max_x
            && f64::from(max_y) < area.max_y,
        "the drawing ({min_x}, {min_y})..({max_x}, {max_y}) stands inside the frame {area:?}"
    );
    if let Some(block) = sheet.title_block {
        assert!(
            f64::from(max_x) < block.min_x || f64::from(max_y) < block.min_y,
            "the drawing stays clear of the title block {block:?}"
        );
    }
}

/// The tab of a block names where the block stands. It follows the block into
/// another block and back again on Undo, and shows the cell alone while the
/// instance it was opened through is deleted.
#[test]
fn a_blocks_tab_follows_the_block_into_another_block_and_back() {
    let mut state = AppState::default();
    let schematic = &mut state.model.schematic;
    let r1 = schematic.add_component(ComponentType::Resistor, Point::origin());
    let r2 = schematic.add_component(ComponentType::Resistor, Point::new(80, 0));
    schematic.add_component(ComponentType::Resistor, Point::new(160, 0));
    schematic.add_wire(vec![Point::new(20, 0), Point::new(60, 0)]);
    schematic.add_wire(vec![Point::new(100, 0), Point::new(140, 0)]);
    schematic.session.editor.selection.select_component(r1);
    schematic.session.editor.selection.select_component(r2);
    let top = state.model.workspace.content.active_view.clone();
    let create = |state: &mut AppState, name: &str, descend: bool| {
        open_create_hierarchy_dialog(&mut state.design.create_hierarchy, &mut state.model);
        state.design.create_hierarchy.cell_name = name.to_owned();
        state.design.create_hierarchy.descend = descend;
        commit_create_hierarchy(
            &mut state.design.create_hierarchy,
            &mut state.design.symbol,
            &mut state.model,
            &state.workbench,
        )
        .unwrap_or_else(|refusal| panic!("{name}: {refusal}"));
        state.sync_active_schematic_to_workspace();
        CellViewRef::new(&top.library, name, "schematic")
    };
    let block = |state: &AppState| {
        let components = &state.model.schematic.document().components;
        let placed = (components.iter()).find(|part| part.kind == ComponentType::CellInstance);
        placed
            .map(|part| (part.id, part.name.clone()))
            .expect("the block is placed")
    };
    let path_of = |state: &mut AppState, view: &CellViewRef| {
        state.open_workspace_view(view.clone());
        let occurrence = state.model.workspace.content.active_occurrence_or_root();
        assert_eq!(occurrence.terminal_master(), view);
        (
            occurrence.root.clone(),
            occurrence.instance_path().to_string(),
        )
    };

    let pair = create(&mut state, "pair", true);
    state.open_workspace_view(top.clone());
    let (id, inner) = block(&state);
    assert_eq!(
        path_of(&mut state, &pair),
        (top.clone(), format!("/{inner}"))
    );

    state.open_workspace_view(top.clone());
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(id);
    let wrap = create(&mut state, "wrap", false);
    let (id, outer) = block(&state);
    let inside = (top.clone(), format!("/{outer}/{inner}"));
    assert_eq!(path_of(&mut state, &pair), inside);
    let masters = state.model.workspace.content.hierarchy_stack.clone();
    assert_eq!(masters, [top.clone(), wrap, pair.clone()]);

    // With the block deleted the tab is the cell alone, until Undo.
    state.open_workspace_view(top.clone());
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(id);
    assert!(state.model.schematic.delete_selection());
    assert_eq!(path_of(&mut state, &pair), (pair.clone(), "/".to_owned()));
    state.open_workspace_view(top.clone());
    assert!(state.model.schematic.undo());
    assert_eq!(path_of(&mut state, &pair), inside);

    state.open_workspace_view(top.clone());
    let undone = state
        .undo_project_design()
        .expect("the block is taken apart");
    assert!(undone.is_some());
    assert_eq!(path_of(&mut state, &pair), (top, format!("/{inner}")));
}
