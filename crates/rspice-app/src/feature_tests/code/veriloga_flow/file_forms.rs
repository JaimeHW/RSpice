//! New file on the Files rail, through whole frames: from the rail's header
//! and from a file row's menu.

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

/// The rail's New file icon, then `stem` typed over the suggestion.
fn new_file(user: &mut User, stem: &str) {
    let label = user
        .app
        .state
        .workbench
        .messages()
        .text(MessageId::SourceNewFile);
    user.click(&label);
    type_text(user, stem);
}

#[test]
fn new_file_on_the_rail_is_a_compact_form_and_enter_creates_the_file() {
    let mut user = op_amp();
    let main = main_file(&user);
    // The include goes on the line the main file's caret is on.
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
        "Adds an `include at the top of {}",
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

/// A file row's menu offers New file, which opens the form over that file.
#[test]
fn a_file_rows_menu_offers_new_file() {
    let mut user = op_amp();
    let main = shown(&user, &main_file(&user));
    let messages = user.app.state.workbench.messages();
    let at = open_row_menu(&mut user, &main);
    press_menu_item(&mut user, at, &messages.text(MessageId::SourceNewFile));
    user.expect(NEW_FORM);
}

/// The rail's Includes lists both directions: what the file in front
/// includes, and the files that include it. Its count is the files included.
#[test]
fn the_rail_lists_the_files_that_include_the_one_in_front() {
    let mut user = op_amp();
    let main = shown(&user, &main_file(&user));
    new_file(&mut user, "stage");
    user.key(Key::Enter, NONE);
    user.settle();
    let stage = logical(&user, "stage.va");
    assert_eq!(selected(&user), stage);
    // The rails read the source with its new file once the writer pauses.
    wait_for_reading(&mut user);

    let messages = user.app.state.workbench.messages();
    let included = bundle(&user)
        .file_content(&stage)
        .expect("the file")
        .lines()
        .filter(|line| line.trim_start().starts_with("`include"))
        .count();
    user.expect(&format!(
        "{}, {included}",
        messages.text(MessageId::SourceNavigatorIncludes)
    ));
    let included_by = messages.text(MessageId::SourceNavigatorIncludedBy);
    let caption = user.expect(&included_by);
    assert!(
        user.named
            .iter()
            .any(|(name, rect)| *name == main && rect.top() > caption.top()),
        "{main} is listed under {included_by}"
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
