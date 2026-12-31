//! Moving between the sheets of a drawing, driven through whole application
//! frames: the sheet rows of the Navigator's design tree, where each gesture on a row
//! does what the matching Design > Sheet command does to the drawing, and
//! the document header, which names the sheet in front and picks another.

#![cfg(not(target_arch = "wasm32"))]

use crate::workbench::RSpiceApp;
use crate::workbench::app::veriloga_flow_tests::User;
use rspice_app_sheets::workbench::sheets::commands::SheetsCommand;
use rspice_app_state::state::{Component, ComponentType, Point, SheetDefinition};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::ui::tokens::Tokens;

/// A drawing in the Design workspace with one sheet per name in `sheets`,
/// the first holding a resistor and on the canvas.
fn drawing(sheets: &[&str]) -> User {
    let mut app = RSpiceApp::test_instance();
    app.state.open_project_session();
    app.state.workbench.activate(Workspace::Design);
    app.state.model.schematic.document_mut_for_test().components = vec![Component::new(
        10,
        ComponentType::Resistor,
        Point::new(20, 20),
    )];
    app.state.model.schematic.recalculate_runtime_state();
    let key = app
        .state
        .model
        .workspace
        .content
        .active_schematic_reference()
        .key();
    let designs = &mut app.state.model.workspace.content.design_management;
    let first = designs
        .bootstrap_for_cell_view(&key, sheets[0], [10])
        .expect("first sheet");
    let catalog = designs.sheet_catalog_mut(&key).expect("sheet catalog");
    let mut after = first;
    for name in &sheets[1..] {
        after = catalog
            .create_sheet(
                SheetDefinition {
                    name: (*name).to_owned(),
                },
                Some(after),
            )
            .expect("further sheet");
    }
    catalog.set_active(first).expect("active sheet");
    app.state.sync_active_schematic_to_workspace();
    app.state.model.schematic.init_undo_history();
    User::new(app)
}

/// The drawing's sheets in page order.
fn sheet_names(user: &User) -> Vec<String> {
    user.app
        .state
        .model
        .active_sheet_catalog()
        .expect("sheet catalog")
        .sheets()
        .iter()
        .map(|sheet| sheet.name().to_owned())
        .collect()
}

/// The sheet on the canvas.
fn on_canvas(user: &User) -> String {
    let model = &user.app.state.model;
    model.sheet_name(model.active_sheet_id().expect("an active sheet"))
}

/// The page number carries the active sheet's accent in the design tree.
fn page_ink(user: &User, row: &str) -> Option<egui::Color32> {
    let bounds = user.expect(row);
    let page = row.split_once(' ').unwrap().0;
    user.shapes.iter().find_map(|clipped| match &clipped.shape {
        egui::Shape::Text(shape) if shape.galley.job.text == page && bounds.contains(shape.pos) => {
            shape
                .galley
                .job
                .sections
                .first()
                .map(|section| section.format.color)
        }
        _ => None,
    })
}

/// A key pressed and let go with `modifiers`.
fn key(key: egui::Key, modifiers: egui::Modifiers) -> Vec<egui::Event> {
    [true, false]
        .into_iter()
        .map(|pressed| egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers,
        })
        .collect()
}

/// Type `name` over the whole of the field holding the keyboard, then
/// press `finish`.
fn retype(user: &mut User, name: &str, finish: egui::Key) {
    user.frame(key(egui::Key::A, egui::Modifiers::COMMAND));
    user.frame(vec![egui::Event::Text(name.to_owned())]);
    user.frame(key(finish, egui::Modifiers::NONE));
    user.settle();
}

/// Press the menu row named `name` nearest `near`, among everything else on
/// screen that says the same.
fn choose(user: &mut User, name: &str, near: egui::Pos2) {
    let at = user
        .named
        .iter()
        .filter(|(candidate, _)| candidate == name)
        .map(|(_, rect)| rect.center())
        .min_by(|a, b| a.distance(near).total_cmp(&b.distance(near)))
        .unwrap_or_else(|| panic!("no menu row named {name:?}"));
    user.press(at, egui::PointerButton::Primary);
    user.settle();
}

/// Right-click the row named `row` and press its menu's `choice`.
fn row_menu(user: &mut User, row: &str, choice: &str) {
    let at = user.expect(row).center();
    user.press(at, egui::PointerButton::Secondary);
    user.settle();
    choose(user, choice, at);
}

/// One sheet is the drawing itself, so the tree is drawn only for a drawing
/// of more than one, a row to a sheet, its page number before its name.
#[test]
fn the_tree_lists_the_sheets_of_a_drawing_of_more_than_one() {
    let single = drawing(&["Input stage"]);
    assert!(
        single.find("Resize the design tree").is_none(),
        "one sheet has no tree"
    );
    assert!(single.find("1 Input stage").is_none());

    let user = drawing(&["Input stage", "Output stage"]);
    let divider = user.expect("Resize the design tree");
    let first = user.expect("1 Input stage");
    let second = user.expect("2 Output stage");
    assert!(first.bottom() <= second.top() && second.bottom() <= divider.bottom());
}

/// The page marker follows the sheet the commands page to.
#[test]
fn the_sheet_on_the_canvas_is_marked_and_follows_the_page_commands() {
    let mut user = drawing(&["Input stage", "Output stage"]);
    let t = Tokens::get(&user.ctx);
    assert_eq!(page_ink(&user, "1 Input stage"), Some(t.color.accent));
    assert_eq!(page_ink(&user, "2 Output stage"), Some(t.color.text_dim));

    user.app.execute_command_key(SheetsCommand::NextSheet.key());
    user.settle();
    assert_eq!(on_canvas(&user), "Output stage");
    assert_eq!(page_ink(&user, "2 Output stage"), Some(t.color.accent));
    assert_eq!(page_ink(&user, "1 Input stage"), Some(t.color.text_dim));

    user.app.execute_command_key(SheetsCommand::NewSheet.key());
    user.settle();
    assert_eq!(sheet_names(&user).len(), 3);
    assert!(
        user.find(&format!("3 {}", on_canvas(&user))).is_some(),
        "a sheet the command adds is listed at its page"
    );
}

#[test]
fn a_click_on_a_row_shows_its_sheet() {
    let mut user = drawing(&["Input stage", "Output stage"]);
    user.click("2 Output stage");
    assert_eq!(on_canvas(&user), "Output stage");
    user.click("1 Input stage");
    assert_eq!(on_canvas(&user), "Input stage");
}

/// A row dragged down the tree and let go over another puts its sheet at
/// that page.
#[test]
fn dragging_a_row_reorders_the_pages() {
    let mut user = drawing(&["Input stage", "Output stage", "Bias"]);
    let from = user.expect("1 Input stage").center();
    let to = user.expect("3 Bias").center();
    user.frame(vec![
        egui::Event::PointerMoved(from),
        egui::Event::PointerButton {
            pos: from,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        },
    ]);
    for step in 1..=12 {
        let at = from + (to - from) * (step as f32 / 12.0);
        user.frame(vec![egui::Event::PointerMoved(at)]);
    }
    user.frame(vec![egui::Event::PointerButton {
        pos: to,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    }]);
    user.settle();
    assert_eq!(sheet_names(&user), ["Output stage", "Bias", "Input stage"]);
    assert!(user.find("3 Input stage").is_some());
    assert_eq!(
        on_canvas(&user),
        "Input stage",
        "a drag shows no other sheet"
    );
}

/// F2 on the row holding the keyboard, or a double-click, puts the name in
/// a field where it stands: Enter keeps what was typed and Escape gives it
/// up.
#[test]
fn f2_or_a_double_click_renames_a_sheet_where_its_name_stands() {
    let mut user = drawing(&["Input stage", "Output stage"]);
    user.click("1 Input stage");
    assert_eq!(
        user.focused.as_deref(),
        Some("1 Input stage"),
        "the row pressed takes the keyboard"
    );
    user.frame(key(egui::Key::F2, egui::Modifiers::NONE));
    user.settle();
    assert!(
        user.find("1 Input stage").is_none(),
        "the row's name stands in a field"
    );
    retype(&mut user, "Front end", egui::Key::Enter);
    assert_eq!(sheet_names(&user), ["Front end", "Output stage"]);
    assert!(user.find("1 Front end").is_some());

    let row = user.expect("2 Output stage").center();
    user.press(row, egui::PointerButton::Primary);
    user.press(row, egui::PointerButton::Primary);
    user.settle();
    retype(&mut user, "Thrown away", egui::Key::Escape);
    assert_eq!(sheet_names(&user), ["Front end", "Output stage"]);
    assert!(user.find("2 Output stage").is_some());
}

/// The row's menu adds a sheet after it, and deletes it: at once when it
/// is empty, and after the confirmation when it holds objects.
#[test]
fn the_row_menu_adds_a_sheet_after_it_and_deletes_it() {
    let mut user = drawing(&["Input stage", "Output stage"]);
    row_menu(&mut user, "1 Input stage", "New sheet");
    let names = sheet_names(&user);
    assert_eq!(names.len(), 3);
    assert_eq!(
        names[1],
        on_canvas(&user),
        "the new sheet follows the row and is shown"
    );

    row_menu(&mut user, "3 Output stage", "Delete");
    assert_eq!(sheet_names(&user).len(), 2, "an empty sheet goes at once");
    assert!(user.app.state.sheets.delete_sheet.is_none());

    row_menu(&mut user, "1 Input stage", "Delete\u{2026}");
    assert_eq!(sheet_names(&user).len(), 2, "a sheet holding objects asks");
    assert!(
        user.app.state.sheets.delete_sheet.is_some(),
        "the delete waits for its confirmation"
    );
}

/// A search finds the sheets whose names hold it, under a heading that is
/// drawn only while there is one.
#[test]
fn a_search_finds_sheets_by_name() {
    let mut user = drawing(&["Input stage", "Output stage", "Bias"]);
    *user
        .app
        .state
        .workbench
        .navigator_trees
        .filter_mut(Workspace::Design) = "out".to_owned();
    user.settle();
    assert!(user.find("2 Output stage").is_some());
    assert!(user.find("1 Input stage").is_none());
    assert!(user.find("3 Bias").is_none());

    *user
        .app
        .state
        .workbench
        .navigator_trees
        .filter_mut(Workspace::Design) = "stage".to_owned();
    user.settle();
    assert!(user.find("Sheets, 2").is_some());
    *user
        .app
        .state
        .workbench
        .navigator_trees
        .filter_mut(Workspace::Design) = "nothing like it".to_owned();
    user.settle();
    assert!(user.find("1 Input stage").is_none());
    assert!(user.find("Nothing matches nothing like it.").is_some());
}

/// The sheet selector sits between the tabs and the drawing.
fn sheet_selector(user: &User, sheet: &str) -> Option<egui::Rect> {
    let canvas = user.expect("Schematic canvas");
    user.named
        .iter()
        .find(|(name, rect)| {
            name == sheet
                && canvas.x_range().contains(rect.center().x)
                && rect.bottom() <= canvas.top()
        })
        .map(|(_, rect)| *rect)
}

/// The document header names the sheet in front. A press on it lists the
/// drawing's sheets and New sheet. A sheet picked there is shown, and the
/// canvas keeps the keyboard, so Page Down pages on from it.
#[test]
fn the_header_names_the_sheet_in_front_and_picks_another() {
    let mut user = drawing(&["Input stage", "Output stage", "Bias"]);
    let canvas = user.expect("Schematic canvas");
    let at = sheet_selector(&user, "Input stage")
        .expect("the selector names the sheet in front")
        .center();

    let tab = user.expect("top \u{b7} Schematic");
    assert!(
        at.y > tab.bottom() && at.y < canvas.top(),
        "sheet navigation stays below the tabs"
    );
    user.press(at, egui::PointerButton::Primary);
    user.settle();
    for row in ["1 Input stage", "2 Output stage", "3 Bias", "New sheet"] {
        assert!(
            user.named
                .iter()
                .any(|(name, rect)| name == row && canvas.contains(rect.center())),
            "the picker lists {row:?}"
        );
    }
    choose(&mut user, "2 Output stage", at);
    assert_eq!(on_canvas(&user), "Output stage");
    assert!(
        sheet_selector(&user, "Output stage").is_some(),
        "the selector follows"
    );

    user.frame(key(egui::Key::PageDown, egui::Modifiers::NONE));
    user.settle();
    assert_eq!(on_canvas(&user), "Bias", "Page Down pages on from the pick");
    let at = sheet_selector(&user, "Bias")
        .expect("the selector follows")
        .center();

    user.press(at, egui::PointerButton::Primary);
    user.settle();
    choose(&mut user, "New sheet", at);
    let names = sheet_names(&user);
    assert_eq!(names.len(), 4);
    assert_eq!(
        names[3],
        on_canvas(&user),
        "the new sheet follows the one in front"
    );
}

/// One sheet needs neither a path nor a sheet selector.
#[test]
fn a_single_sheet_root_has_no_extra_navigation() {
    let user = drawing(&["Input stage"]);
    assert!(
        user.find("schematic").is_none(),
        "the tab already names the view"
    );
    assert!(sheet_selector(&user, "Input stage").is_none());
}

/// A name another sheet has is refused where it was typed: Enter leaves the
/// field open, holding the name, with why under it, and what is typed next
/// goes on from that name.
#[test]
fn a_sheet_name_already_taken_stays_in_its_field_with_why() {
    let mut user = drawing(&["Input stage", "Output stage"]);
    user.click("1 Input stage");
    user.frame(key(egui::Key::F2, egui::Modifiers::NONE));
    user.settle();
    retype(&mut user, "Output stage", egui::Key::Enter);

    assert_eq!(sheet_names(&user), ["Input stage", "Output stage"]);
    assert!(
        user.find("1 Input stage").is_none(),
        "the name stays in its field"
    );
    assert!(
        user.find("Another sheet is already named \u{201c}Output stage\u{201d}.")
            .is_some(),
        "why stands under the field: {:?}",
        user.named
    );

    user.frame(key(egui::Key::End, egui::Modifiers::NONE));
    user.frame(vec![egui::Event::Text(" 2".to_owned())]);
    user.frame(key(egui::Key::Enter, egui::Modifiers::NONE));
    user.settle();
    assert_eq!(sheet_names(&user), ["Output stage 2", "Output stage"]);
}
