//! The Generated netlist through the application's frames: the deck Run
//! runs, built away from the frame for the design the test simulates, and
//! a failed build stated once.

use crate::workbench::RSpiceApp;
use rspice_app_code::workbench::surfaces::netlist::generation::refresh_generated_artifact;
use rspice_app_state::diagnostics::{LogSeverity, LogSource};
use rspice_app_state::state::{ComponentType, LibraryCellInstance, Point};

/// A deck that cannot be written is built once per set of inputs, its
/// failure is recorded once, and the page states the generator's own
/// reason even with the Console's ring full.
///
/// The page used to recover that reason by reading the log entries a
/// build had added. Once the ring held its capacity, the count it skipped
/// past never grew, so it found nothing and the page said only that
/// generation had failed — while the build ran, and wrote its failure
/// again, every frame.
#[test]
fn a_failed_generation_states_its_reason_with_a_full_ring_and_is_not_rebuilt() {
    let mut app = RSpiceApp::test_instance();
    let mut absent = LibraryCellInstance::new("work", "absent", "schematic");
    absent.terminal_order = vec!["a".to_owned(), "b".to_owned()];
    app.state
        .model
        .schematic
        .add_library_cell_component(Point::new(100, 0), absent);
    app.state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(0, 0));
    for index in 0..10_000 {
        app.state.model.log_buffer.log(
            LogSeverity::Info,
            LogSource::Studio,
            format!("line {index}"),
        );
    }

    refresh_generated_artifact(&mut crate::workbench::features::cx(&mut app));
    let error = app
        .state
        .model
        .netlist_artifacts
        .generation_error
        .clone()
        .expect("the failure is stated on the page");
    let newest = app
        .state
        .model
        .log_buffer
        .entries()
        .last()
        .expect("the failure is recorded")
        .clone();
    assert_eq!(newest.severity, LogSeverity::Error);
    assert_eq!(
        newest.message,
        format!("Netlist generation failed: {error}"),
        "the page states the generator's own reason, which the Console records"
    );
    let recorded = app.state.model.log_buffer.revision();

    for _ in 0..3 {
        refresh_generated_artifact(&mut crate::workbench::features::cx(&mut app));
    }
    assert_eq!(
        app.state.model.log_buffer.revision(),
        recorded,
        "the same inputs are neither rebuilt nor reported again"
    );
    assert_eq!(
        app.state
            .model
            .netlist_artifacts
            .generation_error
            .as_deref(),
        Some(error.as_str())
    );
}

/// The Netlist page's deck once the build it starts away from the frame has
/// answered: the page opened, the build waited out, and the frame that
/// publishes it drawn.
fn built_page(app: &mut RSpiceApp) -> String {
    use crate::workbench::app::veriloga_design_tests::{DESKTOP, frame, themed_context};
    app.state.code.generated.inline = false;
    app.state
        .workbench
        .activate(rspice_app_state::workbench::workspace::Workspace::Netlist);
    let ctx = themed_context();
    frame(&ctx, app, DESKTOP);
    app.state.code.generated.wait_for_generated_deck();
    frame(&ctx, app, DESKTOP);
    assert!(
        !app.state.code.generated.under_way(),
        "the frame after the build publishes it"
    );
    app.state.model.netlist_artifacts.generated_source.clone()
}

/// The opamp example, whose test runs a transient, in an open project.
fn opamp_app() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    rspice_app_state::workbench::examples::load_example(
        "Opamp Inverting Amplifier",
        &mut app.state.model.schematic,
    );
    app.state.sync_active_schematic_to_workspace();
    app
}

/// The Generated netlist is the deck File ▸ Export ▸ Netlist
/// writes and Run runs: with the plan's analyses and options, built away
/// from the frame.
#[test]
fn the_generated_netlist_is_the_deck_export_writes() {
    let mut app = opamp_app();
    let shown = built_page(&mut app);
    let exported =
        rspice_app_runs::simulation::controller::SimulationController::prepare_design_netlist_for_export(
            &app.state.model,
        )
        .expect("the design exports")
        .netlist;
    assert_eq!(shown, exported, "the page shows the deck Export writes");
    let cards = |prefix: &str| {
        shown
            .lines()
            .filter(|line| line.to_ascii_lowercase().starts_with(prefix))
            .count()
    };
    assert_eq!(cards(".tran"), 1, "the plan's transient:\n{shown}");
    assert_ne!(cards(".option"), 0, "the test's options:\n{shown}");
}

/// The page refuses what Run refuses, in Run's sentence: a transient
/// whose stop time is not a time has no card to write.
#[test]
fn the_generated_netlist_refuses_what_run_refuses() {
    let mut app = opamp_app();
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("the plan resolves");
    let transient = plan.instances()[0].id();
    plan.edit(transient, |draft| {
        if let rspice_simulation_contract::analysis_draft::AnalysisDraft::Transient(setup) = draft {
            "abc".clone_into(&mut setup.stop);
        }
    })
    .expect("the draft takes the text");
    let shown = built_page(&mut app);
    assert!(shown.is_empty(), "nothing is built: {shown}");
    let stated = app
        .state
        .model
        .netlist_artifacts
        .generation_error
        .clone()
        .expect("the page states the refusal");

    let mut user = crate::workbench::app::veriloga_flow_tests::User::new(app);
    let refusal = super::netlist_export::run_refusals(&mut user)
        .into_iter()
        .find(|blocker| blocker.check == "Analyses")
        .expect("Run refuses the stop time");
    let headline = refusal.headline.expect("Run heads the refusal");
    let mut required = refusal.required.chars();
    let required = required
        .next()
        .map(|first| first.to_lowercase().chain(required).collect::<String>())
        .unwrap_or_default();
    assert_eq!(
        stated,
        format!("{headline}; {required}."),
        "in Run's sentence"
    );
}

/// The page netlists the design the test simulates, never the drawing open
/// in Design: an empty cell open there does not stop the test's top from
/// building, and a test whose design is an empty cell builds nothing while
/// the full top is open.
#[test]
fn the_generated_netlist_follows_the_tests_design_not_the_open_drawing() {
    use crate::workbench::examples::hierarchy_reference::{SCHEMATIC_VIEW, USER_LIBRARY};
    use rspice_app_state::state::{CellViewRef, PlanRootRefusal};
    let reference = crate::workbench::examples::hierarchy_reference::build();
    let mut app = RSpiceApp::test_instance();
    app.state = reference.state;
    let blank = CellViewRef::new(USER_LIBRARY, "blank", SCHEMATIC_VIEW);
    let mut cell = rspice_app_state::state::Cell::new("blank");
    cell.add_view(rspice_app_state::state::View::new(
        SCHEMATIC_VIEW,
        rspice_app_state::state::ViewType::Schematic,
    ));
    app.state
        .model
        .library_manager
        .edit_library(USER_LIBRARY)
        .expect("the project library")
        .add_cell(cell);
    app.state.open_workspace_view(blank.clone());
    assert!(app.state.model.schematic.document().components.is_empty());

    let shown = built_page(&mut app);
    assert!(
        shown.lines().any(|line| line.starts_with("X1 ")),
        "the test's top is built with an empty cell open:\n{shown}"
    );
    assert_eq!(app.state.model.netlist_artifacts.generation_error, None);

    app.state.open_workspace_view(reference.top.clone());
    let mut catalog = (*app.state.model.workspace.content.configuration_sets).clone();
    let marked = catalog
        .active_configuration_id()
        .expect("one is used for runs");
    let mut definition = catalog
        .find(marked)
        .expect("the marked configuration")
        .definition()
        .clone();
    "Blank".clone_into(&mut definition.name);
    definition.root = blank;
    definition.overrides.clear();
    let id = catalog.create(definition).expect("the configuration holds");
    catalog.activate(id).expect("runs use it");
    app.state
        .model
        .workspace
        .content
        .replace_configuration_sets(catalog)
        .expect("the catalog publishes");
    let published = app.state.model.netlist_artifacts.generated_input_digest;
    built_page(&mut app);
    assert_eq!(
        app.state.model.plan_root_refusal(),
        Some(PlanRootRefusal::NoParts {
            cell: "blank".to_owned()
        })
    );
    assert!(
        app.state.model.netlist_artifacts.generation_error.is_some(),
        "the page states why nothing is built"
    );
    assert_eq!(
        app.state.model.netlist_artifacts.generated_input_digest, published,
        "nothing new is published for an empty design"
    );
}

/// A build the reader's edit overtakes is let go: only the build for the
/// design as it stands is published, and the history never keeps the one
/// overtaken.
#[test]
fn a_build_an_edit_overtakes_is_not_shown() {
    use crate::workbench::app::veriloga_design_tests::{DESKTOP, frame, themed_context};
    let reference = crate::workbench::examples::hierarchy_reference::build();
    let mut app = RSpiceApp::test_instance();
    app.state = reference.state;
    app.state.code.generated.inline = false;
    app.state
        .workbench
        .activate(rspice_app_state::workbench::workspace::Workspace::Netlist);
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    app.state.code.generated.wait_for_generated_deck();
    frame(&ctx, &mut app, DESKTOP);
    // The build for the first note starts, and the second note is written
    // while it is under way: no frame lies between them for it to land in.
    set_note(&mut app, 9_403, ".nodeset v(out)=1");
    rspice_app_code::workbench::surfaces::netlist::generation::refresh_generated_artifact(
        &mut crate::workbench::features::cx(&mut app),
    );
    assert!(
        app.state.code.generated.under_way(),
        "the first build is under way"
    );
    set_note(&mut app, 9_403, ".nodeset v(out)=2");
    frame(&ctx, &mut app, DESKTOP);
    app.state.code.generated.wait_for_generated_deck();
    frame(&ctx, &mut app, DESKTOP);
    let shown = &app.state.model.netlist_artifacts.generated_source;
    assert!(shown.contains(".nodeset v(out)=2"), "{shown}");
    assert!(!shown.contains("v(out)=1"), "{shown}");
    assert!(
        app.state
            .code
            .netlist
            .generated_history
            .iter()
            .all(|kept| !kept.source().contains("v(out)=1")),
        "the history never keeps the build the edit overtook"
    );
}

/// Put SPICE directive note `id` holding `text` on the open schematic, in
/// place of any note `id` there.
fn set_note(app: &mut RSpiceApp, id: u64, text: &str) {
    let notes = &mut app
        .state
        .model
        .schematic
        .document_mut_for_test()
        .design_notes;
    notes.retain(|note| note.id != id);
    notes.push(
        rspice_app_state::state::DesignNote::new(
            id,
            Point::new(400, 400),
            rspice_app_state::state::DesignNoteKind::SpiceDirective,
            text,
        )
        .expect("a directive the netlist takes"),
    );
    app.state.sync_active_schematic_to_workspace();
}

/// The generated netlist on the Netlist workspace holds the design's SPICE
/// directive notes, and the next frame after a note is edited shows the
/// edit: notes are generator input like the rest of the schematic.
#[test]
fn the_generated_netlist_shows_the_designs_notes_and_follows_their_edit() {
    use crate::workbench::app::veriloga_design_tests::{DESKTOP, frame, themed_context};
    use rspice_app_code::workbench::code::commands::SourceCommand;

    const NOTE: u64 = 9_401;
    let reference = crate::workbench::examples::hierarchy_reference::build();
    let mut app = RSpiceApp::test_instance();
    app.state = reference.state;
    let block = |line: &str| {
        format!(
            "* SPICE directive note {NOTE} ({})\n{line}\n* End of SPICE directive note {NOTE}\n",
            reference.top.display_path()
        )
    };
    set_note(&mut app, NOTE, ".nodeset v(out)=1");
    app.execute_command_key(SourceCommand::GenerateNetlist.key());
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    frame(&ctx, &mut app, DESKTOP);
    let shown = app.state.model.simulation.source.netlist_content.clone();
    assert_eq!(
        shown, app.state.model.netlist_artifacts.generated_source,
        "the editor holds the generated netlist"
    );
    assert!(shown.contains(&block(".nodeset v(out)=1")), "{shown}");

    set_note(&mut app, NOTE, ".nodeset v(out)=2");
    frame(&ctx, &mut app, DESKTOP);
    frame(&ctx, &mut app, DESKTOP);
    let shown = app.state.model.simulation.source.netlist_content.clone();
    assert!(shown.contains(&block(".nodeset v(out)=2")), "{shown}");
    assert!(!shown.contains("v(out)=1"), "{shown}");
}

/// Compare generated revisions opens its dialog on the build before the
/// one shown: the last the page kept as the design changed.
#[test]
fn compare_generated_revisions_opens_on_the_build_before_the_one_shown() {
    use crate::workbench::app::veriloga_design_tests::{DESKTOP, frame, themed_context};
    use rspice_app_code::workbench::code::commands::SourceCommand;
    use rspice_app_workbench::workbench::framework::command_registry::CommandAvailability;

    let reference = crate::workbench::examples::hierarchy_reference::build();
    let mut app = RSpiceApp::test_instance();
    app.state = reference.state;
    let ctx = themed_context();
    let build = |app: &mut RSpiceApp, nodeset: &str| {
        set_note(app, 9_402, &format!(".nodeset v(out)={nodeset}"));
        frame(&ctx, app, DESKTOP);
        frame(&ctx, app, DESKTOP);
    };
    build(&mut app, "1");
    app.execute_command_key(SourceCommand::GenerateNetlist.key());
    build(&mut app, "2");
    build(&mut app, "3");
    let history = app.state.code.netlist.generated_history.len();
    assert_eq!(history, 2, "the builds of 1 and 2 are kept");
    assert_eq!(
        app.command_availability(SourceCommand::CompareGeneratedRevisions.key()),
        CommandAvailability::Available
    );

    app.execute_command_key(SourceCommand::CompareGeneratedRevisions.key());
    frame(&ctx, &mut app, DESKTOP);

    let dialog = &app.state.code.netlist.comparison_dialog;
    assert!(dialog.open, "the dialog is on screen");
    assert_eq!(dialog.selected_history_index, history - 1);
    let kept = app.state.code.netlist.generated_history[history - 1].source();
    assert!(kept.contains(".nodeset v(out)=2"), "{kept}");
}
