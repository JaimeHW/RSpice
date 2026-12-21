//! The Variables page driven a frame at a time with real input: a variable is
//! added in a row of its own, a refused name stays on its cell, the row's menu
//! deletes a variable, Sweep puts one on an axis of Corners & sweeps, Find
//! in design selects the parts that read one, and Export writes every
//! variable to the file the reader picks.

use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect, pos2, vec2};
use rspice_ui_kit::raster::HeadlessContext as _;

use super::stage::show_on_stage;
use crate::workbench::{AppState, RSpiceApp};
use rspice_app_state::state::{DesignVariable, DesignVariableQuantity, SimulationPage};
use rspice_simulation_contract::run_set::AxisTarget;

/// The page on a stage, its controls found by the names they announce.
struct Page {
    ctx: egui::Context,
    app: RSpiceApp,
    controls: Vec<(String, Rect)>,
}

impl Page {
    fn open(seed: impl FnOnce(&mut AppState)) -> Self {
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut app = RSpiceApp::test_instance();
        app.state.simulate.simulation_page = SimulationPage::Variables;
        seed(&mut app.state);
        let mut page = Self {
            ctx,
            app,
            controls: Vec::new(),
        };
        // Twice: the first pass builds the fonts the second lays out with.
        page.pass(Vec::new());
        page.pass(Vec::new());
        page
    }

    fn pass(&mut self, events: Vec<Event>) {
        let app = &mut self.app;
        let output = self.ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1600.0, 900.0))),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(ctx, |ui| show_on_stage(ui, app));
            },
        );
        self.controls = output
            .platform_output
            .accesskit_update
            .map(|update| {
                update
                    .nodes
                    .iter()
                    .filter_map(|(_, node)| {
                        let label = node.label()?.to_owned();
                        let bounds = node.bounds()?;
                        Some((
                            label,
                            Rect::from_min_max(
                                pos2(bounds.x0 as f32, bounds.y0 as f32),
                                pos2(bounds.x1 as f32, bounds.y1 as f32),
                            ),
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default();
    }

    fn labels(&self) -> Vec<&str> {
        self.controls
            .iter()
            .map(|(label, _)| label.as_str())
            .collect()
    }

    /// Press the one control announcing exactly `label`, then settle.
    fn press(&mut self, label: &str) {
        let hits = self
            .controls
            .iter()
            .filter(|(announced, _)| announced == label)
            .map(|(_, rect)| *rect)
            .collect::<Vec<_>>();
        assert_eq!(
            hits.len(),
            1,
            "expected one control announcing {label:?}; the page announces {:#?}",
            self.labels()
        );
        let at = hits[0].center();
        self.pass(vec![
            Event::PointerMoved(at),
            Event::PointerButton {
                pos: at,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::default(),
            },
            Event::PointerButton {
                pos: at,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::default(),
            },
        ]);
        self.pass(Vec::new());
    }

    fn type_text(&mut self, text: &str) {
        self.pass(vec![Event::Text(text.to_owned())]);
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) {
        self.pass(vec![Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }]);
        self.pass(Vec::new());
    }

    fn announces(&self, words: &str) -> bool {
        self.controls.iter().any(|(label, _)| label.contains(words))
    }

    /// The plan's variables, as (name, value).
    fn variables(&self) -> Vec<(String, String)> {
        let model = &self.app.state.model;
        let plan = model
            .sim_setup
            .stable_analysis_plan()
            .expect("the test instance has a stable plan")
            .id();
        model
            .workspace
            .content
            .plan_data(plan)
            .map(|payload| {
                payload
                    .design_variables
                    .iter()
                    .map(|variable| (variable.name.clone(), variable.expression.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// A variable `name` with the value `value`, added through the store.
fn seed(state: &mut AppState, name: &str, value: &str) {
    let plan = state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("the test instance has a stable plan")
        .id();
    let variable = DesignVariable::new(
        name,
        value,
        DesignVariableQuantity::Dimensionless,
        "",
        None,
        false,
    )
    .expect("a valid variable");
    state
        .model
        .workspace
        .content
        .add_design_variable(plan, variable)
        .expect("the plan accepts it");
}

fn pair(name: &str, value: &str) -> (String, String) {
    (name.to_owned(), value.to_owned())
}

/// Add variable appends a row with its name open; Enter moves to its value,
/// and Enter there adds the variable. No dialog opens on the way.
#[test]
fn add_variable_opens_a_row_on_its_name_and_lands_on_its_value() {
    let mut page = Page::open(|state| seed(state, "W1", "4u"));

    page.press("Add variable");
    page.type_text("RL");
    page.key(Key::Enter, Modifiers::NONE);
    assert_eq!(
        page.variables(),
        [pair("W1", "4u")],
        "a name alone is not yet a variable"
    );
    page.type_text("10k");
    page.key(Key::Enter, Modifiers::NONE);

    assert_eq!(page.variables(), [pair("W1", "4u"), pair("RL", "10k")]);
    assert_eq!(
        page.app.state.simulate.selected_design_variable.as_deref(),
        Some("RL")
    );
    assert!(
        page.app.state.simulate.simulation_workflow.is_none(),
        "adding a variable opens no dialog"
    );
}

/// A name another variable holds is refused on the new row's cell, with the
/// reason; Escape lets the row go.
#[test]
fn a_taken_name_is_refused_on_the_new_rows_cell() {
    let mut page = Page::open(|state| seed(state, "W1", "4u"));

    page.press("Add variable");
    page.type_text("w1");
    page.key(Key::Enter, Modifiers::NONE);

    assert_eq!(page.variables(), [pair("W1", "4u")]);
    assert!(
        page.announces("w1 is taken by another variable."),
        "the row says why its name was refused: {:#?}",
        page.labels()
    );

    page.press("Edit Name: w1");
    page.key(Key::Escape, Modifiers::NONE);
    assert!(
        !page.announces("Edit Name: w1"),
        "Escape lets the new row go: {:#?}",
        page.labels()
    );
    assert_eq!(page.variables(), [pair("W1", "4u")]);
}

/// The row's menu, raised from the keyboard, deletes the row's variable.
#[test]
fn the_rows_menu_deletes_its_variable() {
    let mut page = Page::open(|state| {
        seed(state, "W1", "4u");
        seed(state, "W2", "8u");
    });

    // A click opens W1's name; Escape closes it and hands the table the
    // keyboard, on W1's row.
    page.press("Edit Name: W1");
    page.key(Key::Escape, Modifiers::NONE);
    page.key(Key::F10, Modifiers::SHIFT);
    page.press("Delete Del");

    assert_eq!(page.variables(), [pair("W2", "8u")]);
}

/// Sweep on the bar puts the selected variable on an axis and opens Corners &
/// sweeps on that axis.
#[test]
fn sweep_on_the_bar_opens_corners_and_sweeps_on_the_new_axis() {
    let mut page = Page::open(|state| {
        seed(state, "W1", "4u");
        state.simulate.selected_design_variable = Some("W1".to_owned());
    });

    page.press("Sweep\u{2026}");

    let state = &page.app.state;
    let axis = state
        .model
        .sim_setup
        .run_set
        .dimensions
        .iter()
        .find(|axis| {
            axis.target
                == AxisTarget::Variable {
                    name: Some("W1".to_owned()),
                }
        })
        .expect("the run set gains an axis on W1");
    assert_eq!(state.simulate.simulation_page, SimulationPage::RunSet);
    assert_eq!(
        state.simulate.selected_run_set_dimension.as_deref(),
        Some(axis.id.as_str())
    );
}

/// Find in design on the bar selects the parts whose values read the
/// selected variable; with no variable selected it is greyed, and pressed it
/// says why on the status line.
#[test]
fn find_in_design_on_the_bar_selects_the_parts_that_read_the_variable() {
    use rspice_app_state::state::{Component, ComponentType, Point};

    let mut page = Page::open(|state| {
        seed(state, "W1", "4u");
        state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .push(
                Component::new(901, ComponentType::Resistor, Point::origin())
                    .with_name_value("R3", "{W1*2}"),
            );
    });
    let found = |page: &Page| {
        page.app
            .state
            .model
            .schematic
            .session
            .editor
            .selection
            .has_component(901)
    };

    page.press("Find in design");
    assert_eq!(
        page.app.state.prompt_text().map(str::trim),
        Some("Select a variable first.")
    );
    assert!(!found(&page), "a greyed Find in design selects nothing");

    page.app.state.simulate.selected_design_variable = Some("W1".to_owned());
    page.pass(Vec::new());
    page.press("Find in design");
    assert!(found(&page), "R3 reads W1");
}

/// Export… writes every variable to the file the reader picks, in the columns
/// Import… reads.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn export_writes_every_variable_to_the_picked_file() {
    use rspice_app_services::io::file_exchange::{ScriptedChoice, script_next_choice};

    let directory =
        std::env::temp_dir().join(format!("rspice-variables-export-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("the scratch directory is made");
    let sheet = directory.join("variables.csv");
    let mut page = Page::open(|state| {
        seed(state, "W1", "4u");
        seed(state, "W2", "2*W1");
    });

    script_next_choice(ScriptedChoice::Chose(sheet.clone()));
    page.press("Export\u{2026}");
    let written = std::fs::read_to_string(&sheet);
    std::fs::remove_dir_all(&directory).ok();

    assert_eq!(
        written.expect("the sheet is written"),
        "name,quantity,value,minimum,maximum,tunable,description,scope\r\n\
         W1,Dimensionless,4u,,,no,,this test\r\n\
         W2,Dimensionless,2*W1,,,no,,this test\r\n"
    );
}
