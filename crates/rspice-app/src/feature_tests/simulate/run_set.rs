//! What the Corners & sweeps page promises, read off the frame it draws: the
//! axes it declares, every point they make, how many of those run, a value
//! that does not read kept on its row, and a row's values edited in the
//! values editor its Values cell opens.

use rspice_simulation_contract::run_set::{
    AxisTarget, RangeSpacing, RunSetAction, RunSetCompositionMode, RunSetDimensionKind,
    RunSetState, WrittenValues, dispatch,
};

use super::page_contracts::render_with;
use crate::feature_tests::replay::{Control, PRIMARY, Replay, only};
use egui::accesskit::Role;
use rspice_app_state::state::SimulationPage;
use rspice_app_state::workbench::workspace::Workspace;

/// Give the test instance the model file `models` of three sections, `ss`,
/// `tt` and `ff`, which every test reads: the file its model-section row
/// steps.
pub(super) fn sectioned_models(app: &mut crate::workbench::RSpiceApp) {
    let name = app
        .state
        .model
        .model_library_manager
        .load_library_bytes(
            "models.lib",
            b".lib ss\n.model dx d(is=1e-15)\n.endl ss\n\
              .lib tt\n.model dx d(is=1e-14)\n.endl tt\n\
              .lib ff\n.model dx d(is=1e-13)\n.endl ff\n"
                .to_vec(),
            None,
        )
        .expect("the sectioned file reads");
    assert_eq!(name, "models", "the row's file");
}

/// Switch on the model-section, supply and temperature axes: 27 points.
fn three_axes(app: &mut crate::workbench::RSpiceApp) {
    sectioned_models(app);
    for dimension in &mut app.state.model.sim_setup.run_set.dimensions {
        dimension.enabled = matches!(
            dimension.kind(),
            RunSetDimensionKind::ModelSection
                | RunSetDimensionKind::Supply
                | RunSetDimensionKind::Temperature
        );
    }
}

/// Every axis is a row, and the band counts every point they make.
#[test]
fn the_page_lists_every_axis_and_counts_every_point() {
    let rendered = render_with(SimulationPage::RunSet, 1600.0, three_axes);
    for fragment in [
        "Model sections",
        "Supply voltage",
        "Temperature",
        "Points",
        "27 of 27 on",
    ] {
        assert!(
            rendered.contains(fragment),
            "the page omitted {fragment:?}:\n{rendered}"
        );
    }
}

/// A value a project holds that does not read stays on screen, on the row
/// that holds it. Dropping it would leave the reader with an error about a
/// value they could no longer see.
#[test]
fn a_value_that_does_not_read_stays_on_its_row() {
    let rendered = render_with(SimulationPage::RunSet, 1600.0, |app| {
        let held = &mut app.state.model.sim_setup.run_set.dimensions[2];
        let mut stored = rspice_simulation_contract::run_set::RunSetDimension::new(
            held.id.clone(),
            held.kind(),
            &["-40", "warm", "125"],
        );
        stored.name.clone_from(&held.name);
        stored.target = held.target.clone();
        stored.enabled = true;
        *held = stored;
    });
    assert!(
        rendered.contains("-40, warm, 125"),
        "the invalid value stays visible as written:\n{rendered}"
    );
    assert!(
        !rendered.contains("RUNSET-"),
        "a stable code belongs to the log, not to the page:\n{rendered}"
    );
}

/// Switching an axis off moves the band's count and the point table
/// together: both read one declaration.
#[test]
fn switching_an_axis_off_moves_the_count_with_the_points() {
    let rendered = render_with(SimulationPage::RunSet, 1600.0, |app| {
        three_axes(app);
        let id = app.state.model.sim_setup.run_set.dimensions[1].id.clone();
        dispatch(
            &mut app.state.model.sim_setup.run_set,
            RunSetAction::SetEnabled { id, enabled: false },
        );
    });
    assert!(
        rendered.contains("9 of 9 on"),
        "3 process × 3 temperature is nine points:\n{rendered}"
    );
}

/// A cleared point is still listed, and not counted as running.
#[test]
fn a_cleared_point_is_listed_and_not_counted() {
    let rendered = render_with(SimulationPage::RunSet, 1600.0, |app| {
        three_axes(app);
        let state = &mut app.state.model.sim_setup.run_set;
        let key = rspice_simulation_contract::run_set::compose(state).expect("the axes expand")[0]
            .point_key();
        dispatch(
            state,
            RunSetAction::SwitchPoints {
                keys: vec![key],
                on: false,
            },
        );
    });
    assert!(
        rendered.contains("26 of 27 on"),
        "the cleared point is one of the 27 and does not run:\n{rendered}"
    );
}

/// The supply and the temperature paired, the supply's row holding
/// `supply`, one value a line; the process section switched off.
fn paired(app: &mut crate::workbench::RSpiceApp, supply: &str) {
    three_axes(app);
    let state = &mut app.state.model.sim_setup.run_set;
    let id = |state: &RunSetState, kind| {
        state
            .enabled_dimension_of(kind)
            .expect("the test instance declares the row")
            .id
            .clone()
    };
    let process = id(state, RunSetDimensionKind::ModelSection);
    let supply_row = id(state, RunSetDimensionKind::Supply);
    let composition = state.composition.with_mode(RunSetCompositionMode::Zipped);
    for action in [
        RunSetAction::SetEnabled {
            id: process,
            enabled: false,
        },
        RunSetAction::SetValues {
            id: supply_row,
            text: supply.to_owned(),
        },
        RunSetAction::SetComposition(composition),
    ] {
        let transaction = dispatch(state, action);
        assert!(transaction.was_adopted(), "{:?}", transaction.refusal);
    }
}

/// Where the frame says `words` as a line of text, which it says once.
fn said_once(controls: &[crate::feature_tests::replay::Control], words: &str) -> egui::Pos2 {
    let said = controls
        .iter()
        .filter(|control| control.role == Role::Label && control.value == words)
        .collect::<Vec<_>>();
    assert_eq!(said.len(), 1, "{words:?} is said once");
    said[0].center
}

/// Paired rows of different lengths make no points. The run set's refusal
/// stands in the shorter row, on its own line, naming both rows, and only
/// there: the Points bar carries none, and the Points table says why it is
/// empty. Given the same number of values, the rows make their points.
#[test]
fn paired_rows_that_do_not_match_are_refused_in_the_shorter_row() {
    let mut replay = run_set_page(|app| paired(app, "0.9\n1.0"));
    let controls = replay.frames(Vec::new());
    let state = &replay.app.state.model.sim_setup.run_set;
    let name = |kind| {
        state
            .enabled_dimension_of(kind)
            .expect("the row is on")
            .name
            .clone()
    };
    let (supply, temperature) = (
        name(RunSetDimensionKind::Supply),
        name(RunSetDimensionKind::Temperature),
    );
    let note = said_once(
        &controls,
        &format!(
            "Error: 2 values, but {supply} is paired with {temperature}, which has 3. Paired \
             rows step together, so give both the same number of values."
        ),
    );
    let row = controls
        .iter()
        .filter(|control| control.role == Role::Row)
        .min_by(|one, other| {
            (one.center.y - note.y)
                .abs()
                .total_cmp(&(other.center.y - note.y).abs())
        })
        .expect("a row stands beside the refusal");
    assert!(
        row.label.contains(&supply)
            && !row.label.contains(&temperature)
            && (row.center.y - note.y).abs() <= 1.0,
        "the refusal stands on the supply's row's line, not {:?} at {}",
        row.label,
        row.center.y
    );
    assert_eq!(
        controls
            .iter()
            .filter(|control| {
                control.label.contains("is paired with") || control.value.contains("is paired with")
            })
            .count(),
        1,
        "the refusal is said once, in its row, and not on the Points bar"
    );
    said_once(&controls, "No points until the paired rows match");
    let names = state
        .paired_rows()
        .iter()
        .map(|row| row.name.clone())
        .collect::<Vec<_>>()
        .join(" and ");
    said_once(
        &controls,
        &format!(
            "{names} step together, one value of each at every point, so no point can be \
             made until they have the same number of values."
        ),
    );

    let rendered = render_with(SimulationPage::RunSet, 1600.0, |app| {
        paired(app, "0.9\n1.0\n1.1");
    });
    assert!(
        rendered.contains("3 of 3 on"),
        "three values a row pair into three points:\n{rendered}"
    );
    for gone in ["is paired with", "No points"] {
        assert!(
            !rendered.contains(gone),
            "rows that match are not refused: {gone:?}\n{rendered}"
        );
    }
}

/// The page states what the axes resolve to and nothing it made up: no
/// execution budgets, no per-task rate card, no "Validate and preview" step,
/// no invalid-value policy, and no modelled duration or storage.
#[test]
fn the_page_states_no_budgets_preview_policy_or_modelled_cost() {
    let rendered = render_with(SimulationPage::RunSet, 1600.0, three_axes);
    for gone in [
        "Execution budgets",
        "Task rate",
        "Validate and preview",
        "Invalid-value policy",
        "preview",
        "MiB",
        "The first 40",
    ] {
        assert!(
            !rendered.contains(gone),
            "the page still states {gone:?}:\n{rendered}"
        );
    }
}

/// The page on its own bar, in a window wide enough for every button of it.
fn run_set_page(seed: impl FnOnce(&mut crate::workbench::RSpiceApp)) -> Replay {
    let mut app = crate::workbench::RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Simulate);
    app.state.simulate.simulation_page = SimulationPage::RunSet;
    seed(&mut app);
    let mut replay = Replay::of(app).sized(egui::vec2(2400.0, 1000.0));
    replay.frames(Vec::new());
    replay.app.state.workbench.prompt = None;
    replay
}

fn said(replay: &Replay) -> String {
    replay
        .app
        .state
        .prompt_text()
        .unwrap_or_default()
        .trim_end_matches('\u{a0}')
        .to_owned()
}

fn row_names(replay: &Replay) -> Vec<String> {
    replay
        .app
        .state
        .model
        .sim_setup
        .run_set
        .dimensions
        .iter()
        .map(|dimension| dimension.name.clone())
        .collect()
}

/// The bar's Row menu moves and copies the selected row; with no row
/// selected it is greyed, and pressed it says why, as a greyed row of it
/// does.
#[test]
fn the_row_menu_moves_and_duplicates_the_selected_row() {
    use rspice_app_state::state::{DesignVariable, DesignVariableQuantity};

    // The parameter row sweeps CLOAD, which its copy reads too.
    let mut replay = run_set_page(|app| {
        let plan = app
            .state
            .model
            .sim_setup
            .stable_analysis_plan()
            .expect("the test instance has a stable plan")
            .id();
        let variable = DesignVariable::new(
            "CLOAD",
            "1p",
            DesignVariableQuantity::Dimensionless,
            "",
            None,
            false,
        )
        .expect("a valid variable");
        app.state
            .model
            .workspace
            .content
            .add_design_variable(plan, variable)
            .expect("the plan accepts it");
    });
    let before = row_names(&replay);
    assert!(
        before.len() > 1,
        "the test instance declares rows: {before:?}"
    );

    replay.click("Row", Role::Button);
    assert_eq!(said(&replay), "Select a row first.");

    let dimensions = &replay.app.state.model.sim_setup.run_set.dimensions;
    let first = dimensions[0].id.clone();
    let parameter = dimensions
        .iter()
        .find(|dimension| dimension.kind() == RunSetDimensionKind::Parameter)
        .map(|dimension| dimension.id.clone())
        .expect("the test instance declares a parameter row");
    replay.app.state.simulate.selected_run_set_dimension = Some(first);
    replay.click("Row", Role::Button);
    replay.click("Move up", Role::Button);
    assert_eq!(said(&replay), "The selected row is already the first.");
    replay.key(egui::Key::Escape, egui::Modifiers::NONE);
    replay.click("Row", Role::Button);
    replay.click("Move down", Role::Button);
    let moved = row_names(&replay);
    assert_eq!([&moved[0], &moved[1]], [&before[1], &before[0]]);

    replay.app.state.simulate.selected_run_set_dimension = Some(parameter);
    replay.click("Row", Role::Button);
    replay.click("Duplicate", Role::Button);
    assert_eq!(
        row_names(&replay).len(),
        before.len() + 1,
        "the status line says {:?}",
        said(&replay)
    );
}

/// The bar's Corner menu copies and deletes the corner whose column holds
/// the selected cell; with no such cell it is greyed, and pressed it says
/// why.
#[test]
fn the_corner_menu_duplicates_and_deletes_the_selected_corner() {
    let mut replay = run_set_page(|app| {
        dispatch(
            &mut app.state.model.sim_setup.run_set,
            RunSetAction::AddCorner {
                name: "slow".to_owned(),
            },
        );
    });
    let corners = |replay: &Replay| -> Vec<String> {
        replay
            .app
            .state
            .model
            .sim_setup
            .run_set
            .corners
            .iter()
            .map(|corner| corner.name.clone())
            .collect()
    };

    replay.click("Corner", Role::Button);
    assert_eq!(said(&replay), "Select a cell in a corner's column first.");

    // A press on the corner's value on the first row selects that cell.
    let controls = replay.frames(Vec::new());
    let head = only(&controls, "slow, column menu", Role::Button).center;
    let row = controls
        .iter()
        .filter(|control| control.role == Role::Row)
        .nth(1)
        .expect("the corners' row and a row under it")
        .center;
    let at = egui::pos2(head.x, row.y);
    let press = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    replay.frames(vec![egui::Event::PointerMoved(at), press(true)]);
    replay.frames(vec![press(false)]);
    replay.key(egui::Key::Escape, egui::Modifiers::NONE);

    replay.click("Corner", Role::Button);
    replay.click("Duplicate", Role::Button);
    assert_eq!(corners(&replay).len(), 2, "{:?}", corners(&replay));
    replay.click("Corner", Role::Button);
    replay.click("Delete", Role::Button);
    let left = corners(&replay);
    assert_eq!(left.len(), 1);
    assert_ne!(left[0], "slow", "the selected corner is the one deleted");
}

/// A right-click on the corners' row under a corner opens that corner's
/// menu, as its head does. The row's own cells hold nothing a command acts
/// on, so a right-click there selects nothing and opens no menu.
#[test]
fn the_corners_row_opens_its_corners_menu_and_selects_nothing_of_its_own() {
    let mut replay = run_set_page(|app| {
        dispatch(
            &mut app.state.model.sim_setup.run_set,
            RunSetAction::AddCorner {
                name: "slow".to_owned(),
            },
        );
    });
    let corners = |replay: &Replay| replay.app.state.model.sim_setup.run_set.corners.len();
    let controls = replay.frames(Vec::new());
    let head = only(&controls, "slow, column menu", Role::Button).center;
    // The corners' row leads the table; its middle is in the Values column.
    let row = controls
        .iter()
        .find(|control| control.role == Role::Row)
        .expect("the corners' row")
        .center;
    let right_click = |replay: &mut Replay, at: egui::Pos2| {
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        replay.frames(vec![egui::Event::PointerMoved(at), button(true)]);
        replay.frames(vec![button(false)])
    };
    let row_selected = |replay: &mut Replay| {
        let _ = rspice_ui_kit::probe::take(replay.ctx());
        replay.frame(Vec::new());
        rspice_ui_kit::probe::take(replay.ctx())
            .into_iter()
            .any(|(key, rect)| key == "table.selected" && rect.y_range().contains(row.y))
    };
    let menu = |shown: &[crate::feature_tests::replay::Control]| {
        shown
            .iter()
            .any(|control| control.label == "Rename" || control.label == "Duplicate")
    };

    let shown = right_click(&mut replay, row);
    assert!(!menu(&shown), "the row's own cells open no menu");
    assert!(
        !row_selected(&mut replay),
        "the row's own cells select nothing"
    );

    let shown = right_click(&mut replay, egui::pos2(head.x, row.y));
    assert!(menu(&shown), "the cell under the corner opens its menu");
    replay.click("Duplicate", Role::Button);
    assert_eq!(corners(&replay), 2, "the menu copied the corner");
}

/// The process, supply and temperature rows switched on, the row of `kind`
/// holding `values`.
fn holding(app: &mut crate::workbench::RSpiceApp, kind: RunSetDimensionKind, values: &str) {
    three_axes(app);
    holding_values(app, kind, values);
}

/// Write `values` to the row of `kind` that is on.
fn holding_values(app: &mut crate::workbench::RSpiceApp, kind: RunSetDimensionKind, values: &str) {
    let state = &mut app.state.model.sim_setup.run_set;
    let id = state
        .enabled_dimension_of(kind)
        .expect("the test instance declares the row")
        .id
        .clone();
    let transaction = dispatch(
        state,
        RunSetAction::SetValues {
            id,
            text: values.to_owned(),
        },
    );
    assert!(transaction.was_adopted(), "{:?}", transaction.refusal);
}

fn written(replay: &Replay, kind: RunSetDimensionKind) -> WrittenValues {
    replay
        .app
        .state
        .model
        .sim_setup
        .run_set
        .enabled_dimension_of(kind)
        .expect("the row is on")
        .written()
        .clone()
}

/// Press the Values cell of the row of `kind`; what the frames after it
/// show.
fn press_values_of(replay: &mut Replay, kind: RunSetDimensionKind) -> Vec<Control> {
    let name = replay
        .app
        .state
        .model
        .sim_setup
        .run_set
        .enabled_dimension_of(kind)
        .expect("the row is on")
        .name
        .clone();
    let controls = replay.frames(Vec::new());
    let row = controls
        .iter()
        .find(|control| {
            control.role == Role::Row && control.label.starts_with(&format!("Row: {name},"))
        })
        .unwrap_or_else(|| panic!("no row of {name}"))
        .center
        .y;
    let cell = controls
        .iter()
        .find(|control| {
            control.role == Role::Button
                && control.label.starts_with("Edit Values: ")
                && (control.center.y - row).abs() < 1.0
        })
        .unwrap_or_else(|| panic!("no Values cell on the row of {name}"))
        .label
        .clone();
    replay.click(&cell, Role::Button)
}

/// A press on a row's values opens the values editor under the cell, the
/// values a row each; a value added there and OK write the row's values as
/// one step of Undo, and the cell shows them as written.
#[test]
fn the_values_cell_opens_the_values_editor_and_ok_writes_the_row() {
    let temperature = RunSetDimensionKind::Temperature;
    let mut replay = run_set_page(|app| holding(app, temperature, "-40, 27, 125"));
    let shown = press_values_of(&mut replay, temperature);
    for (row, value) in ["-40", "27", "125"].into_iter().enumerate() {
        let well = only(&shown, &format!("Temperature {}", row + 1), Role::TextInput);
        assert_eq!(well.value, value, "row {} holds {value}", row + 1);
    }
    only(&shown, "OK", Role::Button);

    replay.click("+ Add value", Role::Button);
    replay.type_text("85");
    let shown = replay.click("OK", Role::Button);
    assert!(
        !shown.iter().any(|control| control.label == "OK"),
        "OK closes the editor"
    );
    assert_eq!(
        written(&replay, temperature),
        WrittenValues::List {
            values: ["-40", "27", "125", "85"].map(str::to_owned).to_vec()
        }
    );
    assert!(
        shown
            .iter()
            .any(|control| control.role == Role::Row && control.label.contains("-40, 27, 125, 85")),
        "the cell shows the values as written"
    );
    replay
        .app
        .state
        .model
        .undo_simulation_setup()
        .expect("there is a step to undo")
        .expect("the step undoes");
    assert_eq!(
        written(&replay, temperature),
        WrittenValues::List {
            values: ["-40", "27", "125"].map(str::to_owned).to_vec()
        },
        "one step of Undo takes the edit back"
    );
}

/// A stepped range opens in the editor as the step it is written with, the
/// values it runs listed read only, and Escape leaves the row as it was.
/// Turned to so many points, linear, OK writes the range in points.
#[test]
fn a_range_opens_as_written_and_escape_leaves_the_row_alone() {
    let supply = RunSetDimensionKind::Supply;
    let stepped = "0.9:1.1:0.1";
    let mut replay = run_set_page(|app| holding(app, supply, stepped));
    let before = written(&replay, supply);
    let shown = press_values_of(&mut replay, supply);
    assert_eq!(only(&shown, "Step", Role::TextInput).value, "0.1");
    for value in ["900m V", "1 V", "1.1 V"] {
        assert!(
            shown
                .iter()
                .any(|control| control.label == value || control.value == value),
            "the range lists {value}: {:?}",
            shown
                .iter()
                .filter(|control| control.value.ends_with(" V"))
                .map(|control| &control.value)
                .collect::<Vec<_>>()
        );
    }
    let shown = replay.key(egui::Key::Escape, egui::Modifiers::NONE);
    assert!(
        !shown.iter().any(|control| control.label == "OK"),
        "Escape closes the editor"
    );
    assert_eq!(written(&replay, supply), before, "Escape writes nothing");

    press_values_of(&mut replay, supply);
    replay.click("Linear", Role::RadioButton);
    replay.click("Points", Role::TextInput);
    replay.key(egui::Key::A, PRIMARY);
    replay.type_text("5");
    replay.click("OK", Role::Button);
    assert_eq!(
        written(&replay, supply),
        WrittenValues::Range {
            start: "0.9".to_owned(),
            stop: "1.1".to_owned(),
            spacing: RangeSpacing::Count { count: 5 },
        }
    );
}

/// A Supply row of several sources has a column for each, with the voltage a
/// point sets it to: the first takes what the row lists and the others keep
/// their ratio to it. A source whose voltage a swept variable gives has no one
/// voltage, and the row keeps its one column.
#[test]
fn a_supply_row_shows_what_each_of_its_sources_is_set_to() {
    use rspice_app_simulate::workbench::surfaces::simulate::page_runset::RunSetFrame;
    use rspice_app_state::state::{Component, ComponentType, Point};

    let columns = |second: &str| {
        let mut app = crate::workbench::RSpiceApp::test_instance();
        let document = app.state.model.schematic.document_mut_for_test();
        for (id, name, volts) in [(804, "VDD", "2"), (805, "VEE", second)] {
            let at = Point::new(40 * i32::try_from(id - 803).unwrap_or(1), 120);
            let mut source = Component::new(id, ComponentType::VoltageSource, at);
            source.name = name.to_owned();
            source.value = volts.to_owned();
            document.components.push(source);
        }
        app.state.sync_active_schematic_to_workspace();
        let state = &mut app.state.model.sim_setup.run_set;
        for dimension in &mut state.dimensions {
            dimension.enabled = dimension.kind() == RunSetDimensionKind::Supply;
            if dimension.enabled {
                dimension.target = AxisTarget::Supply {
                    sources: vec!["VDD".to_owned(), "VEE".to_owned()],
                };
            }
        }
        holding_values(&mut app, RunSetDimensionKind::Supply, "1.8, 2.0");
        let frame = RunSetFrame::resolve(&app.state.model);
        let table = frame.points().expect("the points resolve");
        let heads: Vec<String> = table.axes.iter().map(|axis| axis.name.clone()).collect();
        let rows: Vec<Vec<String>> = table
            .rows
            .iter()
            .map(|row| row.values.iter().map(|value| value.shown()).collect())
            .collect();
        (heads, rows)
    };
    let (heads, rows) = columns("-5");
    assert_eq!(heads, ["VDD", "VEE"]);
    assert_eq!(rows, [["1.8 V", "-4.5 V"], ["2.0 V", "-5 V"]]);
    let (_, rows) = columns("{-VSUP}");
    assert_eq!(rows, [["1.8 V"], ["2.0 V"]]);
}

/// The Source and Supply menus list every source the run reaches, a cell's
/// by its occurrence path, and offer only those a row can set: a source
/// inside a cell, or one with no DC level, is listed with the reason.
#[test]
fn the_source_axis_lists_a_child_cells_source_by_its_path() {
    use rspice_app_simulate::workbench::surfaces::simulate::page_runset::axis_sources;
    use rspice_app_state::state::{Component, ComponentType, Point};

    let mut app = crate::workbench::RSpiceApp::test_instance();
    super::excitations::hierarchical_excitations(&mut app);
    let mut chirp = Component::new(804, ComponentType::VoltageSourceSin, Point::new(40, 120));
    chirp.name = "VIN".to_owned();
    chirp.params = "va=1 freq=1k".to_owned();
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(chirp);
    app.state.sync_active_schematic_to_workspace();

    let cell = app.state.model.plan_root_reference().cell;
    let inside = |path: &str, occurrence: &str| {
        Some(format!(
            "{path} is drawn inside {occurrence}, and a run can set only the sources drawn on {cell}."
        ))
    };
    let listed = axis_sources(&app.state.model);
    assert_eq!(
        listed
            .iter()
            .map(|source| (source.label.as_str(), source.source_refusal.clone()))
            .collect::<Vec<_>>(),
        [
            ("VDD", None),
            (
                "VIN",
                Some("VIN has no DC level for a run to set.".to_owned())
            ),
            ("/XA/V1", inside("/XA/V1", "/XA")),
            ("/XB/V1", inside("/XB/V1", "/XB")),
        ]
    );
    assert_eq!(
        listed[1].supply_refusal.as_deref(),
        Some("VIN is not a DC source, and a supply row scales only a DC source.")
    );
    assert_eq!(
        listed[0].supply_refusal, None,
        "VDD is a supply a row scales"
    );
}
