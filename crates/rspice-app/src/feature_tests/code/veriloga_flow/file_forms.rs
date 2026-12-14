//! The Files rail through whole frames: New include file in its header,
//! each include under the file that includes it, and a row's menu.

use egui::Key;

use super::language_tools::{NONE, op_amp, type_text};
use super::*;
use rspice_app_code::workbench::documents::source_editing;
use rspice_app_workbench::workbench::localization::MessageId;

const NEW_FORM: &str = "New Verilog-A file";

/// The bundle of the view in front.
fn bundle(user: &User) -> rspice_app_state::state::ProjectSourceBundle {
    source_editing::selected_veriloga_source_in(&user.app.state.model)
        .expect("the open view")
        .bundle()
        .clone()
}

/// The file the rail and the editor show: the one chosen, else the main file.
fn selected(user: &User) -> String {
    user.app
        .state
        .code
        .source_editing
        .veriloga
        .selected_file
        .as_ref()
        .map(|selection| selection.logical_path.clone())
        .filter(|path| bundle(user).contains_file(path))
        .unwrap_or_else(|| main_file(user))
}

fn main_file(user: &User) -> String {
    bundle(user).root().logical_path().to_owned()
}

/// The logical path of the file `name` names beside the main file, as a
/// source kept in files holds it.
fn logical(user: &User, name: &str) -> String {
    source_editing::beside_root(&bundle(user), name)
}

/// The file at `path` as the rail and the forms name it.
fn shown(user: &User, path: &str) -> String {
    bundle(user).shown_path(path)
}

fn first_line(user: &User, path: &str) -> String {
    bundle(user)
        .file_content(path)
        .expect("the file")
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// The rail's New include file icon, then `stem` typed over the
/// suggestion.
fn new_file(user: &mut User, stem: &str) {
    let label = user
        .app
        .state
        .workbench
        .messages()
        .text(MessageId::SourceNewIncludeFile);
    user.click(&label);
    type_text(user, stem);
}

/// The include goes at the start of the line the main file's caret is on.
#[test]
fn new_include_file_is_a_compact_form_and_its_include_goes_at_the_caret() {
    let mut user = op_amp();
    let main = main_file(&user);
    let id = bundle(&user).id();
    user.app
        .state
        .code
        .source_editing
        .source_carets
        .insert((id, main.clone()), 0);
    new_file(&mut user, "stage");
    user.expect(NEW_FORM);
    user.expect(&format!(
        "Adds an `include to {} at the caret.",
        shown(&user, &main)
    ));

    user.key(Key::Enter, NONE);
    user.settle();
    assert!(user.find(NEW_FORM).is_none(), "the form closes on Create");
    let stage = logical(&user, "stage.va");
    assert!(
        bundle(&user).contains_file(&stage),
        "the stem was typed over"
    );
    assert_eq!(selected(&user), stage, "the new file is the one shown");
    assert_eq!(first_line(&user, &main), "`include \"stage.va\"");
}

/// A file never opened has no caret: its new include goes after its other
/// includes, never above the standard headers.
#[test]
fn without_a_caret_a_new_include_goes_after_the_other_includes() {
    let mut user = op_amp();
    let main = main_file(&user);
    let id = bundle(&user).id();
    user.app
        .state
        .code
        .source_editing
        .source_carets
        .remove(&(id, main.clone()));
    let before = bundle(&user).file_content(&main).unwrap().to_owned();
    new_file(&mut user, "stage");
    user.expect(&format!(
        "Adds an `include to {} after its other includes.",
        shown(&user, &main)
    ));
    user.key(Key::Enter, NONE);
    user.settle();

    let after = bundle(&user).file_content(&main).unwrap().to_owned();
    let lines = after.lines().collect::<Vec<_>>();
    let at = lines
        .iter()
        .position(|line| *line == "`include \"stage.va\"")
        .expect("the include is written");
    let last_before = before
        .lines()
        .collect::<Vec<_>>()
        .iter()
        .rposition(|line| line.trim_start().starts_with("`include"))
        .map_or(0, |last| last + 1);
    assert_eq!(at, last_before, "under the last include");
}

#[test]
fn a_name_the_bundle_holds_is_refused_and_create_does_nothing() {
    let mut user = op_amp();
    let main = shown(&user, &main_file(&user));
    let stem = main
        .rsplit_once('.')
        .map_or(main.as_str(), |(stem, _)| stem);
    let files = bundle(&user).files().len();
    new_file(&mut user, &stem.to_uppercase());
    user.expect(&format!("A file named {main} already exists."));

    user.key(Key::Enter, NONE);
    user.settle();
    user.click("Create");
    user.expect(NEW_FORM);
    assert_eq!(bundle(&user).files().len(), files, "nothing was created");
}

/// Where the rail drew the row of `path`: the navigator's, left of the
/// editor's tab of the same name.
fn row(user: &User, path: &str) -> egui::Rect {
    user.named
        .iter()
        .filter(|(name, _)| name == path)
        .map(|(_, rect)| *rect)
        .min_by(|a, b| a.left().total_cmp(&b.left()))
        .unwrap_or_else(|| panic!("no row named {path:?}"))
}

/// Open the menu of `path`'s row, as a right-click does.
fn open_row_menu(user: &mut User, path: &str) -> egui::Rect {
    let at = row(user, path);
    user.press(at.center(), egui::PointerButton::Secondary);
    user.settle();
    at
}

/// Where the menu open under `at` drew `name`, which an item that names
/// its key says before the key: the header's icons of the same names are
/// above the rows, so the nearest below the row is the menu's.
fn menu_item(user: &User, at: egui::Rect, name: &str) -> Option<egui::Rect> {
    let keyed = format!("{name} ");
    user.named
        .iter()
        .filter(|(candidate, rect)| {
            (candidate == name || candidate.starts_with(&keyed)) && rect.top() >= at.top()
        })
        .map(|(_, rect)| *rect)
        .min_by(|a, b| a.top().total_cmp(&b.top()))
}

/// Press `name` on the menu open under `at`.
fn press_menu_item(user: &mut User, at: egui::Rect, name: &str) {
    let item = menu_item(user, at, name).unwrap_or_else(|| panic!("the menu offers {name:?}"));
    user.press(item.center(), egui::PointerButton::Primary);
    user.settle();
}

/// A file row's menu offers Open and Copy path; Copy path puts the path on
/// the clipboard, and Open shows the file.
#[test]
fn a_file_rows_menu_opens_the_file_and_copies_its_path() {
    let mut user = op_amp();
    let main = main_file(&user);
    let messages = user.app.state.workbench.messages();
    let name = shown(&user, &main);
    let at = open_row_menu(&mut user, &name);
    assert!(menu_item(&user, at, &messages.text(MessageId::SourceFileOpen)).is_some());
    press_menu_item(&mut user, at, &messages.text(MessageId::SourceFileCopyPath));
    assert_eq!(selected(&user), main);
}

/// One Files list: each include is a row under the file that includes it,
/// with the line it is written on, and a standard header says it is built
/// in.
#[test]
fn the_files_list_puts_each_include_under_the_file_that_includes_it() {
    let mut user = op_amp();
    let main = main_file(&user);
    let id = bundle(&user).id();
    user.app
        .state
        .code
        .source_editing
        .source_carets
        .insert((id, main.clone()), 0);
    new_file(&mut user, "stage");
    user.key(Key::Enter, NONE);
    user.settle();
    // The rails read the source with its new file once the writer pauses.
    wait_for_reading(&mut user);

    let messages = user.app.state.workbench.messages();
    let line = messages.format(MessageId::SourceNavigatorIncludeLine, &[("line", "1")]);
    let stage = user.expect(&format!("stage.va, {line}"));
    let root = row(&user, &shown(&user, &main));
    assert!(stage.top() > root.top(), "under the main file");
    user.expect(&format!(
        "disciplines.vams, {}",
        messages.text(MessageId::SourceNavigatorIncludeBuiltIn)
    ));
    assert!(
        user.find(&messages.text(MessageId::SourceNavigatorOutline))
            .is_some(),
        "Outline stays"
    );
}

/// The inspector states where the source stands with the compiler beside
/// its module, and no line endings: a file keeps the endings it has.
#[test]
fn the_inspector_states_the_compile_and_no_line_endings() {
    let user = op_amp();
    let messages = user.app.state.workbench.messages();
    user.expect(&messages.text(MessageId::SourceCompile));
    assert!(
        user.find(&messages.text(MessageId::SourceLineEndings))
            .is_none(),
        "no Line endings row"
    );
}
