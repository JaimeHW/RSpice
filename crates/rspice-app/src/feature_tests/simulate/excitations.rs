//! The Stimuli page over the open test's whole design, not one sheet: the
//! sources its configuration reaches, what the test drives each with, and
//! the library's account of which tests choose a stimulus.

use super::clicks::{DESKTOP, Studio, click_events};
use super::page_contracts::render_with;
use crate::workbench::RSpiceApp;
use egui::vec2;
use rspice_app_state::product::SimulationPlanId;
use rspice_app_state::state::stimulus_library::definition::{StimulusDefinition, StimulusId};
use rspice_app_state::state::{ComponentType, SimulationPage};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_simulation_contract::design_configuration::DesignConfiguration;
use rspice_ui_kit::raster::HeadlessContext as _;

/// Give the fixture project one more schematic master: the library cell view,
/// and the content the projection will materialize for it.
fn add_master(app: &mut RSpiceApp, cell: &str, schematic: rspice_app_state::state::SchematicState) {
    use rspice_app_state::state::{CellViewRef, Library, View, ViewType};

    if app
        .state
        .model
        .library_manager
        .get_library("work")
        .is_none()
    {
        app.state
            .model
            .library_manager
            .add_library(Library::new("work"));
    }
    let owner = app
        .state
        .model
        .library_manager
        .get_library_mut("work")
        .expect("the fixture library exists");
    let target = owner.get_or_create_cell(cell);
    if target.get_view("schematic").is_none() {
        target.add_view(View::new("schematic", ViewType::Schematic));
    }
    app.state
        .model
        .workspace
        .insert_schematic_editor(CellViewRef::new("work", cell, "schematic").key(), schematic);
}

/// One component of the fixture design, under the name the deck carries.
fn seeded(
    id: u64,
    kind: rspice_app_state::state::ComponentType,
    name: &str,
    params: &str,
) -> rspice_app_state::state::Component {
    let mut component = rspice_app_state::state::Component::new(
        id,
        kind,
        rspice_app_state::state::Point::new(60, 60),
    );
    component.name = name.to_owned();
    component.params = params.to_owned();
    component
}

/// A root placing one supply and two instances of a master that places a sine
/// source and an RF port.
pub(super) fn hierarchical_excitations(app: &mut RSpiceApp) {
    use rspice_app_state::state::{ComponentType, LibraryCellInstance, Point};

    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(seeded(801, ComponentType::VoltageSource, "VDD", "dc=5"));
    for (id, name) in [(802, "XA"), (803, "XB")] {
        let mut instance = rspice_app_state::state::Component::new(
            id,
            ComponentType::CellInstance,
            Point::new(80, 80),
        )
        .with_library_cell(LibraryCellInstance::new("work", "afe", "schematic"));
        instance.name = name.to_owned();
        app.state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .push(instance);
    }
    app.state.sync_active_schematic_to_workspace();

    let mut child = rspice_app_state::state::SchematicState::default();
    child.document_mut_for_test().components.push(seeded(
        811,
        ComponentType::VoltageSourceSin,
        "V1",
        "freq=1k",
    ));
    child.document_mut_for_test().components.push(seeded(
        812,
        ComponentType::RfPort,
        "P1",
        "port=1 z0=50",
    ));
    add_master(app, "afe", child);
}

/// The page that answers what drives this circuit answers about the whole
/// design.
///
/// It read the editor's buffer, so the root of every hierarchical design was
/// told it places nothing but its own supplies — while the run drove every
/// source drawn below it, and the eyebrow counted the wrong number above a
/// table that listed none of them. The Occurrence column is what tells the two
/// rows one drawn source becomes apart.
#[test]
fn the_excitations_page_states_every_occurrence_the_run_drives_a_source_at() {
    let rendered = render_with(
        SimulationPage::Excitations,
        1200.0,
        hierarchical_excitations,
    );

    assert_eq!(
        rendered
            .lines()
            .filter(|line| line.trim() == "Occurrence")
            .count(),
        1,
        "the one head over both bands names the column that qualifies a reference:\n{rendered}"
    );
    for occurrence in ["/XA", "/XB"] {
        assert_eq!(
            rendered
                .lines()
                .filter(|line| line.trim() == occurrence)
                .count(),
            2,
            "{occurrence} reaches one source and one RF port, and each is a row:\n{rendered}"
        );
    }
    assert!(
        rendered.contains("port number 1 shared"),
        "one port drawn once and reached twice claims one index of one matrix:\n{rendered}"
    );
}

/// An instance the top cell places names that cell, rather than a lone
/// `/` or an empty cell.
///
/// An empty cell in a ledger reads as a value the page failed to find, and a
/// lone `/` read as a glitch; the name says which cell the row stands in.
#[test]
fn a_root_placed_excitation_states_the_root_rather_than_an_empty_cell() {
    let rendered = render_with(
        SimulationPage::Excitations,
        1200.0,
        hierarchical_excitations,
    );
    let rows: Vec<&str> = rendered.lines().collect();
    let reference = rows
        .iter()
        .position(|line| line.trim() == "VDD")
        .expect("the root supply is listed");

    let top = rendered_top_cell();
    assert_eq!(
        rows[reference + 2].trim(),
        top,
        "reference, kind, then the occurrence:\n{rendered}"
    );
}

/// The name of the cell the fixture design's top is.
fn rendered_top_cell() -> String {
    RSpiceApp::test_instance()
        .state
        .model
        .workspace
        .content
        .simulation_root_reference()
        .cell
}

/// A source that follows no stimulus says its own fields drive it, in
/// words, and nothing in front of them.
#[test]
fn a_source_no_stimulus_drives_reads_as_drawn() {
    let rendered = render_with(
        SimulationPage::Excitations,
        1200.0,
        hierarchical_excitations,
    );

    assert!(
        rendered.lines().any(|line| line.trim() == "As drawn"),
        "the supply's Driven by cell:\n{rendered}"
    );
    assert!(
        !rendered.contains("\u{2014} \u{b7} As drawn"),
        "no dash stands in front of the words:\n{rendered}"
    );
}

/// The RC lowpass in a project, its drive drawn as a 1 V DC source, with
/// `vin_chirp`, a 1 kHz sine, in the library; with the drive's component id
/// and the chirp's id.
fn rc_with_chirp() -> (RSpiceApp, u64, StimulusId) {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    rspice_app_state::workbench::examples::load_example(
        "RC Lowpass Filter",
        &mut app.state.model.schematic,
    );
    let drive = app
        .state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.name == "VIN")
        .expect("the drive");
    drive.kind = ComponentType::VoltageSource;
    drive.value = "1".to_owned();
    drive.params.clear();
    let vin = drive.id;
    app.state.sync_active_schematic_to_workspace();
    let mut chirp =
        StimulusDefinition::new("vin_chirp", ComponentType::VoltageSourceSin).expect("a stimulus");
    chirp.params = "vo=0 va=1 freq=1k".to_owned();
    let id = chirp.id();
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(chirp)
        .expect("the library takes it");
    (app, vin, id)
}

/// The deck File ▸ Export ▸ Netlist writes for the open test.
fn exported_deck(app: &RSpiceApp) -> String {
    rspice_app_runs::simulation::controller::SimulationController::prepare_design_netlist_for_export(&app.state.model)
        .expect("the deck exports")
        .netlist
}

/// The drive's line, and the comment saying what drives it.
fn drive_lines(deck: &str) -> Vec<String> {
    deck.lines()
        .filter(|line| {
            let upper = line.to_ascii_uppercase();
            upper.starts_with("VIN ") || upper.starts_with("* VIN ")
        })
        .map(str::to_owned)
        .collect()
}

/// The open test.
fn open_test(app: &RSpiceApp) -> Option<SimulationPlanId> {
    app.state.model.active_plan_revision().map(|(test, _)| test)
}

/// Picked in a row's Driven by cell, a stimulus drives that source in this
/// test's deck and in no other test's, and the drawing is left as drawn.
#[test]
fn a_stimulus_picked_in_a_rows_driven_by_cell_drives_that_test_only() {
    let (mut app, vin, _) = rc_with_chirp();
    let drawn = drive_lines(&exported_deck(&app));
    let chooser = open_test(&app).expect("a test is open");
    let other = app
        .state
        .model
        .duplicate_test(chooser, "Drawn")
        .expect("the test duplicates");
    app.state
        .model
        .open_test(chooser)
        .expect("the first test opens");

    let mut studio = Studio::open(app, SimulationPage::Excitations, DESKTOP);
    studio.app.state.workbench.activate(Workspace::Simulate);
    studio.pass(Vec::new());
    studio.click(|label| label.starts_with("Edit Driven by"));
    studio.click(|label| label == "vin_chirp");

    let chosen = drive_lines(&exported_deck(&studio.app));
    assert!(
        chosen
            .iter()
            .any(|line| line.starts_with("VIN ") && line.to_ascii_uppercase().contains("SIN(")),
        "{chosen:?}"
    );
    assert_eq!(
        studio
            .app
            .state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == vin)
            .map(|component| (component.kind, component.follows)),
        Some((ComponentType::VoltageSource, None)),
        "the drawing is left as drawn"
    );
    studio
        .app
        .state
        .model
        .open_test(other)
        .expect("the other test opens");
    assert_eq!(drive_lines(&exported_deck(&studio.app)), drawn);
}

/// Three rows selected together take one stimulus in one step of Undo.
#[test]
fn a_stimulus_assigned_to_three_selected_rows_is_one_step_of_undo() {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    for (id, name) in [(901, "VA"), (902, "VB"), (903, "VC")] {
        app.state
            .model
            .schematic
            .document_mut_for_test()
            .components
            .push(seeded(id, ComponentType::VoltageSource, name, "dc=1"));
    }
    app.state.sync_active_schematic_to_workspace();
    let ramp = StimulusDefinition::new("rail_ramp", ComponentType::VoltageSourcePulse)
        .expect("a stimulus");
    app.state
        .model
        .workspace
        .content
        .stimulus_library
        .insert(ramp)
        .expect("the library takes it");

    let mut studio = Studio::open(app, SimulationPage::Excitations, DESKTOP);
    studio.app.state.workbench.activate(Workspace::Simulate);
    studio.pass(Vec::new());
    // The row is the widest control that announces the reference.
    let row = studio
        .controls
        .iter()
        .filter(|(label, _)| label.contains("VA"))
        .map(|(_, rect)| *rect)
        .max_by(|a, b| a.width().total_cmp(&b.width()))
        .expect("the first source's row")
        .left_center()
        + vec2(24.0, 0.0);
    studio.send(click_events(row));
    studio.press(egui::Key::ArrowDown, egui::Modifiers::SHIFT);
    studio.press(egui::Key::ArrowDown, egui::Modifiers::SHIFT);
    let test = open_test(&studio.app);
    assert_eq!(studio.app.state.simulate.stimuli.selected(test).len(), 3);

    studio.click(|label| label == "Assign stimulus\u{2026}");
    studio.click(|label| label == "rail_ramp");
    assert_eq!(studio.app.state.model.open_test_choices().len(), 3);

    assert!(matches!(
        studio.app.state.model.undo_simulation_setup(),
        Some(Ok(_))
    ));
    assert!(
        studio.app.state.model.open_test_choices().is_empty(),
        "one Undo takes back all three"
    );
}

/// A test that runs another configuration lists that configuration's
/// sources, not the drawing open in the editor.
#[test]
fn a_test_running_another_configuration_lists_that_configurations_sources() {
    fn with_bench(app: &mut RSpiceApp) -> rspice_app_state::state::ConfigurationSetId {
        use rspice_app_state::state::{
            CellViewRef, ConfigurationBlackBoxPolicy, ConfigurationModelProfile,
            ConfigurationSetDefinition, SchematicState, UnresolvedBindingPolicy,
        };

        hierarchical_excitations(app);
        let mut bench = SchematicState::default();
        bench.document_mut_for_test().components.push(seeded(
            821,
            ComponentType::VoltageSource,
            "VREF",
            "dc=1.2",
        ));
        add_master(app, "bench", bench);
        let mut catalog = (*app.state.model.workspace.content.configuration_sets).clone();
        let id = catalog
            .create(ConfigurationSetDefinition {
                name: "Bench".to_owned(),
                root: CellViewRef::new("work", "bench", "schematic"),
                dut_path: "/".to_owned(),
                executable_view_policy: vec!["schematic".to_owned()],
                stop_views: Vec::new(),
                unresolved_policy: UnresolvedBindingPolicy::BlockNetlist,
                black_box_policy: ConfigurationBlackBoxPolicy::MaterializedSourceBoundariesOnly,
                overrides: Vec::new(),
                cell_bindings: Vec::new(),
                model_profile: ConfigurationModelProfile::ProjectRunSetSections,
                owner: "Stimuli test".to_owned(),
            })
            .expect("the configuration holds");
        catalog.deactivate().expect("runs keep the default");
        app.state
            .model
            .workspace
            .content
            .replace_configuration_sets(catalog)
            .expect("the catalog publishes");
        id
    }

    let drawn = render_with(SimulationPage::Excitations, 1200.0, |app| {
        with_bench(app);
    });
    let benched = render_with(SimulationPage::Excitations, 1200.0, |app| {
        let id = with_bench(app);
        let mut setup = app.state.model.sim_setup.clone();
        setup.design_configuration = DesignConfiguration::Named(id);
        setup
            .commit_active_plan_configuration_change("The test runs Bench.".to_owned())
            .expect("the test takes the configuration");
        app.state.model.sim_setup = setup;
    });

    let lists =
        |rendered: &str, reference: &str| rendered.lines().any(|line| line.trim() == reference);
    assert!(lists(&drawn, "VDD") && !lists(&drawn, "VREF"), "{drawn}");
    assert!(
        lists(&benched, "VREF") && !lists(&benched, "VDD"),
        "{benched}"
    );
}

/// A source drawn inside a cell the testbench places is driven as that cell
/// draws it, and its row says which cell that is.
#[test]
fn a_source_drawn_in_a_placed_cell_reads_drawn_in_that_cell() {
    let rendered = render_with(
        SimulationPage::Excitations,
        1200.0,
        hierarchical_excitations,
    );

    assert_eq!(
        rendered.matches("drawn in afe").count(),
        2,
        "V1 under XA and under XB:\n{rendered}"
    );
}

/// The library's Used by names a test that drives a source with the
/// stimulus, though another test is open, and its Show opens that test on
/// its Stimuli page.
#[test]
fn the_library_names_a_test_that_chooses_the_stimulus_and_shows_it() {
    let (mut app, vin, chirp) = rc_with_chirp();
    let chooser = open_test(&app).expect("a test is open");
    app.state
        .model
        .choose_test_stimulus(vin, chirp)
        .expect("the test chooses the chirp");
    let name = app
        .state
        .model
        .sim_setup
        .plan_name(chooser)
        .expect("the test has a name")
        .as_str()
        .to_owned();
    app.state
        .model
        .duplicate_test(chooser, "Drawn")
        .expect("the test duplicates");
    app.state
        .model
        .clear_test_stimulus(vin)
        .expect("the copy drives VIN as drawn");
    app.state.workbench.activate(Workspace::Stimulus);
    app.state.design.selected_stimulus_definition = Some("vin_chirp".to_owned());

    let ctx = egui::Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    ctx.enable_accesskit();
    let pass = |app: &mut RSpiceApp, events: Vec<egui::Event>| {
        let output = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    vec2(300.0, 1_600.0),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    rspice_app_design::workbench::design::inspector::stimulus::show(
                        ui,
                        &mut app.design_cx(),
                    );
                });
            },
        );
        output
            .platform_output
            .accesskit_update
            .map(|update| {
                update
                    .nodes
                    .iter()
                    .filter_map(|(_, node)| {
                        // A control announces a label; a run of words, its
                        // value.
                        let bounds = node.bounds()?;
                        Some((
                            node.label().or_else(|| node.value())?.to_owned(),
                            egui::Rect::from_min_max(
                                egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                                egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                            ),
                        ))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    pass(&mut app, Vec::new());
    let published = pass(&mut app, Vec::new());

    let sentence = format!("Test '{name}' drives VIN with this stimulus.");
    assert!(
        published.iter().any(|(label, _)| *label == sentence),
        "{published:?}"
    );
    let show = published
        .iter()
        .find(|(label, _)| label == "Show")
        .map(|(_, rect)| rect.center())
        .expect("the test's Show");
    pass(&mut app, click_events(show));
    app.after_contribution();

    assert_eq!(open_test(&app), Some(chooser));
    assert_eq!(app.state.workbench.workspace, Workspace::Simulate);
    assert_eq!(
        app.state.simulate.simulation_page,
        SimulationPage::Excitations
    );
}
