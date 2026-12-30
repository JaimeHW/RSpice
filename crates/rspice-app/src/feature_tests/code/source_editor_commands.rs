//! The application's commands acting on the source editor in front of the
//! reader: the Edit menu, the shortcuts and the palette reach the text rather
//! than a schematic hidden behind it, and no page carries a menu of its own.

use crate::workbench::RSpiceApp;
use crate::workbench::app::veriloga_design_tests::{
    DESKTOP, add_veriloga_cell, frame, frame_with, open_in_design, open_project_app, themed_context,
};
use crate::workbench::commands::vocabulary::ShellCommand;
use rspice_app_code::workbench::code::commands::SourceCommand;
use rspice_app_code::workbench::documents::source_editing;
use rspice_app_state::state::command_catalog::CommandKey;
use rspice_app_state::state::{Point, ProjectSourceId, Wire};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::{CommandAvailability, ids};

const FIRST_LINE: &str = "// Behavioral conductance.";

fn root_text(app: &RSpiceApp, bundle_id: ProjectSourceId) -> String {
    app.state
        .model
        .workspace
        .content
        .project_sources
        .get_bundle(bundle_id)
        .expect("the bundle")
        .root()
        .content()
        .to_owned()
}

fn key(key: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers,
    }
}

/// A Verilog-A cell view open in Design with the first line of its source
/// selected in a focused editor, and a wire selected on the schematic the
/// Design workspace keeps behind it.
fn veriloga_with_selected_first_line() -> (egui::Context, RSpiceApp, ProjectSourceId) {
    let mut app = open_project_app();
    let (reference, bundle_id) = add_veriloga_cell(&mut app.state, "gain", "model.va", "gain");
    open_in_design(&mut app.state, &reference);
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    frame(&ctx, &mut app, DESKTOP);
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(Wire::segment(7, Point::new(0, 0), Point::new(100, 0)));
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_wire(7);
    let editor = source_editing::source_editor_id(bundle_id, "model.va");
    ctx.memory_mut(|memory| memory.request_focus(editor));
    frame(&ctx, &mut app, DESKTOP);
    frame_with(
        &ctx,
        &mut app,
        DESKTOP,
        vec![key(egui::Key::End, egui::Modifiers::SHIFT)],
    );
    (ctx, app, bundle_id)
}

#[test]
fn edit_cut_cuts_the_source_selection_and_leaves_the_schematic_alone() {
    let (ctx, mut app, bundle_id) = veriloga_with_selected_first_line();
    let original = root_text(&app, bundle_id);
    assert!(original.starts_with(FIRST_LINE));

    assert!(
        app.command_key_enabled(ids::CUT),
        "Cut is offered for the source editor's selection"
    );
    app.execute_command_key(ids::CUT);
    let output = frame(&ctx, &mut app, DESKTOP);

    assert_eq!(
        root_text(&app, bundle_id),
        original.replacen(FIRST_LINE, "", 1),
        "Edit > Cut removed the selected source text"
    );
    assert!(
        output
            .platform_output
            .commands
            .iter()
            .any(|command| matches!(
                command,
                egui::OutputCommand::CopyText(text) if text == FIRST_LINE
            )),
        "the cut text went to the clipboard"
    );
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .has_wire(7),
        "the schematic selection behind the source page is untouched"
    );
    assert!(
        app.state
            .model
            .schematic
            .document()
            .wires
            .iter()
            .any(|wire| wire.id == 7),
        "the schematic behind the source page lost nothing"
    );

    app.execute_command_key(ids::UNDO);
    frame(&ctx, &mut app, DESKTOP);
    assert_eq!(
        root_text(&app, bundle_id),
        original,
        "Edit > Undo after the cut restored the text"
    );
}

/// Print and the picture exports stay off over a source, which is not empty:
/// the reason is that it is text.
#[test]
fn print_and_export_say_that_source_text_is_no_picture() {
    let (_, app, _) = veriloga_with_selected_first_line();
    for (command, reason) in [
        ("print-hardcopy", "source text cannot be printed"),
        (
            "export-active-view",
            "source text cannot be exported as an image or PDF",
        ),
        ("copy-as-image", "source text cannot be copied as an image"),
    ] {
        assert_eq!(
            app.command_availability(CommandKey::new(command)),
            CommandAvailability::Disabled(reason),
        );
    }
}

#[test]
fn edit_select_all_then_copy_reach_the_source_editor() {
    let (ctx, mut app, bundle_id) = veriloga_with_selected_first_line();
    let original = root_text(&app, bundle_id);

    app.execute_command_key(ids::SELECT_ALL);
    frame(&ctx, &mut app, DESKTOP);
    app.execute_command_key(ids::COPY);
    let output = frame(&ctx, &mut app, DESKTOP);

    assert!(
        output
            .platform_output
            .commands
            .iter()
            .any(|command| matches!(
                command,
                egui::OutputCommand::CopyText(text) if *text == original
            )),
        "Select all then Copy put the whole source on the clipboard"
    );
    assert!(
        app.state.design.schematic_clipboard.is_empty(),
        "Copy did not copy the schematic selection"
    );
    assert_eq!(root_text(&app, bundle_id), original);
}

/// The Verilog-A source with its caret on the first line, in a focused
/// editor.
fn veriloga_with_focused_editor() -> (egui::Context, RSpiceApp, ProjectSourceId) {
    let mut app = open_project_app();
    let (reference, bundle_id) = add_veriloga_cell(&mut app.state, "gain", "model.va", "gain");
    open_in_design(&mut app.state, &reference);
    let ctx = themed_context();
    frame(&ctx, &mut app, DESKTOP);
    frame(&ctx, &mut app, DESKTOP);
    let editor = source_editing::source_editor_id(bundle_id, "model.va");
    ctx.memory_mut(|memory| memory.request_focus(editor));
    frame(&ctx, &mut app, DESKTOP);
    (ctx, app, bundle_id)
}

#[test]
fn ctrl_d_in_a_focused_source_editor_duplicates_the_caret_line_once() {
    let (ctx, mut app, bundle_id) = veriloga_with_focused_editor();
    let original = root_text(&app, bundle_id);
    frame_with(
        &ctx,
        &mut app,
        DESKTOP,
        vec![key(
            egui::Key::D,
            egui::Modifiers::CTRL | egui::Modifiers::COMMAND,
        )],
    );
    frame(&ctx, &mut app, DESKTOP);
    assert_eq!(
        root_text(&app, bundle_id),
        format!("{FIRST_LINE}\n{original}"),
        "Ctrl+D duplicated the caret's line, exactly once"
    );
}

/// Ctrl+Alt+[ folds every region of the focused source and Ctrl+Alt+]
/// unfolds them all: Fold all and Unfold all had no key.
#[test]
fn ctrl_alt_brackets_fold_and_unfold_the_whole_focused_source() {
    use rspice_app_workbench::workbench::text_editor::virtual_text_editor::shown_line_count;

    let (ctx, mut app, bundle_id) = veriloga_with_focused_editor();
    let editor = source_editing::source_editor_id(bundle_id, "model.va");
    let lines = shown_line_count(&ctx, editor).expect("the editor is drawn");
    let ctrl_alt = egui::Modifiers::CTRL | egui::Modifiers::COMMAND | egui::Modifiers::ALT;

    stroke(&ctx, &mut app, egui::Key::OpenBracket, ctrl_alt);
    let folded = shown_line_count(&ctx, editor).expect("the editor is drawn");
    assert!(
        folded < lines,
        "Ctrl+Alt+[ folded the module: {folded} of {lines} lines"
    );

    stroke(&ctx, &mut app, egui::Key::CloseBracket, ctrl_alt);
    assert_eq!(
        shown_line_count(&ctx, editor),
        Some(lines),
        "Ctrl+Alt+] unfolded every line"
    );
}

#[test]
fn edit_toggle_line_comment_comments_the_caret_line_and_source_items_hide_elsewhere() {
    let (ctx, mut app, bundle_id) = veriloga_with_focused_editor();
    let original = root_text(&app, bundle_id);
    let second_line = original.lines().nth(1).expect("a second line").to_owned();
    frame_with(
        &ctx,
        &mut app,
        DESKTOP,
        vec![key(egui::Key::ArrowDown, egui::Modifiers::NONE)],
    );

    assert!(
        app.command_availability(SourceCommand::ToggleLineComment.key())
            .is_available()
    );
    app.execute_command_key(SourceCommand::ToggleLineComment.key());
    frame(&ctx, &mut app, DESKTOP);
    assert_eq!(
        root_text(&app, bundle_id),
        original.replacen(&second_line, &format!("// {second_line}"), 1),
        "Toggle line comment commented the caret's line"
    );

    // Edit's Find is the source's own find, with the key that opens it from
    // the focused editor; the design's find is not offered over a source.
    let output = frame(&ctx, &mut app, DESKTOP);
    let (trigger, _) = menu_item(&output, "Edit").expect("the Edit menu");
    press(
        &ctx,
        &mut app,
        trigger.center(),
        egui::PointerButton::Primary,
    );
    let mut output = frame(&ctx, &mut app, DESKTOP);
    for _ in 0..3 {
        output = frame(&ctx, &mut app, DESKTOP);
    }
    let find = SourceCommand::FindCodeDocument.declared_spec().label;
    assert_eq!(menu_shortcut(&output, find).as_deref(), Some("Ctrl+F"));
    assert!(menu_item(&output, "Find in design…").is_none());
    frame_with(
        &ctx,
        &mut app,
        DESKTOP,
        vec![key(egui::Key::Escape, egui::Modifiers::NONE)],
    );
    let editor = source_editing::source_editor_id(bundle_id, "model.va");
    ctx.memory_mut(|memory| memory.request_focus(editor));
    frame(&ctx, &mut app, DESKTOP);
    frame_with(
        &ctx,
        &mut app,
        DESKTOP,
        vec![key(
            egui::Key::F,
            egui::Modifiers::CTRL | egui::Modifiers::COMMAND,
        )],
    );
    for _ in 0..3 {
        frame(&ctx, &mut app, DESKTOP);
    }
    assert_eq!(
        ctx.memory(|memory| memory.focused()),
        Some(
            rspice_app_workbench::workbench::text_editor::virtual_text_editor::find_field_id(
                editor
            )
        ),
        "Ctrl+F in the focused editor put the keyboard in its find bar"
    );

    // The key that steps through the matches acts from the search field as
    // from the text; the editor's other keys do not act on the text from it.
    let selected = |app: &RSpiceApp| {
        app.state
            .code
            .source_editing
            .source_carets
            .get(&(bundle_id, "model.va".to_owned()))
            .copied()
    };
    frame_with(
        &ctx,
        &mut app,
        DESKTOP,
        vec![egui::Event::Text("e".to_owned())],
    );
    frame(&ctx, &mut app, DESKTOP);
    let first = selected(&app);
    stroke(&ctx, &mut app, egui::Key::F3, egui::Modifiers::NONE);
    let second = selected(&app);
    assert_ne!(
        first, second,
        "F3 in the search field went to the next match"
    );
    ctx.memory_mut(|memory| memory.request_focus(editor));
    frame(&ctx, &mut app, DESKTOP);
    stroke(&ctx, &mut app, egui::Key::F3, egui::Modifiers::SHIFT);
    assert_eq!(
        selected(&app),
        first,
        "and Shift+F3 in the text went back to the one before"
    );

    // With the keyboard nowhere, the same keys step through the search that
    // stands; the editor's other keys are still not its own then.
    ctx.memory_mut(|memory| memory.surrender_focus(editor));
    frame(&ctx, &mut app, DESKTOP);
    let text = root_text(&app, bundle_id);
    stroke(
        &ctx,
        &mut app,
        egui::Key::D,
        egui::Modifiers::CTRL | egui::Modifiers::COMMAND,
    );
    assert_eq!(root_text(&app, bundle_id), text, "Ctrl+D beside the text");
    stroke(&ctx, &mut app, egui::Key::F3, egui::Modifiers::NONE);
    assert_eq!(selected(&app), second, "F3 beside the text");

    // Chosen in the menu, the command leaves the keyboard where it was.
    ctx.memory_mut(|memory| memory.request_focus(editor));
    let mut output = frame(&ctx, &mut app, DESKTOP);
    let next = SourceCommand::FindNextInCode.declared_spec().label;
    for label in ["Edit", next] {
        let (at, enabled) = menu_item(&output, label).expect(label);
        assert!(enabled, "{label}");
        press(&ctx, &mut app, at.center(), egui::PointerButton::Primary);
        for _ in 0..4 {
            output = frame(&ctx, &mut app, DESKTOP);
        }
    }
    assert_ne!(selected(&app), second, "Edit > {next}");
    assert_eq!(ctx.memory(|memory| memory.focused()), Some(editor));

    // One that asks for text puts the keyboard where it is typed.
    for label in [
        "Edit",
        SourceCommand::ReplaceInCodeDocument.declared_spec().label,
    ] {
        let (at, enabled) = menu_item(&output, label).expect(label);
        assert!(enabled, "{label}");
        press(&ctx, &mut app, at.center(), egui::PointerButton::Primary);
        for _ in 0..4 {
            output = frame(&ctx, &mut app, DESKTOP);
        }
    }
    let search =
        rspice_app_workbench::workbench::text_editor::virtual_text_editor::find_field_id(editor);
    assert_eq!(ctx.memory(|memory| memory.focused()), Some(search));

    // On a drawing there is no source editor: the source commands are not
    // offered at all, rather than offered disabled.
    app.state.workbench.activate(Workspace::Project);
    frame(&ctx, &mut app, DESKTOP);
    for command in [
        SourceCommand::ToggleLineComment,
        SourceCommand::DuplicateLine,
        SourceCommand::GoToLine,
        SourceCommand::FoldAll,
    ] {
        assert_eq!(
            app.command_availability(command.key()),
            rspice_app_workbench::workbench::framework::command_registry::CommandAvailability::Hidden,
            "{command:?} off a source page"
        );
    }
}

/// The palette row's shortcut, as a screen reader is told it.
fn palette_shortcut(output: &egui::FullOutput, label: &str) -> Option<String> {
    output
        .platform_output
        .accesskit_update
        .as_ref()?
        .nodes
        .iter()
        .find(|(_, node)| {
            node.role() == egui::accesskit::Role::ListBoxOption && node.label() == Some(label)
        })
        .and_then(|(_, node)| node.keyboard_shortcut().map(str::to_owned))
}

#[test]
fn the_palette_lists_toggle_line_comment_with_the_platform_shortcut() {
    for (os, expected) in [
        (egui::os::OperatingSystem::Windows, "Ctrl+/"),
        (egui::os::OperatingSystem::Mac, "\u{2318}/"),
    ] {
        let (ctx, mut app, _) = veriloga_with_focused_editor();
        ctx.set_os(os);
        app.execute_command_key(ShellCommand::CommandPalette.key());
        app.state.workbench.command_palette.query = "Toggle line comment".to_owned();
        let mut output = frame(&ctx, &mut app, DESKTOP);
        for _ in 0..6 {
            output = frame(&ctx, &mut app, DESKTOP);
        }
        assert_eq!(
            palette_shortcut(&output, "Toggle line comment").as_deref(),
            Some(expected),
            "{os:?}"
        );
    }
}

/// A Verilog-A editor focused with its caret on the parameter `g`.
fn veriloga_caret_on_g() -> (egui::Context, RSpiceApp) {
    let (ctx, mut app, bundle_id) = veriloga_with_focused_editor();
    ctx.set_os(egui::os::OperatingSystem::Windows);
    let editor = source_editing::source_editor_id(bundle_id, "model.va");
    let source = root_text(&app, bundle_id);
    let on_g = source[..source.find("g * V").expect("a use of g")]
        .chars()
        .count()
        + 1;
    rspice_app_workbench::workbench::text_editor::text_editor_commands::queue_caret_char_index(
        &ctx, editor, on_g,
    );
    frame(&ctx, &mut app, DESKTOP);
    frame(&ctx, &mut app, DESKTOP);
    (ctx, app)
}

/// `key` with `modifiers` pressed and released in one frame, then a frame
/// for what it raised.
fn stroke(ctx: &egui::Context, app: &mut RSpiceApp, key: egui::Key, modifiers: egui::Modifiers) {
    let release = egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed: false,
        repeat: false,
        modifiers,
    };
    frame_with(ctx, app, DESKTOP, vec![self::key(key, modifiers), release]);
    frame(ctx, app, DESKTOP);
}

/// A Verilog-A editor keeps the whole language group: F2
/// opens the rename of the name under the caret, Shift+F12 lists its
/// references, and the palette lists both with those keys.
#[test]
fn a_verilog_a_editor_keeps_find_references_and_rename_with_their_keys() {
    let (ctx, mut app) = veriloga_caret_on_g();
    stroke(&ctx, &mut app, egui::Key::F2, egui::Modifiers::NONE);
    let form = app
        .state
        .code
        .source_editing
        .language_tools
        .as_ref()
        .expect("F2 opens Rename symbol");
    assert_eq!(form.query, "g");

    let (ctx, mut app) = veriloga_caret_on_g();
    assert!(
        app.command_availability(SourceCommand::FindReferences.key())
            .is_available()
    );
    stroke(&ctx, &mut app, egui::Key::F12, egui::Modifiers::SHIFT);
    assert!(
        app.state.workbench.source_references.is_some(),
        "Shift+F12 lists the references; the status line says {:?}",
        app.state.prompt_text()
    );

    // The palette lists a command by its label without the ellipsis.
    for (label, shortcut) in [("Find references", "Shift+F12"), ("Rename symbol", "F2")] {
        let (ctx, mut app) = veriloga_caret_on_g();
        app.execute_command_key(ShellCommand::CommandPalette.key());
        app.state.workbench.command_palette.query = label.to_owned();
        let mut output = frame(&ctx, &mut app, DESKTOP);
        for _ in 0..6 {
            output = frame(&ctx, &mut app, DESKTOP);
        }
        assert_eq!(
            palette_shortcut(&output, label).as_deref(),
            Some(shortcut),
            "the palette lists {label}"
        );
    }
}

/// A module whose last statement continues onto a line that starts with a
/// use of the parameter `g`, so a press anywhere left of the code on that
/// line puts the caret on it.
const NAVIGABLE_MODULE: &str = "module gain(p, n);\n  inout p, n;\n  electrical p, n;\n  parameter real g = 1m;\n  analog I(p, n) <+\ng * V(p, n);\nendmodule\n";

/// The Verilog-A editor's name, as a screen reader is told it.
const VERILOGA_EDITOR: &str = "Verilog-A/AMS source editor";

/// The top-left corner of the editor named `name`, as a screen reader is
/// told it.
fn named_editor_origin(output: &egui::FullOutput, name: &str) -> egui::Pos2 {
    output
        .platform_output
        .accesskit_update
        .as_ref()
        .and_then(|update| {
            update
                .nodes
                .iter()
                .find(|(_, node)| node.value() == Some(name) || node.label() == Some(name))
        })
        .and_then(|(_, node)| node.bounds())
        .map(|bounds| egui::pos2(bounds.x0 as f32, bounds.y0 as f32))
        .unwrap_or_else(|| panic!("the {name} is on screen"))
}

/// Where the gutter of the one-based `line` is: a press there lands on the
/// line's first column.
fn gutter_of_line(origin: egui::Pos2, line: usize) -> egui::Pos2 {
    // The code document's line height: line 1 starts at the top.
    egui::pos2(origin.x + 6.0, origin.y + 17.05 * (line as f32 - 0.5))
}

fn menu_item(output: &egui::FullOutput, label: &str) -> Option<(egui::Rect, bool)> {
    output
        .platform_output
        .accesskit_update
        .as_ref()?
        .nodes
        .iter()
        .find(|(_, node)| {
            node.role() == egui::accesskit::Role::MenuItem && node.label() == Some(label)
        })
        .and_then(|(_, node)| {
            node.bounds().map(|bounds| {
                (
                    egui::Rect::from_min_max(
                        egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                        egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                    ),
                    !node.is_disabled(),
                )
            })
        })
}

/// The menu row's shortcut, as a screen reader is told it.
fn menu_shortcut(output: &egui::FullOutput, label: &str) -> Option<String> {
    output
        .platform_output
        .accesskit_update
        .as_ref()?
        .nodes
        .iter()
        .find(|(_, node)| {
            node.role() == egui::accesskit::Role::MenuItem && node.label() == Some(label)
        })
        .and_then(|(_, node)| node.keyboard_shortcut().map(str::to_owned))
}

fn press(
    ctx: &egui::Context,
    app: &mut RSpiceApp,
    at: egui::Pos2,
    button: egui::PointerButton,
) -> egui::FullOutput {
    frame_with(ctx, app, DESKTOP, vec![egui::Event::PointerMoved(at)]);
    let mut output = None;
    for pressed in [true, false] {
        output = Some(frame_with(
            ctx,
            app,
            DESKTOP,
            vec![egui::Event::PointerButton {
                pos: at,
                button,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }],
        ));
    }
    output.expect("a frame")
}

/// Right-click the gutter of the Verilog-A source's one-based `line` and let
/// the menu settle.
fn right_click_line(ctx: &egui::Context, app: &mut RSpiceApp, line: usize) -> egui::FullOutput {
    right_click_line_of(ctx, app, VERILOGA_EDITOR, line)
}

/// Right-click the gutter of the one-based `line` of the editor named
/// `name` and let the menu settle.
fn right_click_line_of(
    ctx: &egui::Context,
    app: &mut RSpiceApp,
    name: &str,
    line: usize,
) -> egui::FullOutput {
    let origin = named_editor_origin(&frame(ctx, app, DESKTOP), name);
    press(
        ctx,
        app,
        gutter_of_line(origin, line),
        egui::PointerButton::Secondary,
    );
    let mut output = frame(ctx, app, DESKTOP);
    for _ in 0..4 {
        output = frame(ctx, app, DESKTOP);
    }
    output
}

/// The right-click menu's rows over a Verilog-A source, in order: its
/// language, its history, the clipboard and the line's comment.
const CONTEXT_MENU: [&str; 11] = [
    "Go to definition",
    "Find references",
    "Rename symbol…",
    "Format document",
    "Undo",
    "Redo",
    "Cut",
    "Copy",
    "Paste",
    "Select all",
    "Toggle line comment",
];

/// The rows that wait for a step of the editor's history or for selected
/// text, which a source just opened has neither of.
const WAITING: [&str; 4] = ["Undo", "Redo", "Cut", "Copy"];

#[test]
fn right_click_opens_the_source_menu_and_toggle_line_comment_acts_on_the_clicked_line() {
    let (ctx, mut app, bundle_id) = veriloga_with_focused_editor();
    let original = root_text(&app, bundle_id);
    let second_line = original.lines().nth(1).expect("a second line").to_owned();

    let output = right_click_line(&ctx, &mut app, 2);
    let rows = CONTEXT_MENU.map(|label| {
        menu_item(&output, label).unwrap_or_else(|| panic!("the menu offers {label}"))
    });
    assert!(
        rows.windows(2)
            .all(|pair| pair[0].0.center().y < pair[1].0.center().y),
        "the menu lists its rows in order"
    );
    for (label, (_, enabled)) in CONTEXT_MENU.iter().zip(&rows) {
        assert_eq!(
            *enabled,
            !WAITING.contains(label),
            "{label} on an editable source"
        );
    }

    press(
        &ctx,
        &mut app,
        rows[10].0.center(),
        egui::PointerButton::Primary,
    );
    frame(&ctx, &mut app, DESKTOP);
    frame(&ctx, &mut app, DESKTOP);
    assert_eq!(
        root_text(&app, bundle_id),
        original.replacen(&second_line, &format!("// {second_line}"), 1),
        "Toggle line comment commented the line the menu was opened on"
    );
}

#[test]
fn on_a_read_only_source_the_menu_disables_cut_and_paste() {
    let (ctx, mut app, _) = veriloga_with_focused_editor();
    app.state.model.safe_mode.activate(
        rspice_app_state::state::write_policy::LocalSafeModeOptions {
            open_project_read_only: true,
            ..rspice_app_state::state::write_policy::LocalSafeModeOptions::default()
        },
        String::new(),
    );
    let output = right_click_line_of(&ctx, &mut app, "Verilog-A/AMS source viewer", 2);
    let enabled = |label| {
        menu_item(&output, label)
            .unwrap_or_else(|| panic!("the menu offers {label}"))
            .1
    };
    assert!(!enabled("Cut"));
    assert!(!enabled("Paste"));
    assert!(!enabled("Toggle line comment"));
    assert!(!enabled("Rename symbol…"));
    assert!(enabled("Select all"), "reading stays possible");
    assert!(enabled("Go to definition"));
}

/// Every command the source editor answers, the source feature's and the
/// workbench's edit commands alike, has a row in a menu the editor shows on
/// a Verilog-A file or a deck: Edit, View's Folding or the editor's
/// right-click menu. The two command tables are walked, so a command added
/// to either without a row fails.
#[test]
fn every_source_editor_command_has_a_row_in_a_menu() {
    use rspice_app_state::state::command_catalog::{CommandKey, CommandPlatform};
    use rspice_app_workbench::workbench::chrome::title_bar::application_menus::ApplicationMenu;
    use rspice_app_workbench::workbench::chrome::title_bar::menu_entries::{
        MenuRow, resolve_menu_rows,
    };
    use rspice_app_workbench::workbench::framework::command_registry::WorkbenchCommand;
    use rspice_app_workbench::workbench::framework::host::Host;

    fn keys(rows: &[MenuRow], out: &mut Vec<CommandKey>) {
        for row in rows {
            match row {
                MenuRow::Command(row) => out.push(row.command),
                MenuRow::Submenu { rows, .. } => keys(rows, out),
                MenuRow::Separator => {}
            }
        }
    }
    let (_ctx, app, _) = veriloga_with_focused_editor();
    assert!(
        app.state
            .workbench
            .active_source_editor
            .is_some_and(|editor| editor.navigable),
        "a source editor its language service answers for is in front"
    );
    // A deck's editor on the Netlist page, whose menu adds the deck's
    // language tools.
    let mut deck = RSpiceApp::test_instance();
    deck.state.seed_test_deck("deck\nR1 1 0 1k\n.op\n.end\n");
    deck.state.workbench.activate(Workspace::Netlist);
    let ctx = themed_context();
    frame(&ctx, &mut deck, DESKTOP);
    frame(&ctx, &mut deck, DESKTOP);
    assert!(deck.state.workbench.active_source_editor.is_some());
    let mut shown = Vec::new();
    for app in [&app, &deck] {
        for entries in [
            app.menu_entries(ApplicationMenu::Edit),
            app.menu_entries(ApplicationMenu::View),
            app.source_editor_menu(),
        ] {
            let rows = resolve_menu_rows(
                entries,
                app,
                CommandPlatform::Desktop,
                egui::os::OperatingSystem::Windows,
            );
            keys(&rows, &mut shown);
        }
    }
    let missing: Vec<&str> = SourceCommand::ALL
        .into_iter()
        .filter(|command| {
            command.source_editor_only() || *command == SourceCommand::FindCodeDocument
        })
        .map(SourceCommand::key)
        .chain(
            WorkbenchCommand::ALL
                .into_iter()
                .filter(|command| command.source_editor_request().is_some())
                .map(WorkbenchCommand::key),
        )
        .filter(|key| !shown.contains(key))
        .map(|key| key.as_str())
        .collect();
    assert!(missing.is_empty(), "no menu row for {missing:?}");
}

/// No key of a command the source editor answers is a key another command
/// answers where the editor is: the shell's, the command palette's or
/// another feature's, on any platform the two share. Whichever would win, a
/// chord two commands share there is one the reader loses.
#[test]
fn the_source_editors_keys_clash_with_no_other_command() {
    use crate::workbench::commands::vocabulary::command_registry;
    use rspice_app_state::state::command_catalog::ShortcutContext;
    use rspice_app_state::state::shortcuts::shortcut_contexts_overlap;

    let registry = command_registry();
    let mut clashes = Vec::new();
    for editor in registry
        .ordered()
        .filter(|spec| spec.context == ShortcutContext::SourceEditor)
    {
        for other in registry.ordered().filter(|other| {
            other.key != editor.key && shortcut_contexts_overlap(editor.context, other.context)
        }) {
            for mine in editor.bindings {
                for theirs in other.bindings {
                    let (a, b) = (mine.chord, theirs.chord);
                    let same_chord = (a.key, a.primary, a.control, a.alt, a.shift)
                        == (b.key, b.primary, b.control, b.alt, b.shift);
                    let shared_platform = mine
                        .platforms
                        .iter()
                        .any(|platform| theirs.platforms.contains(platform));
                    if same_chord && shared_platform {
                        clashes.push(format!(
                            "{} and {} share {}",
                            editor.label, other.label, a.label
                        ));
                    }
                }
            }
        }
    }
    assert!(clashes.is_empty(), "{clashes:#?}");
}

#[test]
fn go_to_definition_from_the_menu_moves_the_caret_to_the_definition() {
    let (ctx, mut app, bundle_id) = veriloga_with_focused_editor();
    app.state
        .model
        .workspace
        .content
        .replace_project_source_bundle_file(bundle_id, "model.va", NAVIGABLE_MODULE.to_owned())
        .expect("the module is replaced");
    frame(&ctx, &mut app, DESKTOP);

    let output = right_click_line(&ctx, &mut app, 6);
    let caret = |app: &RSpiceApp| {
        app.state
            .code
            .source_editing
            .source_carets
            .get(&(bundle_id, "model.va".to_owned()))
            .copied()
    };
    let line_start = |line: usize| {
        NAVIGABLE_MODULE
            .split_inclusive('\n')
            .take(line - 1)
            .map(|text| text.chars().count())
            .sum::<usize>()
    };
    assert_eq!(
        caret(&app),
        Some(line_start(6)),
        "the right-click put the caret on the use of g"
    );
    let (row, enabled) = menu_item(&output, "Go to definition").expect("Go to definition");
    assert!(enabled);
    press(&ctx, &mut app, row.center(), egui::PointerButton::Primary);
    for _ in 0..3 {
        frame(&ctx, &mut app, DESKTOP);
    }
    assert_eq!(
        caret(&app),
        Some(line_start(4)),
        "the caret moved to the parameter's definition"
    );
    assert!(
        app.state.code.source_editing.language_tools.is_none(),
        "Go to definition jumps rather than opening the tools dialog"
    );
}

/// Go to definition on a macro a built-in header defines opens that header,
/// read-only in place of the file, with the caret on its `` `define ``.
#[test]
fn go_to_definition_on_a_header_macro_opens_the_header_read_only() {
    let (ctx, mut app, bundle_id) = veriloga_with_focused_editor();
    let module = "`include \"constants.vams\"\n`include \"disciplines.vams\"\nmodule gain(p, n);\n  inout p, n;\n  electrical p, n;\n  analog I(p, n) <+ `M_TWO_PI * V(p, n);\nendmodule\n";
    app.state
        .model
        .workspace
        .content
        .replace_project_source_bundle_file(bundle_id, "model.va", module.to_owned())
        .expect("the module is replaced");
    frame(&ctx, &mut app, DESKTOP);
    rspice_app_workbench::workbench::text_editor::text_editor_commands::queue_caret_char_index(
        &ctx,
        source_editing::source_editor_id(bundle_id, "model.va"),
        module.find("M_TWO_PI").expect("the use"),
    );
    frame(&ctx, &mut app, DESKTOP);
    frame(&ctx, &mut app, DESKTOP);

    app.execute_command_key(SourceCommand::GoToDefinition.key());
    for _ in 0..3 {
        frame(&ctx, &mut app, DESKTOP);
    }

    let (identity, header) = source_editing::viewed_veriloga_header(
        &app.state.code.source_editing.veriloga,
        bundle_id,
        "model.va",
    )
    .expect("the header is open in place of the file");
    assert!(identity.ends_with("constants.vams"), "{identity}");
    let define = header.find("`define M_TWO_PI").expect("its define");
    // A header records no caret in the bundle; its editor says its line.
    let caret_line = ctx.data(|data| {
        data.get_temp::<usize>(
            source_editing::source_editor_id(bundle_id, identity).with("caret-line"),
        )
    });
    assert_eq!(
        caret_line,
        Some(header[..define].matches('\n').count()),
        "the caret is on the define"
    );
    assert!(
        !app.state
            .model
            .workspace
            .content
            .project_sources
            .get_bundle(bundle_id)
            .expect("the bundle")
            .contains_file(identity),
        "the header is read, not added to the bundle"
    );
}
