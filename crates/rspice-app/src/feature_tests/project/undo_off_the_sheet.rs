//! Undo and Redo where no sheet is on screen, and in Design with a newer
//! change of the project: what is offered is what is taken, and no step
//! changes a sheet that cannot be seen.

#![cfg(not(target_arch = "wasm32"))]

use crate::workbench::RSpiceApp;
use rspice_app_state::state::{ComponentType, Point};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::{CommandAvailability, ids};
use rspice_app_workbench::workbench::framework::host::Host;

/// The reference project with nothing to undo yet.
fn reference_project() -> RSpiceApp {
    let mut app = super::configuration_editing::page_app();
    app.state.model.schematic.clear_undo_history();
    app.state.model.clear_project_design_history();
    app
}

fn parts(app: &RSpiceApp) -> usize {
    app.state.model.schematic.document().components.len()
}

fn configurations(app: &RSpiceApp) -> Vec<String> {
    let catalog = &app.state.model.workspace.content.configuration_sets;
    let names = catalog.configurations().iter();
    names.map(|held| held.name().to_owned()).collect()
}

fn place_a_resistor(app: &mut RSpiceApp) {
    let schematic = &mut app.state.model.schematic;
    schematic.begin_operation("place resistor");
    schematic.add_component(ComponentType::Resistor, Point::new(400, 400));
    assert!(schematic.end_operation());
}

/// Make the configuration `name`, as the Project page does.
fn add_a_configuration(app: &mut RSpiceApp, name: &str) {
    let mut catalog = (*app.state.model.workspace.content.configuration_sets).clone();
    let used = catalog.active_configuration_id().expect("one runs use");
    let mut definition = catalog.find(used).expect("held").definition().clone();
    definition.name = name.to_owned();
    catalog.create(definition).expect("a new name");
    catalog.activate(used).expect("still held");
    app.state
        .model
        .publish_configuration_sets(catalog, format!("create configuration {name}"))
        .expect("an open project");
}

/// Press the key of `command` in `workspace`. It must do something exactly
/// where the command is offered there; the reason it is not is returned.
fn press(app: &mut RSpiceApp, workspace: Workspace, undo: bool) -> Option<String> {
    app.state.workbench.workspace = workspace;
    let key = if undo { ids::UNDO } else { ids::REDO };
    let offered = app.command_availability(key);
    let before = (parts(app), configurations(app));
    app.execute_command_key(key);
    let changed = (parts(app), configurations(app)) != before;
    assert_eq!(
        changed,
        offered.is_available(),
        "{workspace:?}: {offered:?}"
    );
    match offered {
        CommandAvailability::Disabled(reason) => Some(reason.to_owned()),
        _ => None,
    }
}

/// The places that show no sheet and take the project's steps.
const AWAY: [Workspace; 3] = [Workspace::Project, Workspace::Models, Workspace::Netlist];

/// An edit of the sheet newer than the project's own change leaves Undo
/// nothing to take away from the sheet: it says where the change was made,
/// and reaches the older one only once that is undone in Design.
#[test]
fn the_project_page_never_changes_a_sheet() {
    for away in AWAY {
        let mut app = reference_project();
        let held = configurations(&app);
        let drawn = parts(&app);
        add_a_configuration(&mut app, "Sign-off");
        place_a_resistor(&mut app);
        let cell = app.state.model.workspace.content.active_view.cell.clone();

        let reason = press(&mut app, away, true).expect("the sheet's edit is the newer");
        assert_eq!(
            reason,
            format!("The newest change was made to the schematic of {cell}. Undo it in Design.")
        );
        assert_eq!(parts(&app), drawn + 1, "{away:?} keeps the resistor");
        assert_eq!(configurations(&app).len(), held.len() + 1);

        assert_eq!(press(&mut app, Workspace::Design, true), None);
        assert_eq!(parts(&app), drawn);
        assert_eq!(press(&mut app, away, true), None);
        assert_eq!(configurations(&app), held, "{away:?} takes its own");

        let reason = press(&mut app, away, true).expect("nothing is left");
        assert_eq!(reason, "nothing to undo");
    }
}

/// Undo and Redo are offered exactly where the key does something, whichever
/// page is in front, through a sequence that leaves the sheet's step and the
/// project's the newest in turn.
#[test]
fn undo_and_redo_are_offered_exactly_where_the_key_acts() {
    for away in AWAY {
        for sheet_first in [true, false] {
            let mut app = reference_project();
            for sheet in [sheet_first, !sheet_first, sheet_first] {
                if sheet {
                    place_a_resistor(&mut app);
                } else {
                    let name = format!("Corner {}", configurations(&app).len());
                    add_a_configuration(&mut app, &name);
                }
            }
            for undo in [true, false] {
                for _ in 0..4 {
                    press(&mut app, away, undo);
                    press(&mut app, Workspace::Design, undo);
                }
            }
        }
    }
}

/// In Design the newest step is taken, the project's too. The Edit menu names
/// it, and once it is taken a notice says what it was, because nothing on the
/// sheet shows it.
#[test]
fn the_edit_menu_in_design_names_a_change_of_the_project() {
    let mut app = reference_project();
    app.state.workbench.workspace = Workspace::Design;
    place_a_resistor(&mut app);
    assert_eq!(Host::menu_label(&app, ids::UNDO), "Undo place resistor");

    add_a_configuration(&mut app, "Sign-off");
    assert_eq!(
        Host::menu_label(&app, ids::UNDO),
        "Undo create configuration Sign-off"
    );
    app.execute_command_key(ids::UNDO);
    assert_eq!(
        app.state.prompt_text(),
        Some("Undo took back \u{201c}create configuration Sign-off\u{201d}.")
    );
    assert_eq!(Host::menu_label(&app, ids::UNDO), "Undo place resistor");
    assert_eq!(
        Host::menu_label(&app, ids::REDO),
        "Redo create configuration Sign-off"
    );
    app.execute_command_key(ids::REDO);
    assert_eq!(
        app.state.prompt_text(),
        Some("Redo put back \u{201c}create configuration Sign-off\u{201d}.")
    );
}
