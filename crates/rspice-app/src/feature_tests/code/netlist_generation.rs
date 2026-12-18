//! A failed generation drawn through the application's context.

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
