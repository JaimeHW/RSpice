//! A Verilog-A cell view is a Design-workspace document.
//!
//! These pins drive the application the way a reader does: open the view,
//! render frames, run commands. They live with the application's whole-app
//! tests because they reach the frame loop, the commands and the document
//! engines together.

use std::sync::mpsc;

use crate::workbench::RSpiceApp;
use crate::workbench::app::veriloga_design_tests::{
    DESKTOP, add_veriloga_cell, frame, frame_with, module_source, open_in_design, open_project_app,
    themed_context,
};
use crate::workbench::app_state::AppState;
use rspice_app_code::workbench::code::commands::SourceCommand;
use rspice_app_code::workbench::documents::source_editing::{
    self, PendingVerilogACompile, VerilogACompileOutcome, VerilogAModuleKey,
};
use rspice_app_state::state::{CellViewRef, ProjectSourceId};
use rspice_app_state::workbench::workspace::Workspace;

fn editor_id(bundle_id: ProjectSourceId, logical_path: &str) -> egui::Id {
    source_editing::source_editor_id(bundle_id, logical_path)
}

/// Whether the frame put an editable Verilog-A source editor in front of the
/// reader — what a screen reader announces, so what a reader is offered.
fn shows_veriloga_editor(output: &egui::FullOutput) -> bool {
    let label = rspice_app_workbench::workbench::localization::MessageCatalog::new(
        rspice_app_workbench::workbench::localization::UiTextLocale::EnglishUnitedStates,
    )
    .text(rspice_app_workbench::workbench::localization::MessageId::EditorVerilogASourceEditor);
    output
        .platform_output
        .accesskit_update
        .as_ref()
        .is_some_and(|update| {
            update.nodes.iter().any(|(_, node)| {
                node.label() == Some(label.as_str()) || node.value() == Some(label.as_str())
            })
        })
}

fn tab_is_dirty(app: &RSpiceApp, reference: &CellViewRef) -> bool {
    app.state
        .model
        .workspace
        .content
        .open_views
        .iter()
        .find(|open| open.reference == *reference)
        .is_some_and(|open| open.dirty)
}

/// The Design workspace used to draw a stub reading a metadata key nothing
/// writes, so every Verilog-A tab said "No source text stored". It draws the
/// editor over the view's own bundle.
#[test]
fn a_veriloga_cell_view_opens_in_design_with_its_editor() {
    let mut app = open_project_app();
    let (reference, bundle_id) = add_veriloga_cell(&mut app.state, "gain", "model.va", "gain");
    open_in_design(&mut app.state, &reference);
    let ctx = themed_context();

    frame(&ctx, &mut app, DESKTOP);
    let output = frame(&ctx, &mut app, DESKTOP);

    assert_eq!(app.state.workbench.workspace, Workspace::Design);
    assert!(
        shows_veriloga_editor(&output),
        "the Design surface shows the source editor"
    );
    assert!(
        app.state
            .code
            .source_editing
            .source_carets
            .contains_key(&(bundle_id, "model.va".to_owned())),
        "the editor is the one over the view's own bundle"
    );
}

/// Find in a cell view opens the find bar of that view's own editor.
#[test]
fn find_in_a_veriloga_cell_view_opens_that_views_find_bar() {
    let mut app = open_project_app();
    let (reference, bundle_id) = add_veriloga_cell(&mut app.state, "gain", "model.va", "gain");
    open_in_design(&mut app.state, &reference);
    assert!(
        app.state
            .model
            .workspace
            .content
            .project_sources
            .iter_bundles()
            .all(|bundle| bundle.id() == bundle_id),
        "the view's bundle is the project's only Verilog-A source"
    );

    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    frame(&ctx, &mut app, DESKTOP);
    assert!(app.command_key_enabled(SourceCommand::FindCodeDocument.key()));
    app.execute_command_key(SourceCommand::FindCodeDocument.key());
    for _ in 0..3 {
        frame(&ctx, &mut app, DESKTOP);
    }
    assert_eq!(
        ctx.memory(|memory| memory.focused()),
        Some(
            rspice_app_workbench::workbench::text_editor::virtual_text_editor::find_field_id(
                editor_id(bundle_id, "model.va")
            )
        ),
        "the keyboard is in the find bar of the view's editor"
    );
    assert!(
        !app.state.code.netlist.find.open,
        "the deck's find is not the cell view's"
    );
}

/// The caret's place in `source`, as the character index the editor reports,
/// just inside the first `needle`.
fn caret_in(source: &str, needle: &str) -> usize {
    source[..source.find(needle).expect("the needle") + 1]
        .chars()
        .count()
}

/// Rename symbol is a command form over the bundle in front of the reader:
/// it opens on the name under the caret, states how many occurrences in how
/// many files it rewrites, and Enter renames them and closes it. It was a
/// tab of the nine-tab language-tools dialog.
#[test]
fn rename_symbol_renames_the_name_under_the_caret_in_that_views_bundle() {
    let mut app = open_project_app();
    let (reference, bundle_id) = add_veriloga_cell(&mut app.state, "gain", "model.va", "gain");
    open_in_design(&mut app.state, &reference);
    let source = module_source("gain", "");
    app.state.code.source_editing.source_carets.insert(
        (bundle_id, "model.va".to_owned()),
        caret_in(&source, "g * V"),
    );

    super::navigate_source_bundle(&mut app.source_editing_parts(), SourceCommand::RenameSymbol)
        .expect("the caret is on g");
    let form = app
        .state
        .code
        .source_editing
        .language_tools
        .as_ref()
        .expect("the form opened");
    assert_eq!(form.index.bundle_id, bundle_id);
    assert_eq!(form.query, "g");
    assert_eq!(form.replacement, "g", "the field opens on the current name");
    assert_eq!(
        form.index
            .rename_extent_at(&form.active_path, form.caret, &form.query),
        (2, 1)
    );

    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    frame(&ctx, &mut app, DESKTOP);
    if let Some(form) = app.state.code.source_editing.language_tools.as_mut() {
        form.replacement = "conductance".to_owned();
    }
    let enter = egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    frame_with(&ctx, &mut app, DESKTOP, vec![enter]);

    assert!(
        app.state.code.source_editing.language_tools.is_none(),
        "the form closes on a rename"
    );
    let renamed = app
        .state
        .model
        .workspace
        .content
        .project_sources
        .get_bundle(bundle_id)
        .and_then(|bundle| bundle.file_content("model.va"))
        .expect("the renamed source")
        .to_owned();
    assert_eq!(renamed, source.replace(" g ", " conductance "));
    assert_eq!(
        app.state.prompt_text(),
        Some("Renamed g to conductance: 2 occurrences in 1 file.")
    );
}

/// Find references lists each occurrence on the References page, with its
/// file, line, column and text and a route to that column, and says how many
/// on the status bar; no dialog opens and the Console stays out of it.
#[test]
fn find_references_lists_each_occurrence_on_the_references_page() {
    let mut app = open_project_app();
    let (reference, bundle_id) = add_veriloga_cell(&mut app.state, "gain", "model.va", "gain");
    open_in_design(&mut app.state, &reference);
    let source = module_source("gain", "");
    app.state.code.source_editing.source_carets.insert(
        (bundle_id, "model.va".to_owned()),
        caret_in(&source, "g * V"),
    );

    super::navigate_source_bundle(
        &mut app.source_editing_parts(),
        SourceCommand::FindReferences,
    )
    .expect("the caret is on g");

    assert!(app.state.code.source_editing.language_tools.is_none());
    assert_eq!(
        app.state
            .model
            .log_buffer
            .entries()
            .filter(|entry| entry.message.starts_with("model.va:"))
            .count(),
        0,
        "the Console is not where references are listed"
    );
    let list = app
        .state
        .workbench
        .source_references
        .as_ref()
        .expect("the list");
    let listed = list
        .rows
        .iter()
        .map(|row| {
            (
                row.logical_path.as_str(),
                row.line,
                row.column,
                row.text.as_str(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        listed,
        [
            ("model.va", 5, 18, "parameter real g = 1m;"),
            ("model.va", 6, 21, "analog I(p, n) <+ g * V(p, n);"),
        ]
    );
    assert_eq!(
        list.source,
        rspice_app_workbench::workbench::state::ReferencesIn::Bundle(bundle_id)
    );
    assert!(app.state.workbench.console_visible);
    assert_eq!(
        app.state.workbench.console_page,
        rspice_app_workbench::workbench::state::workbench_session::ConsolePage::References
    );
    assert_eq!(
        app.state.prompt_text(),
        Some("2 references to g in 1 file.")
    );
}

/// Format is the editor's request, and it formats the document that view's
/// editor is showing, in place. It used to open the language-tools dialog on
/// its code actions and leave the source as it was. It indents by the step
/// the file already uses, here two spaces.
#[test]
fn format_in_a_veriloga_cell_view_formats_that_views_document() {
    let mut app = open_project_app();
    let (reference, bundle_id) = add_veriloga_cell(&mut app.state, "gain", "model.va", "gain");
    let untidy = module_source("gain", "  real x;   \n");
    app.state
        .model
        .workspace
        .content
        .replace_project_source_bundle_file(bundle_id, "model.va", untidy.clone())
        .expect("the untidy source");
    open_in_design(&mut app.state, &reference);
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);

    rspice_app_workbench::workbench::text_editor::text_editor_commands::queue_format_document(
        &ctx,
        editor_id(bundle_id, "model.va"),
    );
    frame(&ctx, &mut app, DESKTOP);

    let formatted = app
        .state
        .model
        .workspace
        .content
        .project_sources
        .get_bundle(bundle_id)
        .and_then(|bundle| bundle.file_content("model.va"))
        .expect("the formatted source")
        .to_owned();
    assert_eq!(
        formatted,
        "// Behavioral conductance.\nmodule gain(p, n);\n  inout p, n;\n  electrical p, n;\n  parameter real g = 1m;\n  real x;\n  analog I(p, n) <+ g * V(p, n);\nendmodule\n"
    );
    assert!(
        app.state.code.source_editing.language_tools.is_none(),
        "Format opens no dialog"
    );
}

/// Carets used to be keyed by language and path, so two cell views that each
/// own a `model.va` overwrote one another's place.
#[test]
fn two_cell_views_sharing_a_logical_path_keep_separate_carets() {
    let mut app = open_project_app();
    let (first, first_bundle) = add_veriloga_cell(&mut app.state, "first", "model.va", "first");
    let (second, second_bundle) = add_veriloga_cell(&mut app.state, "second", "model.va", "second");
    let ctx = themed_context();
    // The editor's own caret request, applied by the editor on its next frame
    // and reported back the way a click would be.
    let place_caret = |ctx: &egui::Context, bundle_id: ProjectSourceId, index: usize| {
        rspice_app_workbench::workbench::text_editor::text_editor_commands::queue_caret_char_index(
            ctx,
            editor_id(bundle_id, "model.va"),
            index,
        );
    };

    open_in_design(&mut app.state, &first);
    frame(&ctx, &mut app, DESKTOP);
    place_caret(&ctx, first_bundle, 5);
    frame(&ctx, &mut app, DESKTOP);
    open_in_design(&mut app.state, &second);
    frame(&ctx, &mut app, DESKTOP);
    place_caret(&ctx, second_bundle, 9);
    frame(&ctx, &mut app, DESKTOP);

    // Back to the first view without a frame of its editor in between: the
    // caret the source commands read is the one that view's editor last
    // reported.
    open_in_design(&mut app.state, &first);
    let caret = |bundle_id: ProjectSourceId| {
        app.state
            .code
            .source_editing
            .source_carets
            .get(&(bundle_id, "model.va".to_owned()))
            .copied()
    };
    assert_eq!(caret(first_bundle), Some(5));
    assert_eq!(caret(second_bundle), Some(9));
}

/// Compile is a Design command for a Verilog-A view, and its answer is
/// published by the frame loop. It used to be consumed only while the
/// Netlist page was drawn, so a result landing in Design was never read.
///
/// Compile asks nothing: the next frame starts the compile, and no dialog,
/// modal or draft stands between the click and the compiler.
#[test]
fn a_compile_from_design_starts_without_a_dialog_and_is_published_while_design_is_showing() {
    let mut app = open_project_app();
    let (reference, bundle_id) = add_veriloga_cell(&mut app.state, "gain", "model.va", "gain");
    open_in_design(&mut app.state, &reference);
    let ctx = themed_context();

    assert!(app.command_key_enabled(SourceCommand::CompileVerilogA.key()));
    app.execute_command_key(SourceCommand::CompileVerilogA.key());
    assert_eq!(app.state.workbench.workspace, Workspace::Design);
    let clicked = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    let asked = app
        .state
        .code
        .source_editing
        .veriloga
        .compiles
        .waiting()
        .next()
        .expect("the click asked for the compile")
        .key
        .clone();
    assert_eq!(asked.bundle_id, bundle_id);
    app.prepare_frame(&ctx);
    let compiles = &app.state.code.source_editing.veriloga.compiles;
    assert!(compiles.waiting().next().is_none());
    let started = compiles.running().expect("the frame started the compile");
    assert_eq!(started.token.bundle_id, bundle_id);
    assert_eq!(
        started.token.closure_digest,
        clicked.bundle().closure_digest(),
        "the compile is of the module's text as it stands"
    );
    assert!(app.state.code.veriloga_build_settings.is_none());
    assert!(
        !app.state.application_modal_open(),
        "nothing modal stands between the click and the compiler"
    );

    // The worker answers while Design is still the workspace on screen.
    let selected = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    let receipt = rspice_app_state::workbench::app_state::model::compile_project_bundle_receipt(
        app.state.model.workspace.content.project.id(),
        selected.bundle(),
        selected.selected_module(),
    )
    .expect("the module compiles");
    let (sender, receiver) = mpsc::channel();
    sender
        .send(VerilogACompileOutcome::Success(Box::new(
            (**receipt.compilation.report()).clone(),
        )))
        .unwrap();
    app.state
        .code
        .source_editing
        .veriloga
        .compiles
        .set_running(PendingVerilogACompile::new(
            VerilogAModuleKey::of(&selected),
            receipt.compilation.token(),
            receiver,
        ));
    frame(&ctx, &mut app, DESKTOP);

    assert!(
        app.state
            .code
            .source_editing
            .veriloga
            .compiles
            .running()
            .is_none()
    );
    let published =
        source_editing::veriloga_receipt(&app.state.code.source_editing.veriloga, &selected)
            .expect("the result was published");
    assert_eq!(published.compilation.token().bundle_id, bundle_id);
}

/// Frame until the compile in flight answers, as the application would.
pub(crate) fn wait_for_compile(ctx: &egui::Context, app: &mut RSpiceApp) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    while app.state.code.source_editing.veriloga.compiles.busy() {
        assert!(
            std::time::Instant::now() < deadline,
            "the compile never answered"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
        frame(ctx, app, DESKTOP);
    }
}

/// A design over a `.subckt` of the manual deck its project runs: the editor
/// compiles it against the deck's cells, which validates it, and the run
/// builds it over that cell.
#[test]
fn a_manual_deck_design_over_a_deck_cell_validates_and_runs() {
    let mut app = open_project_app();
    let (reference, bundle_id) = add_veriloga_cell(&mut app.state, "top", "top.va", "top");
    open_in_design(&mut app.state, &reference);
    let selected = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    assert!(
        source_editing::replace_selected_veriloga_file(
            &mut app.source_editing_parts(),
            &selected,
            "top.va",
            "module top(p, n);\n  inout p, n;\n  electrical p, n;\n  half xu(p, n);\nendmodule\n"
                .to_owned(),
        )
        .unwrap()
    );
    // The deck names the design by the key of its bundle's current closure,
    // which the first compile changes when it writes the build profile.
    let deck = |app: &RSpiceApp| {
        let bundle = app
            .state
            .model
            .workspace
            .content
            .project_sources
            .get_bundle(bundle_id)
            .unwrap();
        let key = rspice_design::project_sources::project_veriloga_bundle_source_key(
            app.state.model.workspace.content.project.id(),
            bundle,
            "top",
        )
        .unwrap();
        format!(
            "* a design over a deck cell\n\
             .subckt half a b\nr1 a b 1k\n.ends\n\
             {}\n\
             vin in 0 dc 1\n\
             rload out 0 1k\n\
             xtop in out top\n\
             .tran 1n 10n\n\
             .meas tran vout max v(out)\n\
             .end\n",
            rspice_simulation::netlist_preparation::project_veriloga_directive(&key, "top")
        )
    };
    app.state.model.simulation.execution.run_intent =
        rspice_app_state::state::SimulationRunIntent::ManualDeck;
    app.state.seed_test_deck(deck(&app));

    let ctx = themed_context();
    app.execute_command_key(SourceCommand::CompileVerilogA.key());
    frame(&ctx, &mut app, DESKTOP);
    wait_for_compile(&ctx, &mut app);
    app.state.seed_test_deck(deck(&app));
    assert!(
        app.state
            .model
            .workspace
            .content
            .project_sources
            .get_bundle(bundle_id)
            .unwrap()
            .root()
            .validation_is_current(),
        "the editor validates the design against the deck's cells"
    );

    let result =
        rspice_app_runs::simulation::controller::test_execution::run_manual_deck_of(&app.state);
    let vout = result.measurement("vout").expect("v(out) is measured");
    assert!(
        (vout - 0.5).abs() < 1e-9,
        "`half` and the load divide 1 V: {vout}"
    );
}

/// A design that instantiates a cell of a deck its run would refuse: the
/// module is undefined as far as the compile can tell, and the finding says
/// why the deck's cells were not looked through.
#[test]
fn an_undefined_module_says_when_the_designs_cells_could_not_be_read() {
    let mut app = open_project_app();
    let (reference, _) = add_veriloga_cell(&mut app.state, "top", "top.va", "top");
    open_in_design(&mut app.state, &reference);
    let selected = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    assert!(
        source_editing::replace_selected_veriloga_file(
            &mut app.source_editing_parts(),
            &selected,
            "top.va",
            "module top(p, n);\n  inout p, n;\n  electrical p, n;\n  half xu(p, n);\nendmodule\n"
                .to_owned(),
        )
        .unwrap()
    );
    app.state.model.simulation.execution.run_intent =
        rspice_app_state::state::SimulationRunIntent::ManualDeck;
    let ctx = themed_context();
    let mut findings = |deck: &str| {
        app.state.seed_test_deck(deck.to_owned());
        app.execute_command_key(SourceCommand::CompileVerilogA.key());
        frame(&ctx, &mut app, DESKTOP);
        wait_for_compile(&ctx, &mut app);
        app.state
            .code
            .source_editing
            .veriloga
            .compiles
            .latest_failure()
            .expect("nothing defines `half`")
            .as_slice()
            .iter()
            .map(|finding| finding.message.to_string())
            .collect::<Vec<_>>()
    };

    let refused = findings("* no such library\n.include no_such_library.lib\nr1 a 0 1k\n.end\n");
    assert_eq!(refused.len(), 1, "one finding: {refused:?}");
    assert!(
        refused[0].starts_with("Undefined module: 'half'. The SPICE cells of the design were not")
            && refused[0].contains("no_such_library.lib"),
        "{refused:?}"
    );
    assert_eq!(
        findings("* a deck without it\nr1 a 0 1k\n.end\n"),
        ["Undefined module: 'half'"],
        "a deck that was read has no such cell"
    );
}

/// Whether the frame stated `value` for the property row labelled `label`.
/// Whether `shape` paints an error count ("1 error", "3 errors"), as the
/// inspector's Compile row states a failed compile.
fn paints_error_count(shape: &egui::Shape) -> bool {
    match shape {
        egui::Shape::Vec(shapes) => shapes.iter().any(paints_error_count),
        // "Compile failed: 2 errors", or "2 errors" alone.
        egui::Shape::Text(painted) => painted.galley.text().split([':', ',']).any(|part| {
            part.trim().split_once(' ').is_some_and(|(count, word)| {
                count.parse::<usize>().is_ok_and(|count| count > 0)
                    && matches!(word, "error" | "errors")
            })
        }),
        _ => false,
    }
}

/// A compile asked for is of the module's text as it stands when the compile
/// starts: text typed between the click and the start is in it, so what
/// comes back is the edited source's.
#[test]
fn a_compile_takes_the_text_as_it_stands_when_it_starts() {
    let mut app = open_project_app();
    let (reference, _) = add_veriloga_cell(&mut app.state, "gain", "model.va", "gain");
    open_in_design(&mut app.state, &reference);
    let ctx = themed_context();

    app.execute_command_key(SourceCommand::CompileVerilogA.key());
    let clicked = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    // The reader types before the frame that starts the compile.
    let selected = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    assert!(
        source_editing::replace_selected_veriloga_file(
            &mut app.source_editing_parts(),
            &selected,
            "model.va",
            module_source("gain", "  real unused;\n"),
        )
        .unwrap()
    );
    frame(&ctx, &mut app, DESKTOP);
    let started = app
        .state
        .code
        .source_editing
        .veriloga
        .compiles
        .running()
        .expect("the click's compile started")
        .token;
    let edited = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    assert_ne!(started.closure_digest, clicked.bundle().closure_digest());
    assert_eq!(started.closure_digest, edited.bundle().closure_digest());
    wait_for_compile(&ctx, &mut app);

    let veriloga = &app.state.code.source_editing.veriloga;
    assert!(
        source_editing::veriloga_receipt(veriloga, &edited).is_some(),
        "the result is the edited source's"
    );
    assert!(matches!(
        source_editing::veriloga_standing(veriloga, &edited),
        source_editing::VerilogAModuleStanding::Compiled { .. }
    ));
}

/// A compile that fails says so where the reader already is: the inspector's
/// Compile row, the editor's diagnostics and the Problems list, with nothing
/// to open first.
#[test]
fn a_failed_compile_is_on_screen_without_opening_anything() {
    let mut app = open_project_app();
    let (reference, _) = add_veriloga_cell(&mut app.state, "gain", "model.va", "gain");
    open_in_design(&mut app.state, &reference);
    app.state.workbench.inspector_visible = true;
    let ctx = themed_context();
    let selected = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    source_editing::replace_selected_veriloga_file(
        &mut app.source_editing_parts(),
        &selected,
        "model.va",
        module_source("gain", "  real broken = ;\n"),
    )
    .unwrap();

    app.execute_command_key(SourceCommand::CompileVerilogA.key());
    frame(&ctx, &mut app, DESKTOP);
    wait_for_compile(&ctx, &mut app);
    frame(&ctx, &mut app, DESKTOP);
    let output = frame(&ctx, &mut app, DESKTOP);

    let veriloga = &app.state.code.source_editing.veriloga;
    assert!(veriloga.compiles.latest_receipt().is_none());
    assert!(
        veriloga
            .compiles
            .latest_failure()
            .is_some_and(|failure| !failure.is_empty()),
        "the findings are kept"
    );
    let current = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    assert!(
        !source_editing::veriloga_diagnostics(veriloga, &current).is_empty(),
        "and are the editor's diagnostics for the source in front"
    );
    assert!(
        output
            .shapes
            .iter()
            .any(|clipped| paints_error_count(&clipped.shape)),
        "the inspector states the failure"
    );
    assert!(
        app.state
            .model
            .log_buffer
            .count_by_severity(rspice_app_state::diagnostics::LogSeverity::Error)
            > 0,
        "and Problems lists it"
    );
    assert!(!app.state.application_modal_open());
}

/// A cell view's bundle is part of that view's document: an edit marks the
/// tab, and the save that publishes it clears the mark.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_source_edit_marks_its_tab_dirty_and_saving_clears_it() {
    use rspice_app_services::workbench::lifecycle::project_lifecycle::{
        DestinationAuthority, SaveScope, save_native,
    };

    let path = std::env::temp_dir().join(format!(
        "rspice-va-tab-{}-{}.rspiceproj",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    let mut app = open_project_app();
    let (reference, _) = add_veriloga_cell(&mut app.state, "gain", "model.va", "gain");
    open_in_design(&mut app.state, &reference);
    save_native(
        &mut app.state,
        SaveScope::AllDocuments,
        &path,
        DestinationAuthority::UserSelected,
    )
    .expect("establish the saved baseline");
    assert!(!tab_is_dirty(&app, &reference));

    let selected = source_editing::selected_veriloga_source_in(&app.state.model).unwrap();
    assert!(
        source_editing::replace_selected_veriloga_file(
            &mut app.source_editing_parts(),
            &selected,
            "model.va",
            module_source("gain", "  real unused;\n"),
        )
        .unwrap()
    );
    assert!(tab_is_dirty(&app, &reference), "the edit is the view's");

    save_native(
        &mut app.state,
        SaveScope::AllDocuments,
        &path,
        DestinationAuthority::Canonical,
    )
    .expect("save the project");
    assert!(!tab_is_dirty(&app, &reference), "the save published it");

    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("rspiceproj.bak"));
    let mut lock = path.as_os_str().to_os_string();
    lock.push(".rspice.lock");
    let _ = std::fs::remove_file(std::path::PathBuf::from(lock));
}

/// Reopening a session whose Design document is a Verilog-A view brings the
/// view back as that document, editor and all.
#[test]
fn session_restore_reopens_the_veriloga_tab_in_design() {
    #[derive(Default)]
    struct MemoryStorage(std::collections::HashMap<String, String>);

    impl eframe::Storage for MemoryStorage {
        fn get_string(&self, key: &str) -> Option<String> {
            self.0.get(key).cloned()
        }

        fn set_string(&mut self, key: &str, value: String) {
            self.0.insert(key.to_owned(), value);
        }

        fn remove_string(&mut self, key: &str) {
            self.0.remove(key);
        }

        fn flush(&mut self) {}
    }

    let mut app = open_project_app();
    let (reference, bundle_id) = add_veriloga_cell(&mut app.state, "gain", "model.va", "gain");
    open_in_design(&mut app.state, &reference);
    let mut storage = MemoryStorage::default();
    app.state.store_session(&mut storage);

    let mut restored = AppState::restore_eframe_session(&storage).expect("the session restores");
    restored.restore_active_schematic_from_workspace();
    crate::workbench::app_state::services_access::initialize_from_session(&mut restored);
    let mut reopened = RSpiceApp::test_instance();
    reopened.state = restored;

    assert_eq!(reopened.state.workbench.workspace, Workspace::Design);
    assert_eq!(
        reopened.state.model.workspace.content.active_view,
        reference
    );
    assert_eq!(
        rspice_app_services::workbench::lifecycle::project_lifecycle::active_document(
            &reopened.state
        ),
        rspice_app_services::workbench::lifecycle::project_lifecycle::ProjectDocumentId::CellView(
            reference.clone()
        )
    );
    let ctx = themed_context();
    frame(&ctx, &mut reopened, DESKTOP);
    let output = frame(&ctx, &mut reopened, DESKTOP);
    assert!(
        shows_veriloga_editor(&output),
        "the restored Design document is the editor, not a stub"
    );
    assert!(
        reopened
            .state
            .code
            .source_editing
            .source_carets
            .contains_key(&(bundle_id, "model.va".to_owned())),
        "over the restored view's own bundle"
    );
}
