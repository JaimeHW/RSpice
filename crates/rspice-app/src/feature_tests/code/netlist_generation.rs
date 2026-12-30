//! The Generated netlist through the application's frames: the deck Run
//! runs, built away from the frame for the design the test simulates, and
//! a failed build stated once.

use crate::workbench::RSpiceApp;
use rspice_app_code::workbench::surfaces::netlist::generation::refresh_generated_artifact;
use rspice_app_state::diagnostics::{LogSeverity, LogSource};
use rspice_app_state::state::{ComponentType, LibraryCellInstance, Point};
use rspice_ui_kit::raster::HeadlessContext as _;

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
    let refusal = app
        .state
        .model
        .netlist_artifacts
        .generation_refusal
        .clone()
        .expect("the failure is stated on the page");
    let error = refusal
        .refused_sentence()
        .expect("the build is refused, not empty");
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
        app.state.model.netlist_artifacts.generation_refusal,
        Some(refusal)
    );
}

/// The Netlist page's deck once the build it starts away from the frame has
/// answered: the page opened, the build waited out, and the frame that
/// publishes it drawn.
pub(super) fn built_page(app: &mut RSpiceApp) -> String {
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
pub(super) fn opamp_app() -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    rspice_app_state::workbench::examples::load_example(
        "Opamp Inverting Amplifier",
        &mut app.state.model.schematic,
    );
    app.state.sync_active_schematic_to_workspace();
    app
}

/// Every string one whole frame of `app` painted, one to a line.
fn painted_text(app: &mut RSpiceApp) -> String {
    use crate::workbench::app::veriloga_design_tests::{DESKTOP, frame, themed_context};
    fn collect(shape: &egui::epaint::Shape, text: &mut String) {
        match shape {
            egui::epaint::Shape::Text(shape) => {
                text.push_str(shape.galley.text());
                text.push('\n');
            }
            egui::epaint::Shape::Vec(shapes) => {
                for shape in shapes {
                    collect(shape, text);
                }
            }
            _ => {}
        }
    }
    let output = frame(&themed_context(), app, DESKTOP);
    let mut text = String::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, &mut text);
    }
    text
}

/// Give the test's transient a stop time that is not a time, which Run
/// refuses, and return the stop time it had.
fn unreadable_stop(app: &mut RSpiceApp) -> String {
    set_stop(app, "abc")
}

/// Give the test's transient the stop time `stop`, and return the one it
/// had.
fn set_stop(app: &mut RSpiceApp, stop: &str) -> String {
    let plan = app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("the plan resolves");
    let transient = plan.instances()[0].id();
    let (earlier, _) = plan
        .edit(transient, |draft| match draft {
            rspice_simulation_contract::analysis_draft::AnalysisDraft::Transient(setup) => {
                std::mem::replace(&mut setup.stop, stop.to_owned())
            }
            _ => String::new(),
        })
        .expect("the draft takes the text");
    earlier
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

/// A design never saved reads a file its directive note includes by its
/// full path, as a run of it does: the page's check finds nothing at that
/// line, the deck reads the file, and the deck's outline holds the file as
/// read, with the text the run reads.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn an_unsaved_designs_include_by_full_path_is_read_as_a_run_reads_it() {
    use crate::workbench::app::veriloga_design_tests::{DESKTOP, frame, themed_context};
    let folder = rspice_app_services::workbench::lifecycle::recovery::unique_temp_dir("nl-include");
    std::fs::create_dir_all(&folder).expect("the folder");
    let file = folder.join("params.inc");
    std::fs::write(&file, ".param gain=10\n").expect("the file");
    let mut app = opamp_app();
    assert!(
        app.state.model.schematic.session.current_file.is_none(),
        "the design was never saved"
    );
    set_note(
        &mut app,
        9_403,
        &format!(
            ".include \"{}\"",
            file.display().to_string().replace('\\', "/")
        ),
    );
    let page = built_page(&mut app);
    assert!(page.contains("params.inc"), "{page}");
    let document = app
        .state
        .model
        .netlist_artifacts
        .generated_document
        .as_ref()
        .expect("the deck is built");
    let read = document
        .dependencies()
        .iter()
        .find(|dependency| dependency.requested_locator().ends_with("params.inc"))
        .unwrap_or_else(|| panic!("the outline holds the file: {:?}", document.dependencies()));
    assert_eq!(
        read.source_bytes(),
        Some(".param gain=10\n".as_bytes()),
        "{read:?}"
    );
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    for time in [100.0, 100.5, 101.0] {
        let _ = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, DESKTOP)),
                time: Some(time),
                ..Default::default()
            },
            |ui| {
                app.prepare_frame(ui.ctx());
                app.render_frame_chrome(ui);
                app.render_frame_dialogs(ui.ctx());
            },
        );
    }
    let errors = app
        .state
        .code
        .netlist
        .diagnostics
        .iter()
        .filter(|finding| {
            finding.is_current()
                && finding.severity == rspice_vocabulary::diagnostics::DiagnosticSeverity::Error
        })
        .map(|finding| (finding.line, finding.message.clone()))
        .collect::<Vec<_>>();
    assert!(errors.is_empty(), "{errors:?}");
    let _ = std::fs::remove_dir_all(&folder);
}

/// The deck opens with the design it was written for, by library, cell
/// and view, and holds no bookkeeping: no digest, no configuration id, no
/// count of parts or nets. A configuration the test runs is named on the
/// line after it (plan_configuration's tests read it).
#[test]
fn the_generated_header_names_the_design_and_no_bookkeeping() {
    let mut app = opamp_app();
    let page = built_page(&mut app);
    let root = app.state.model.plan_root_reference();
    assert_eq!(
        page.lines().next(),
        Some(format!("* {}", root.key()).as_str()),
        "{page}"
    );
    for bookkeeping in ["digest", "configuration-set", "Components:", "Nets:"] {
        assert!(
            !page.lines().any(|line| line.contains(bookkeeping)),
            "no line holds {bookkeeping:?}:\n{page}"
        );
    }
}

/// The page refuses what Run refuses, in Run's sentence: a transient
/// whose stop time is not a time has no card to write.
#[test]
fn the_generated_netlist_refuses_what_run_refuses() {
    let mut app = opamp_app();
    unreadable_stop(&mut app);
    let shown = built_page(&mut app);
    assert!(shown.is_empty(), "nothing is built: {shown}");
    let refusal = app.state.model.netlist_artifacts.generation_refusal.clone();
    let [cause] = refusal
        .as_ref()
        .expect("the page states the refusal")
        .causes()
    else {
        panic!("one stop time is one cause: {refusal:?}")
    };
    let stated = cause.observed.clone();
    assert!(cause.remedy.is_some(), "the page offers where to mend it");

    let mut user = crate::workbench::app::veriloga_flow_tests::User::new(app);
    let refusal = super::netlist_export::run_refusals(&mut user)
        .into_iter()
        .find(|blocker| blocker.check == "Analyses")
        .expect("Run refuses the stop time");
    let headline = refusal.headline.expect("Run heads the refusal");
    let required = refusal.required.expect("Run says what to change");
    let mut required = required.chars();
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
/// the full top is open. The page says so, and the deck the top built is
/// let go rather than shown as the empty cell's.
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
    assert_eq!(app.state.model.netlist_artifacts.generation_refusal, None);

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
    let earlier = app
        .state
        .model
        .netlist_artifacts
        .generated_document
        .as_ref()
        .and_then(rspice_app_state::state::NetlistDocument::generated_artifact)
        .map(rspice_app_state::state::GeneratedArtifact::content_digest)
        .expect("the top's deck is built");
    built_page(&mut app);
    assert_eq!(
        app.state.model.plan_root_refusal(),
        Some(PlanRootRefusal::NoParts {
            cell: "blank".to_owned()
        })
    );
    assert_eq!(
        app.state.model.netlist_artifacts.generation_refusal,
        Some(
            rspice_app_state::state::GenerationRefusal::NothingToNetlist {
                cell: "blank".to_owned()
            }
        ),
        "the page states why nothing is built"
    );
    // The deck the design left behind is let go, and kept for Compare.
    assert!(
        app.state
            .model
            .netlist_artifacts
            .generated_document
            .is_none()
    );
    assert_eq!(
        app.state.model.netlist_artifacts.generated_input_digest,
        None
    );
    assert_eq!(
        app.state
            .code
            .netlist
            .generated_history
            .last()
            .map(rspice_app_state::state::GeneratedArtifact::content_digest),
        Some(earlier)
    );
    let painted = painted_text(&mut app);
    let messages = app.state.workbench.messages();
    for expected in [
        messages.format(
            rspice_app_workbench::workbench::localization::MessageId::NetlistNothingToNetlistTitle,
            &[("cell", "blank")],
        ),
        messages
            .text(rspice_app_workbench::workbench::localization::MessageId::NetlistOpenInDesign),
    ] {
        assert!(
            painted.lines().any(|line| line == expected),
            "the page says {expected:?}:\n{painted}"
        );
    }
    assert!(
        !painted.contains("X1 "),
        "the deck the design left behind is not shown as its netlist:\n{painted}"
    );
}

/// With no deck built, the page states why the test's design cannot be
/// built and where that is mended, in Run's words; it no longer offers to
/// open a deck in place of the reason, nor calls the netlist older than the
/// schematic.
#[test]
fn with_no_deck_the_page_states_why_the_design_cannot_be_built() {
    use rspice_app_workbench::workbench::localization::MessageId;
    let mut app = opamp_app();
    unreadable_stop(&mut app);
    assert!(built_page(&mut app).is_empty(), "nothing is built");
    let refusal = app
        .state
        .model
        .netlist_artifacts
        .generation_refusal
        .clone()
        .expect("the build is refused");
    let painted = painted_text(&mut app);
    let messages = app.state.workbench.messages();
    for expected in [
        messages.text(MessageId::NetlistCannotBeBuiltTitle),
        refusal
            .refused_sentence()
            .expect("a refused build's reason"),
        messages.text(MessageId::NetlistShowCause),
    ] {
        assert!(
            painted.lines().any(|line| line == expected),
            "the page says {expected:?}:\n{painted}"
        );
    }
    assert!(
        !painted.contains(&messages.text(MessageId::NetlistEmptyWorkspaceTitle)),
        "{painted}"
    );
    assert!(
        !painted.to_lowercase().contains("older than the schematic"),
        "{painted}"
    );
}

/// A deck built before an edit the design cannot be built after stays on
/// the page with nothing over it: Netlist details say it cannot be built,
/// and Problems states why once, in Run's words, at the Generated netlist,
/// going where it is mended. Run's own check stating the same cause leaves
/// it one finding. No new deck is made from it, for the same reason.
#[test]
fn a_deck_the_design_has_moved_past_says_why_on_problems() {
    use rspice_app_state::state::{
        GenerationRefusal, PreflightIssue, PreflightReport, RefusedCause,
    };
    use rspice_app_state::workbench::app_state::diagnostic_store::{
        DiagnosticLevel, DiagnosticRoute,
    };
    use rspice_app_workbench::workbench::localization::MessageId;
    let mut app = opamp_app();
    let earlier = built_page(&mut app);
    assert!(!earlier.is_empty(), "the opamp builds");
    unreadable_stop(&mut app);
    assert_eq!(built_page(&mut app), earlier, "the earlier deck is kept");
    let refusal = app.state.model.netlist_artifacts.generation_refusal.clone();
    let Some(
        [
            RefusedCause {
                observed,
                required,
                remedy: Some(remedy),
            },
        ],
    ) = refusal.as_ref().map(GenerationRefusal::causes)
    else {
        panic!("the build is refused, with a place it is mended: {refusal:?}");
    };
    let painted = painted_text(&mut app);
    let messages = app.state.workbench.messages();
    assert!(
        painted
            .lines()
            .any(|line| line == messages.text(MessageId::NetlistStateCannotBeBuilt)),
        "the details say it cannot be built:\n{painted}"
    );
    assert!(
        !painted
            .lines()
            .any(|line| line == messages.text(MessageId::NetlistShowCause)),
        "no band stands over the deck:\n{painted}"
    );
    let new_deck = rspice_app_code::workbench::code::commands::SourceCommand::SaveNetlistAsDeck;
    assert_eq!(
        app.command_availability(new_deck.key()),
        rspice_app_workbench::workbench::framework::command_registry::CommandAvailability::refused(
            observed
        ),
        "a new deck would hold the netlist of an earlier design"
    );
    assert!(
        !painted.to_lowercase().contains("older than the schematic"),
        "{painted}"
    );
    let stated = |app: &RSpiceApp| {
        app.state
            .model
            .diagnostics
            .batches()
            .flat_map(|batch| &batch.records)
            .filter(|record| record.message == *observed)
            .map(|record| {
                (
                    record.canonical.diagnostic_id,
                    record.level,
                    record.route.clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    let findings = stated(&app);
    assert_eq!(findings.len(), 1, "one finding states the cause");
    let (id, level, route) = &findings[0];
    assert_eq!(*level, DiagnosticLevel::Error);
    assert!(
        matches!(route, Some(DiagnosticRoute::Repair(to)) if format!("{to:?}") == format!("{remedy:?}")),
        "it goes where the cause is mended: {route:?}"
    );
    assert_eq!(
        app.state.model.generated_netlist_refusal_finding(),
        Some(*id),
        "Problems lists it as the Generated netlist's finding"
    );
    let located = app
        .state
        .model
        .diagnostics
        .batches()
        .flat_map(|batch| &batch.records)
        .find(|record| record.canonical.diagnostic_id == *id)
        .map(|record| {
            (
                record.subject.cell_view.clone(),
                record.subject.source_line.clone(),
            )
        });
    assert_eq!(
        located,
        Some((None, Some("Generated netlist".to_owned()))),
        "a cause with no drawing to point at is located at the Generated netlist"
    );

    let mut report = PreflightReport::retained_for_test(0);
    report.blockers.push(PreflightIssue {
        check: "Netlist".to_owned(),
        headline: None,
        observed: observed.clone(),
        required: required.clone(),
        remediation: remedy.clone(),
    });
    app.state.publish_dispatch_diagnostics(&report);
    assert_eq!(stated(&app).len(), 1, "Run's check states it in its place");
    painted_text(&mut app);
    assert_eq!(
        stated(&app).len(),
        1,
        "and the page does not state it again"
    );
}

/// A netlist two parts keep from being built is two findings, each on its
/// part. The page states both causes, and Run's check restates them in their
/// place rather than beside them.
#[test]
fn each_part_the_netlist_cannot_be_built_for_is_one_finding() {
    use crate::feature_tests::run::preflight::unwritten_parts::{
        in_an_empty_folder, no_file, place_block_without_its_file,
    };
    use rspice_app_state::workbench::app_state::diagnostic_store::listing::listing;

    let mut app = opamp_app();
    // An analysis the reader has set, so Run checks the design rather than
    // choosing one first.
    set_stop(&mut app, "2m");
    in_an_empty_folder(&mut app);
    for (name, y) in [("S1", 600), ("S2", 800)] {
        place_block_without_its_file(&mut app.state.model.schematic, name, Point::new(600, y));
    }
    app.state.sync_active_schematic_to_workspace();
    let sheet = app.state.model.plan_root_reference().display_path();
    let stated = |app: &RSpiceApp| {
        let listed = listing(&app.state);
        (0..listed.len())
            .filter_map(|index| listed.row(index))
            .filter(|row| row.message.contains("bpf_2g4"))
            .map(|row| {
                assert_eq!(row.producer, "rspice.netlist.generator");
                assert!(row.current(), "{}", row.message);
                (
                    row.subject.clone(),
                    row.location.clone(),
                    row.message.to_owned(),
                )
            })
            .collect::<Vec<_>>()
    };
    let expected = ["S1", "S2"].map(|name| (name.to_owned(), sheet.clone(), no_file(name)));

    assert!(built_page(&mut app).is_empty(), "nothing is built");
    assert_eq!(stated(&app), expected);
    assert_eq!(
        app.state
            .model
            .netlist_artifacts
            .generation_refusal
            .as_ref()
            .and_then(rspice_app_state::state::GenerationRefusal::refused_sentence),
        Some(format!("{} {}", no_file("S1"), no_file("S2"))),
        "the page states both"
    );

    let mut user = crate::workbench::app::veriloga_flow_tests::User::new(app);
    super::netlist_export::run_refusals(&mut user);
    built_page(&mut user.app);
    assert_eq!(stated(&user.app), expected, "Run's check adds no row");
}

/// A part that names a file by a relative path in a project that was never
/// saved is refused on that part, in words that say how to give the file a
/// place. The page and Run say it alike. The netlist builds once there is a
/// folder that holds the file: the project's, or that of a sheet opened as a
/// file of its own.
#[test]
fn a_file_named_before_the_project_is_saved_is_refused_on_the_part_that_names_it() {
    use crate::feature_tests::run::preflight::unwritten_parts::place_block_without_its_file;
    use rspice_app_state::workbench::app_state::diagnostic_store::listing::listing;

    let folder =
        std::env::temp_dir().join(format!("rspice-files-named-early-{}", std::process::id()));
    std::fs::create_dir_all(folder.join("filters")).expect("a folder for the files");
    std::fs::write(
        folder.join("filters/bpf_2g4.s2p"),
        "# MHz S RI R 50\n0 0 0 0.5 0 0.5 0 0 0\n1000 0 0 0.5 0 0.5 0 0 0\n",
    )
    .expect("the block's file");
    std::fs::write(folder.join("bench.csv"), "0,0\n1,1\n").expect("the source's file");

    let mut app = opamp_app();
    set_stop(&mut app, "2m");
    place_block_without_its_file(&mut app.state.model.schematic, "S1", Point::new(600, 600));
    let source = app
        .state
        .model
        .schematic
        .add_component(ComponentType::VoltageSourcePwlFile, Point::new(600, 800));
    let source = app
        .state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == source)
        .expect("the source is placed");
    source.name = "V7".to_owned();
    source.params = "file=bench.csv".to_owned();
    app.state.sync_active_schematic_to_workspace();
    assert_eq!(app.state.model.workspace.content.project.path, None);

    let sheet = app.state.model.plan_root_reference().display_path();
    let stated = |app: &RSpiceApp| {
        let listed = listing(&app.state);
        (0..listed.len())
            .filter_map(|index| listed.row(index))
            .filter(|row| row.current() && row.producer == "rspice.netlist.generator")
            .map(|row| {
                (
                    row.subject.clone(),
                    row.location.clone(),
                    row.message.to_owned(),
                )
            })
            .collect::<Vec<_>>()
    };
    let expected = [
        (
            "S1",
            "S1: No file 'filters/bpf_2g4.s2p' among the project's model files. Save the project \
             to use a file next to it.",
        ),
        (
            "V7",
            "V PWL File 'V7' cannot read data file 'bench.csv'. Save the project to use a file \
             next to it.",
        ),
    ]
    .map(|(part, message)| (part.to_owned(), sheet.clone(), message.to_owned()));

    assert!(built_page(&mut app).is_empty(), "nothing is built");
    assert_eq!(stated(&app), expected);
    let mut user = crate::workbench::app::veriloga_flow_tests::User::new(app);
    super::netlist_export::run_refusals(&mut user);
    built_page(&mut user.app);
    assert_eq!(stated(&user.app), expected, "Run says the same");

    let mut app = user.app;
    app.state.model.workspace.content.project.path = Some(folder.join("receiver.rspiceproj"));
    let saved = built_page(&mut app);
    assert!(
        saved.contains("bpf_2g4.s2p") && saved.contains("bench.csv"),
        "the page builds once the project is saved: {saved}"
    );
    assert_eq!(stated(&app), []);

    app.state.model.workspace.content.project.path = None;
    app.state.model.schematic.session.current_file = Some(folder.join("receiver.rsch"));
    app.state.sync_active_schematic_to_workspace();
    built_page(&mut app);
    assert_eq!(
        app.state.model.netlist_artifacts.generation_refusal, None,
        "the files are beside the sheet"
    );
    let _ = std::fs::remove_dir_all(&folder);
}

/// The Generated netlist's tab says when the netlist it shows is the last
/// one that built: a warning mark in its padlock's place, why when the
/// pointer rests on it, and to a screen reader in its name. Once the design
/// builds again the tab is plainly read-only.
#[test]
fn the_generated_tab_says_when_it_shows_the_last_netlist_that_built() {
    use crate::feature_tests::replay::{controls, only};
    use crate::workbench::app::veriloga_design_tests::{DESKTOP, frame, themed_context};
    use egui::accesskit::Role;
    fn tabs(output: egui::FullOutput) -> Vec<crate::feature_tests::replay::Control> {
        controls(
            &output
                .platform_output
                .accesskit_update
                .expect("a frame with AccessKit on publishes its tree"),
        )
    }
    fn painted(output: &egui::FullOutput) -> Vec<String> {
        fn collect(shape: &egui::epaint::Shape, text: &mut Vec<String>) {
            match shape {
                egui::epaint::Shape::Text(shape) => text.push(shape.galley.text().to_owned()),
                egui::epaint::Shape::Vec(shapes) => {
                    for shape in shapes {
                        collect(shape, text);
                    }
                }
                _ => {}
            }
        }
        let mut text = Vec::new();
        for clipped in &output.shapes {
            collect(&clipped.shape, &mut text);
        }
        text
    }
    let mut app = opamp_app();
    let earlier = built_page(&mut app);
    assert!(!earlier.is_empty(), "the opamp builds");
    let stop = unreadable_stop(&mut app);
    assert_eq!(built_page(&mut app), earlier, "the earlier deck is kept");
    let reason = app
        .state
        .model
        .netlist_artifacts
        .generation_refusal
        .as_ref()
        .and_then(rspice_app_state::state::GenerationRefusal::refused_sentence)
        .expect("the build is refused");

    let ctx = themed_context();
    let shown = tabs(frame(&ctx, &mut app, DESKTOP));
    let tab = only(
        &shown,
        "Generated netlist, read-only, last build kept",
        Role::Tab,
    )
    .center;
    // The pointer comes to the tab and rests there, a tenth of a second a
    // frame, until its tooltip opens.
    let tooltip = format!("Showing the last netlist that built. {reason}");
    let mut drawn = Vec::new();
    for step in 1..=30 {
        let output = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, DESKTOP)),
                time: Some(f64::from(step) * 0.1),
                focused: true,
                events: if step == 1 {
                    vec![egui::Event::PointerMoved(tab)]
                } else {
                    Vec::new()
                },
                ..Default::default()
            },
            |ui| {
                app.prepare_frame(ui.ctx());
                app.render_frame_chrome(ui);
                app.render_frame_dialogs(ui.ctx());
            },
        );
        drawn = painted(&output);
        if drawn.contains(&tooltip) {
            break;
        }
    }
    assert!(
        drawn.contains(&tooltip),
        "the tab says why when hovered: {tooltip}\n{drawn:#?}"
    );

    set_stop(&mut app, &stop);
    assert!(!built_page(&mut app).is_empty(), "the opamp builds again");
    let shown = tabs(frame(&ctx, &mut app, DESKTOP));
    only(&shown, "Generated netlist, read-only", Role::Tab);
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

/// A file a directive note includes by its bare name lies beside the saved
/// project. The netlist names it by the full path, as a person writes one,
/// and the outline holds the file as read, not as one nobody found.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn an_include_beside_the_project_is_held_as_read() {
    let folder = super::netlist_workflow::Folder::new();
    let file = folder.write("params.inc", ".param gain=10\n");
    let mut app = opamp_app();
    set_note(&mut app, 9_406, ".include params.inc");
    assert!(
        app.state
            .save_project_to_path(&file.with_file_name("amp.rspiceproj")),
        "{:?}",
        app.state.prompt_text()
    );
    let page = built_page(&mut app);
    let line = page
        .lines()
        .find(|line| line.starts_with(".include"))
        .unwrap_or_else(|| panic!("the netlist reads the file: {page}"));
    assert!(
        line.ends_with("params.inc\"") && !line.contains(r"\\?\"),
        "{line}"
    );
    let document = app
        .state
        .model
        .netlist_artifacts
        .generated_document
        .as_ref()
        .expect("the deck is built");
    let read = document
        .dependencies()
        .iter()
        .find(|dependency| line.contains(dependency.requested_locator()))
        .unwrap_or_else(|| panic!("the outline holds the file: {:?}", document.dependencies()));
    assert_eq!(
        read.source_bytes(),
        Some(".param gain=10\n".as_bytes()),
        "{read:?}"
    );
}

/// A file the netlist reads that another program changed is read again when
/// the window takes the focus back, and a missing one that came to be ends
/// the refusal, with nothing changed in the project. Tried again in vain, a
/// refusal is recorded once. Rebuild netlist builds again whatever the
/// window saw, and says so.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn the_generated_netlist_follows_the_files_it_reads() {
    use crate::workbench::app::veriloga_design_tests::{DESKTOP, frame, themed_context};
    use rspice_app_code::workbench::code::commands::SourceCommand;
    let folder = super::netlist_workflow::Folder::new();
    let file = folder.write("params.inc", ".param gain=10\n");
    let mut app = opamp_app();
    app.state.code.generated.inline = false;
    app.state
        .workbench
        .activate(rspice_app_state::workbench::workspace::Workspace::Netlist);
    set_note(
        &mut app,
        9_405,
        &format!(
            ".include \"{}\"",
            file.display().to_string().replace('\\', "/")
        ),
    );
    let ctx = themed_context();
    let built = |app: &mut RSpiceApp| {
        frame(&ctx, app, DESKTOP);
        app.state.code.generated.wait_for_look();
        frame(&ctx, app, DESKTOP);
        app.state.code.generated.wait_for_generated_deck();
        frame(&ctx, app, DESKTOP);
        assert!(!app.state.code.generated.under_way());
    };
    let elsewhere = |app: &mut RSpiceApp| {
        let _ = ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, DESKTOP)),
                focused: false,
                ..Default::default()
            },
            |ui| {
                app.prepare_frame(ui.ctx());
                app.render_frame_chrome(ui);
                app.render_frame_dialogs(ui.ctx());
            },
        );
    };
    let read = |app: &RSpiceApp| {
        app.state
            .model
            .netlist_artifacts
            .generated_document
            .as_ref()
            .and_then(|document| {
                document
                    .dependencies()
                    .iter()
                    .find(|file| file.requested_locator().ends_with("params.inc"))
                    .and_then(rspice_app_state::state::DependencyMetadata::source)
                    .map(str::to_owned)
            })
    };
    let refusals = |app: &RSpiceApp| {
        app.state
            .model
            .log_buffer
            .entries()
            .filter(|entry| entry.severity == LogSeverity::Error)
            .count()
    };
    built(&mut app);
    assert_eq!(read(&app).as_deref(), Some(".param gain=10\n"));

    elsewhere(&mut app);
    folder.write("params.inc", ".param gain=1000\n");
    built(&mut app);
    assert_eq!(
        read(&app).as_deref(),
        Some(".param gain=1000\n"),
        "the window taking the focus back reads the file again"
    );

    elsewhere(&mut app);
    std::fs::remove_file(&file).expect("the file goes");
    built(&mut app);
    let refused = &app.state.model.netlist_artifacts.generation_refusal;
    assert!(refused.is_some(), "the file is missing");
    let recorded = refusals(&app);
    elsewhere(&mut app);
    built(&mut app);
    assert_eq!(refusals(&app), recorded, "it is not recorded again");

    elsewhere(&mut app);
    folder.write("params.inc", ".param gain=5\n");
    built(&mut app);
    assert_eq!(app.state.model.netlist_artifacts.generation_refusal, None);
    assert_eq!(read(&app).as_deref(), Some(".param gain=5\n"));

    // Changed with the window in front, so nothing looked.
    folder.write("params.inc", ".param gain=77\n");
    built(&mut app);
    assert_eq!(read(&app).as_deref(), Some(".param gain=5\n"));
    app.execute_command_key(SourceCommand::RebuildNetlist.key());
    built(&mut app);
    assert_eq!(read(&app).as_deref(), Some(".param gain=77\n"));
    assert_eq!(
        app.state.prompt_text(),
        Some("The netlist was built again from its files as they are now.")
    );
}

/// The files the netlist reads are looked at as Export netlist opens, with
/// the window in front all along: what is exported is what they hold now.
#[test]
#[cfg(not(target_arch = "wasm32"))]
fn export_looks_at_the_files_the_generated_netlist_reads() {
    use crate::workbench::app::veriloga_design_tests::{DESKTOP, frame, themed_context};
    use rspice_app_code::workbench::code::commands::SourceCommand;
    let folder = super::netlist_workflow::Folder::new();
    let table = folder.write("step.txt", "0 0\n5u 2\n");
    let drive = folder.write(
        "drive.inc",
        format!(
            "V901 drive 0 PWL FILE=\"{}\"\nR901 drive 0 1k\n",
            table.display().to_string().replace('\\', "/")
        ),
    );
    let mut app = opamp_app();
    app.state
        .workbench
        .activate(rspice_app_state::workbench::workspace::Workspace::Netlist);
    set_note(
        &mut app,
        9_406,
        &format!(
            ".include \"{}\"",
            drive.display().to_string().replace('\\', "/")
        ),
    );
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    frame(&ctx, &mut app, DESKTOP);
    let revision = |app: &RSpiceApp| {
        app.state
            .model
            .netlist_artifacts
            .generated_document
            .as_ref()
            .map(rspice_app_state::state::NetlistDocument::revision)
    };
    let first = revision(&app);
    assert!(first.is_some(), "the netlist is built");
    app.execute_command_key(SourceCommand::ExportNetlist.key());
    app.state.code.generated.wait_for_look();
    frame(&ctx, &mut app, DESKTOP);
    assert_eq!(revision(&app), first, "nothing changed, nothing is built");
    app.state.code.netlist.export_dialog.open = false;

    folder.write("step.txt", "0 0\n5u 2\n10u 3\n");
    app.execute_command_key(SourceCommand::ExportNetlist.key());
    app.state.code.generated.wait_for_look();
    frame(&ctx, &mut app, DESKTOP);
    assert_ne!(revision(&app), first, "a changed table builds it again");
    assert_eq!(app.state.code.generated.looking_for(), None);
}

/// Put SPICE directive note `id` holding `text` on the open schematic, in
/// place of any note `id` there.
pub(super) fn set_note(app: &mut RSpiceApp, id: u64, text: &str) {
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
/// directive notes, set off from the section after them by a blank line as
/// every section is, and the next frame after a note is edited shows the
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
            "* SPICE directive note {NOTE} ({})\n{line}\n* End of SPICE directive note {NOTE}\n\n",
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
/// one shown: the last the page kept as the design changed. Each entry
/// reads apart by what the build after it changed, and builds made at one
/// revision of the project are each kept: edits to the open drawing leave
/// the revision where it was.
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
    build(&mut app, "3\n.ic v(out)=0");
    let history = app.state.code.netlist.generated_history.len();
    assert_eq!(history, 2, "the builds of 1 and 2 are kept");
    let labels = app
        .state
        .code
        .netlist
        .generated_history
        .iter()
        .map(|kept| {
            app.state
                .code
                .generated
                .earlier_build(kept)
                .and_then(|earlier| earlier.lines_changed)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        labels,
        [Some(1), Some(2)],
        "each says how many lines the build after it changed"
    );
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

    app.state.code.netlist.comparison_dialog.open = false;

    // The reference temperature is the plan's, not the project's: the two
    // builds it makes are at one revision, and both are kept.
    let revision = |app: &RSpiceApp| {
        app.state
            .model
            .netlist_artifacts
            .generated_document
            .as_ref()
            .and_then(|document| document.generated_artifact())
            .map(|artifact| artifact.provenance().input().revision())
    };
    let before = revision(&app);
    for temperature in [40.0, 50.0] {
        app.state
            .model
            .sim_setup
            .set_reference_pvt(temperature)
            .expect("a temperature");
        frame(&ctx, &mut app, DESKTOP);
        frame(&ctx, &mut app, DESKTOP);
    }
    assert_eq!(revision(&app), before, "the project's revision stays");
    let history = app.state.code.netlist.generated_history.len();
    assert_eq!(history, 4, "the builds of 3 and at 40 degrees join them");
}
