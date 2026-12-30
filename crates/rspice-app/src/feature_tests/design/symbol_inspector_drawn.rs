//! The symbol inspector's fields drawn through a whole application: undo grouping and
//! stale document or selection targets.

use crate::workbench::RSpiceApp;
use rspice_app_design::workbench::app::actions::workspace::symbol_document::active_symbol_label_parameters;
use rspice_app_design::workbench::design::inspector::symbol::*;
use rspice_app_state::state::{
    Cell, CellViewRef, Library, Point, SymbolDocument, SymbolEditorMetadata, SymbolShape, View,
    ViewType,
};
use rspice_design::symbol::{
    SymbolDash, SymbolFill, SymbolStroke, SymbolStyle, SymbolTextAlign, SymbolTextRotation,
    SymbolTextSize,
};
use rspice_schematic_editor::symbol_editor::inspector::{self, SymbolInspectorRequest};
use rspice_schematic_editor::symbol_editor::interaction::SymbolEditCapabilities;
use rspice_schematic_editor::symbol_editor::session::SymbolSelection;
use rspice_ui_kit::panels::panel_body;
use rspice_ui_kit::raster::HeadlessContext as _;
use std::collections::HashMap;

#[test]
fn symbol_field_typing_survives_passive_window_projection() {
    use rspice_app_workbench::workbench::state::workbench_session::WorkspaceDocumentId;

    let mut editor = Editor::new();
    let before = editor
        .app
        .state
        .model
        .load_active_symbol_document()
        .unwrap();
    let symbol = editor.app.state.model.workspace.content.active_view.clone();
    let schematic = CellViewRef::new("work", "amp", "schematic");
    let primary = editor.app.state.workbench.window_session.primary();
    let layout = editor.app.state.workbench.current_workspace_layout();
    let secondary = editor
        .app
        .state
        .workbench
        .window_session
        .detach_document(
            WorkspaceDocumentId::CellView(schematic.clone()),
            "Other",
            layout,
            false,
        )
        .unwrap();
    editor.pass(Vec::new());
    editor.click("Center X");
    editor.replace("1");
    editor
        .app
        .state
        .workbench
        .window_session
        .set_current(secondary)
        .unwrap();
    editor.app.state.open_workspace_view(schematic);
    editor
        .app
        .state
        .workbench
        .window_session
        .set_current(primary)
        .unwrap();
    editor.app.state.open_workspace_view(symbol.clone());
    editor.pass(vec![egui::Event::Text("2".into())]);
    let after = editor
        .app
        .state
        .model
        .load_active_symbol_document()
        .unwrap();
    assert!(matches!(&after.body[0], SymbolShape::Circle { center, .. } if center.x == 48));
    assert_eq!(
        editor
            .app
            .state
            .design
            .symbol
            .history
            .undo_depth(&symbol.key()),
        1
    );
    assert!(editor.app.state.undo_active_symbol_document().unwrap());
    assert_eq!(
        editor
            .app
            .state
            .model
            .load_active_symbol_document()
            .unwrap(),
        before
    );
}

#[test]
fn symbol_field_focus_and_unfinished_text_do_not_leak_to_another_document() {
    let mut editor = Editor::new();
    let symbol = editor.app.state.model.workspace.content.active_view.clone();
    let other = CellViewRef::new("work", "other", "symbol");
    let before = editor
        .app
        .state
        .model
        .load_active_symbol_document()
        .unwrap();
    let mut cell = Cell::new("other");
    cell.add_view(View::new("symbol", ViewType::Symbol));
    editor
        .app
        .state
        .model
        .library_manager
        .get_library_mut("work")
        .unwrap()
        .add_cell(cell);
    editor.app.state.open_workspace_view(other.clone());
    editor
        .app
        .state
        .store_active_symbol_editor_bundle(&before, &SymbolEditorMetadata::for_document(&before))
        .unwrap();
    editor.app.state.open_workspace_view(symbol);
    editor.app.state.design.symbol.editor.select_shape(0);
    editor.pass(Vec::new());
    editor.click("Center X");
    editor.replace("-");
    editor.app.state.open_workspace_view(other.clone());
    editor.app.state.design.symbol.editor.select_shape(0);
    editor.pass(vec![egui::Event::Text("5".into())]);
    assert_eq!(
        editor
            .app
            .state
            .model
            .load_active_symbol_document()
            .unwrap(),
        before
    );
    assert_eq!(
        editor
            .app
            .state
            .design
            .symbol
            .history
            .undo_depth(&other.key()),
        0
    );
    editor.click("Center X");
    editor.replace("6.25");
    let after = editor
        .app
        .state
        .model
        .load_active_symbol_document()
        .unwrap();
    assert!(matches!(&after.body[0], SymbolShape::Circle { center, .. } if center.x == 25));
    assert!(editor.app.state.undo_active_symbol_document().unwrap());
    assert_eq!(
        editor
            .app
            .state
            .model
            .load_active_symbol_document()
            .unwrap(),
        before
    );
}

#[test]
fn symbol_coordinate_typing_is_one_undo_group_until_focus_changes() {
    let mut editor = Editor::new();
    let before = editor
        .app
        .state
        .model
        .load_active_symbol_document()
        .unwrap();
    editor.pass(Vec::new());
    editor.click("Center X");
    editor.replace("1");
    editor.replace("12");
    let key = editor.app.state.model.workspace.content.active_key();
    assert_eq!(editor.app.state.design.symbol.history.undo_depth(&key), 1);
    let after = editor
        .app
        .state
        .model
        .load_active_symbol_document()
        .unwrap();
    assert!(matches!(&after.body[0], SymbolShape::Circle { center, .. } if center.x == 48));
    editor.click("Center Y");
    editor.replace("30");
    assert_eq!(editor.app.state.design.symbol.history.undo_depth(&key), 2);
    let after_y = editor
        .app
        .state
        .model
        .load_active_symbol_document()
        .unwrap();
    editor
        .app
        .state
        .open_workspace_view(CellViewRef::new("work", "amp", "schematic"));
    editor
        .app
        .state
        .open_workspace_view(CellViewRef::new("work", "amp", "symbol"));
    editor.pass(Vec::new());
    editor.click("Center Y");
    editor.replace("40");
    assert_eq!(editor.app.state.design.symbol.history.undo_depth(&key), 3);
    assert!(editor.app.state.undo_active_symbol_document().unwrap());
    assert_eq!(
        editor
            .app
            .state
            .model
            .load_active_symbol_document()
            .unwrap(),
        after_y
    );
    assert!(editor.app.state.undo_active_symbol_document().unwrap());
    assert_eq!(
        editor
            .app
            .state
            .model
            .load_active_symbol_document()
            .unwrap(),
        after
    );
    assert!(editor.app.state.undo_active_symbol_document().unwrap());
    assert_eq!(
        editor
            .app
            .state
            .model
            .load_active_symbol_document()
            .unwrap(),
        before
    );
}

#[test]
fn unfinished_symbol_field_does_not_follow_a_different_selection_or_view() {
    let mut editor = Editor::new();
    editor.pass(Vec::new());
    editor.click("Center X");
    editor.replace("-");
    assert!(!editor.app.state.can_undo_active_symbol_document());
    editor.app.state.design.symbol.editor.select_shape(1);
    editor.pass(Vec::new());
    editor.click("Center X");
    editor.replace("35");
    let after = editor
        .app
        .state
        .model
        .load_active_symbol_document()
        .unwrap();
    assert!(matches!(&after.body[0], SymbolShape::Circle { center, .. } if center.x == 0));
    assert!(matches!(&after.body[1], SymbolShape::Circle { center, .. } if center.x == 140));
    assert_eq!(
        editor
            .app
            .state
            .design
            .symbol
            .history
            .undo_depth(&editor.app.state.model.workspace.content.active_key()),
        1
    );

    editor.replace("-");
    editor
        .app
        .state
        .open_workspace_view(CellViewRef::new("work", "amp", "schematic"));
    editor
        .app
        .state
        .open_workspace_view(CellViewRef::new("work", "amp", "symbol"));
    editor.pass(Vec::new());
    assert_eq!(
        editor
            .app
            .state
            .model
            .load_active_symbol_document()
            .unwrap(),
        after
    );
}

/// Each row of a selected pin changes that one field and nothing else: its
/// lead length (never below zero), whether its name shows, its style and its
/// orientation.
#[test]
fn each_pin_row_changes_only_its_own_field() {
    use rspice_app_state::state::{PortDirection, SymbolPin, SymbolPinSide};
    use rspice_design_model::symbol_pin::SymbolPinStyle;
    let mut editor = Editor::new();
    let mut document = editor
        .app
        .state
        .model
        .load_active_symbol_document()
        .unwrap();
    document.pins.push(
        SymbolPin::new("IN", PortDirection::In, Some(Point::new(-40, 0)))
            .with_side(SymbolPinSide::Left),
    );
    editor
        .app
        .state
        .store_active_symbol_editor_bundle(
            &document,
            &SymbolEditorMetadata::for_document(&document),
        )
        .unwrap();
    editor.app.state.design.symbol.editor.select_pin("IN");
    editor.pass(Vec::new());
    // A pin on the body's left points its lead right, into the body.
    assert_eq!(editor.values["Orientation"], "Right");
    assert_eq!(editor.values["Style"], "Plain");
    let pin = |editor: &Editor| {
        editor
            .app
            .state
            .model
            .load_active_symbol_document()
            .unwrap()
            .pin("IN")
            .cloned()
            .unwrap()
    };
    let mut expected = pin(&editor);

    editor.click("Lead length");
    editor.replace("0");
    expected.length = 0;
    assert_eq!(pin(&editor), expected);
    editor.replace("-5");
    assert_eq!(
        pin(&editor),
        expected,
        "a lead cannot run away from the body"
    );

    editor.click("Name shown");
    expected.name_hidden = true;
    assert_eq!(pin(&editor), expected);

    // A menu lays itself out unseen the frame it opens; its choices take
    // clicks from the next.
    editor.click("Style");
    editor.pass(Vec::new());
    editor.click("Inverted clock");
    expected.style = SymbolPinStyle::InvertedClock;
    assert_eq!(pin(&editor), expected);

    // A pin on the top of the body points its lead down into it.
    editor.click("Orientation");
    editor.pass(Vec::new());
    editor.click("Down");
    expected.side = SymbolPinSide::Top;
    assert_eq!(pin(&editor), expected);
}

/// A pin's name is taken when its field is left, as one undo step, so no
/// placed copy ever holds a half-typed name; Escape gives the text up, and a
/// name no pin can have is given up with the field.
#[test]
fn a_typed_pin_name_is_taken_once_the_field_is_left() {
    use rspice_app_state::state::{PortDirection, SymbolPin, SymbolPinSide};
    let mut editor = Editor::new();
    let load = |editor: &Editor| {
        let model = &editor.app.state.model;
        model.load_active_symbol_document().unwrap()
    };
    let mut document = load(&editor);
    document.pins.push(
        SymbolPin::new("OUT", PortDirection::Out, Some(Point::new(40, 0)))
            .with_side(SymbolPinSide::Right),
    );
    let metadata = SymbolEditorMetadata::for_document(&document);
    let state = &mut editor.app.state;
    state
        .store_active_symbol_editor_bundle(&document, &metadata)
        .unwrap();
    state.design.symbol.editor.select_pin("OUT");
    editor.pass(Vec::new());
    let name = |editor: &Editor| load(editor).pins[0].name.clone();
    let key = editor.app.state.model.workspace.content.active_key();
    let steps = |editor: &Editor| editor.app.state.design.symbol.history.undo_depth(&key);

    editor.click("Name");
    editor.replace("V");
    for letter in ["O", "U", "T"] {
        editor.pass(vec![egui::Event::Text(letter.to_owned())]);
    }
    assert_eq!((name(&editor), steps(&editor)), ("OUT".to_owned(), 0));
    editor.click("Name shown");
    assert_eq!(name(&editor), "VOUT");
    assert_eq!(steps(&editor), 2, "the name, and the switch that took it");

    for (typed, key) in [("AUX", egui::Key::Escape), ("V OUT", egui::Key::Enter)] {
        editor.click("Name");
        editor.replace(typed);
        editor.pass(vec![egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        editor.pass(Vec::new());
        assert_eq!((name(&editor), steps(&editor)), ("VOUT".to_owned(), 2));
    }
}

/// Two pins selected: a row they share shows its value, one they differ on
/// is left empty, and an edit sets both pins as one undo step named for
/// them. A move that would stand one terminal on the other is refused.
#[test]
fn a_pin_row_sets_every_selected_pin_as_one_undo_step() {
    use rspice_app_state::state::{PortDirection, SymbolPin, SymbolPinSide};
    let mut editor = Editor::new();
    let key = editor.app.state.model.workspace.content.active_key();
    let mut document = editor
        .app
        .state
        .model
        .load_active_symbol_document()
        .unwrap();
    document.pins.extend([
        SymbolPin::new("IN", PortDirection::In, Some(Point::new(-40, 0)))
            .with_side(SymbolPinSide::Left),
        SymbolPin::new("OUT", PortDirection::Out, Some(Point::new(40, 0)))
            .with_side(SymbolPinSide::Right),
    ]);
    editor
        .app
        .state
        .store_active_symbol_editor_bundle(
            &document,
            &SymbolEditorMetadata::for_document(&document),
        )
        .unwrap();
    let mut both = SymbolSelection::default();
    both.pins.extend(["IN".to_owned(), "OUT".to_owned()]);
    editor.app.state.design.symbol.editor.set_selection(both);
    editor.pass(Vec::new());
    assert_eq!(editor.values["Y"], "0");
    assert_eq!(editor.values["Orientation"], "Mixed");
    assert_eq!(editor.values["Style"], "Plain");
    assert_eq!(editor.values.get("X").map_or("", String::as_str), "");
    let pins = |editor: &Editor| {
        editor
            .app
            .state
            .model
            .load_active_symbol_document()
            .unwrap()
            .pins
    };

    editor.click("Lead length");
    editor.replace("7.5");
    assert!(pins(&editor).iter().all(|pin| pin.length == 30));
    let history = &editor.app.state.design.symbol.history;
    assert_eq!(history.undo_depth(&key), 1);
    assert_eq!(history.undo_step(&key), Some("Set lead length of 2 pins"));

    // Both terminals on one X would stand them on each other.
    editor.click("X");
    editor.replace("0");
    assert_eq!(
        pins(&editor)
            .iter()
            .map(|pin| pin.position.unwrap().x)
            .collect::<Vec<_>>(),
        [-40, 40]
    );
    assert_eq!(editor.app.state.design.symbol.history.undo_depth(&key), 1);
}

/// A selected shape's rows each change one measure: a rectangle's Width
/// moves its right side alone and refuses nothing, a line's point row moves
/// that point's one coordinate, Add point puts a point a terminal step past
/// the last, and Closed closes a line that has three.
#[test]
fn shape_geometry_rows_each_change_one_measure() {
    let mut editor = Editor::new();
    let mut document = editor
        .app
        .state
        .model
        .load_active_symbol_document()
        .unwrap();
    document.body = vec![
        SymbolShape::Rectangle {
            min: Point::new(-20, -10),
            max: Point::new(20, 10),
            style: Default::default(),
        },
        SymbolShape::Polyline {
            points: vec![Point::origin(), Point::new(30, 0)],
            closed: false,
            style: Default::default(),
        },
    ];
    editor
        .app
        .state
        .store_active_symbol_editor_bundle(
            &document,
            &SymbolEditorMetadata::for_document(&document),
        )
        .unwrap();
    editor.app.state.design.symbol.editor.select_shape(0);
    editor.pass(Vec::new());
    let body = |editor: &Editor| {
        editor
            .app
            .state
            .model
            .load_active_symbol_document()
            .unwrap()
            .body
    };
    let widened = SymbolShape::Rectangle {
        min: Point::new(-20, -10),
        max: Point::new(40, 10),
        style: Default::default(),
    };

    editor.click("Width");
    editor.replace("15");
    assert_eq!(body(&editor)[0], widened);
    editor.replace("0");
    assert_eq!(body(&editor)[0], widened, "a rectangle keeps some width");

    editor.app.state.design.symbol.editor.select_shape(1);
    editor.pass(Vec::new());
    editor.click("Point 2 Y");
    editor.replace("5");
    let mut points = vec![Point::origin(), Point::new(30, 20)];
    assert_eq!(
        body(&editor)[1],
        SymbolShape::Polyline {
            points: points.clone(),
            closed: false,
            style: Default::default(),
        }
    );

    editor.click("Add point");
    points.push(Point::new(40, 20));
    assert_eq!(
        body(&editor)[1],
        SymbolShape::Polyline {
            points: points.clone(),
            closed: false,
            style: Default::default(),
        }
    );

    // The new point's row pushes the switch down; a click goes where the
    // switch is drawn now.
    editor.pass(Vec::new());
    editor.click("Closed");
    assert_eq!(
        body(&editor),
        vec![
            widened,
            SymbolShape::Polyline {
                points,
                closed: true,
                style: Default::default(),
            }
        ]
    );
}

/// Several shapes selected: each style row edits every one of them as one
/// undo step named for the row, and reads "Mixed" while they disagree.
#[test]
fn a_style_row_restyles_every_selected_shape_as_one_undo_step() {
    let mut editor = Editor::new();
    let key = editor.app.state.model.workspace.content.active_key();
    let styles = |editor: &Editor| {
        editor
            .app
            .state
            .model
            .load_active_symbol_document()
            .unwrap()
            .body
            .iter()
            .map(|shape| shape.style().unwrap())
            .collect::<Vec<_>>()
    };
    let select_both = |editor: &mut Editor| {
        let mut both = SymbolSelection::default();
        both.shapes.extend([0, 1]);
        editor.app.state.design.symbol.editor.set_selection(both);
        editor.pass(Vec::new());
    };
    // A frame after each pick for the closing menu to leave the row below it
    // free, as a pointer travelling to the next row gives it.
    let pick = |editor: &mut Editor, row: &str, option: &str| {
        editor.click(row);
        editor.pass(Vec::new());
        editor.click(option);
        editor.pass(Vec::new());
    };

    select_both(&mut editor);
    assert_eq!(editor.values["Stroke"], "Normal");
    pick(&mut editor, "Stroke", "Heavy");
    assert!(
        styles(&editor)
            .iter()
            .all(|style| style.stroke == SymbolStroke::Heavy)
    );
    let history = |editor: &Editor| {
        let history = &editor.app.state.design.symbol.history;
        (
            history.undo_depth(&key),
            history.undo_step(&key).map(str::to_owned),
        )
    };
    assert_eq!(history(&editor), (1, Some("Set stroke".to_owned())));

    editor.app.state.design.symbol.editor.select_shape(1);
    editor.pass(Vec::new());
    pick(&mut editor, "Dash", "Dashed");
    assert_eq!(history(&editor), (2, Some("Set dash".to_owned())));
    select_both(&mut editor);
    assert_eq!(editor.values["Dash"], "Mixed");
    assert_eq!(editor.values["Stroke"], "Heavy");

    pick(&mut editor, "Dash", "Dotted");
    pick(&mut editor, "Fill", "Solid");
    let both = SymbolStyle {
        stroke: SymbolStroke::Heavy,
        dash: SymbolDash::Dotted,
        fill: SymbolFill::Solid,
    };
    assert_eq!(styles(&editor), [both, both]);
    assert_eq!(history(&editor), (4, Some("Set fill".to_owned())));

    assert!(editor.app.state.undo_active_symbol_document().unwrap());
    assert!(
        styles(&editor)
            .iter()
            .all(|style| style.fill == SymbolFill::None && style.dash == SymbolDash::Dotted)
    );

    // A background is the third way to fill: a light shade under a body.
    // The undo lands between frames, as a command does; a frame shows the
    // undone shapes before the pointer reaches the row, as the app repaints.
    editor.pass(Vec::new());
    pick(&mut editor, "Fill", "Background");
    assert!(
        styles(&editor)
            .iter()
            .all(|style| style.fill == SymbolFill::Background)
    );
}

/// The Rotation row turns a selected text run to read upward, as one undo
/// step named for it.
#[test]
fn the_rotation_row_turns_a_text_run_as_one_named_undo_step() {
    let mut editor = Editor::new();
    let key = editor.app.state.model.workspace.content.active_key();
    let document = SymbolDocument {
        body: vec![SymbolShape::Text {
            anchor: Point::origin(),
            text: "OTA".to_owned(),
            size: SymbolTextSize::Normal,
            align: SymbolTextAlign::Left,
            rotation: SymbolTextRotation::R0,
        }],
        ..Default::default()
    };
    editor
        .app
        .state
        .store_active_symbol_editor_bundle(
            &document,
            &SymbolEditorMetadata::for_document(&document),
        )
        .unwrap();
    editor.app.state.design.symbol.editor.select_shape(0);
    editor.pass(Vec::new());
    assert_eq!(editor.values["Rotation"], "0\u{b0}");

    editor.click("Rotation");
    editor.pass(Vec::new());
    editor.click("90\u{b0}");

    let turned = editor
        .app
        .state
        .model
        .load_active_symbol_document()
        .unwrap();
    assert!(
        matches!(
            &turned.body[0],
            SymbolShape::Text {
                rotation: SymbolTextRotation::R90,
                ..
            }
        ),
        "{:?}",
        turned.body[0]
    );
    let history = &editor.app.state.design.symbol.history;
    assert_eq!(history.undo_depth(&key), 1);
    assert_eq!(history.undo_step(&key), Some("Rotate text"));
}

/// Nothing selected, the Symbol section has a switch for each parameter the
/// cell declares to its instances. Turning one on places a label lettered
/// with the parameter's default below the value; turning it off hides that
/// label, which keeps its place; each flip is one undo step named for it,
/// and the section stays in front for the next switch.
#[test]
fn a_parameter_switch_letters_it_on_placed_parts() {
    let mut editor = Editor::new();
    let key = editor.app.state.model.workspace.content.active_key();
    editor
        .app
        .state
        .model
        .library_manager
        .get_library_mut("work")
        .unwrap()
        .get_cell_mut("amp")
        .unwrap()
        .metadata
        .insert(
            "cdf.parameter_contract".to_owned(),
            r#"[{"name":"W","default":"1u"},{"name":"L","default":"180n"}]"#.to_owned(),
        );
    editor
        .app
        .state
        .design
        .symbol
        .editor
        .set_selection(SymbolSelection::default());
    editor.pass(Vec::new());
    assert!(editor.controls.contains_key("L"));

    editor.click("W");
    let document = editor
        .app
        .state
        .model
        .load_active_symbol_document()
        .unwrap();
    let added = document.body.len() - 1;
    let SymbolShape::Label {
        parameter,
        default,
        shown,
        anchor,
        ..
    } = &document.body[added]
    else {
        panic!("no label was placed: {:?}", document.body[added]);
    };
    assert_eq!(
        (parameter.as_str(), default.as_str(), *shown),
        ("W", "1u", true)
    );
    assert!(
        anchor.y > document.value_anchor.y,
        "a new label goes below the value"
    );
    assert!(
        editor
            .app
            .state
            .design
            .symbol
            .editor
            .effective_selection()
            .is_empty()
    );
    let step = |editor: &Editor| {
        let history = &editor.app.state.design.symbol.history;
        (
            history.undo_depth(&key),
            history.undo_step(&key).map(str::to_owned),
        )
    };
    assert_eq!(step(&editor), (1, Some("Show label W".to_owned())));

    editor.click("W");
    let label = |editor: &Editor| {
        let body = editor
            .app
            .state
            .model
            .load_active_symbol_document()
            .unwrap()
            .body;
        (body.len(), body[added].clone())
    };
    let (shapes, hidden) = label(&editor);
    assert_eq!(shapes, added + 1);
    assert!(matches!(hidden, SymbolShape::Label { shown: false, .. }));
    assert_eq!(step(&editor), (2, Some("Hide label W".to_owned())));

    editor.click("W");
    let (shapes, shown) = label(&editor);
    assert_eq!(shapes, added + 1, "the hidden label is shown again");
    assert!(matches!(shown, SymbolShape::Label { shown: true, .. }));
    assert_eq!(step(&editor), (3, Some("Show label W".to_owned())));
}

/// Nothing selected, the Reference prefix row sets the letters every part
/// placed from the symbol is named with, as one undo step. Text that is not
/// one to eight letters is not taken.
#[test]
fn the_reference_prefix_row_sets_what_placement_names_parts_with() {
    let mut editor = Editor::new();
    let key = editor.app.state.model.workspace.content.active_key();
    let prefix = |editor: &Editor| {
        let document = editor
            .app
            .state
            .model
            .load_active_symbol_document()
            .unwrap();
        rspice_app_design::workbench::app::actions::workspace::symbol_document::load_active_symbol_editor_metadata(
            &editor.app.state.model,
            &document,
        )
        .unwrap()
        .reference_prefix
    };
    editor
        .app
        .state
        .design
        .symbol
        .editor
        .set_selection(SymbolSelection::default());
    editor.pass(Vec::new());
    assert_eq!(editor.values["Reference prefix"], "X");

    editor.click("Reference prefix");
    editor.replace("u");
    assert_eq!(prefix(&editor), "U");
    let history = &editor.app.state.design.symbol.history;
    assert_eq!(history.undo_depth(&key), 1);
    assert_eq!(history.undo_step(&key), Some("Set reference prefix"));

    editor.replace("U2");
    assert_eq!(prefix(&editor), "U");
    assert!(editor.app.state.undo_active_symbol_document().unwrap());
    assert_eq!(prefix(&editor), "X");
}

pub(crate) struct Editor {
    ctx: egui::Context,
    pub(crate) app: RSpiceApp,
    controls: HashMap<String, egui::Rect>,
    /// What each labelled control last read, such as a combo's choice.
    values: HashMap<String, String>,
}

impl Editor {
    pub(crate) fn new() -> Self {
        let ctx = egui::Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        ctx.enable_accesskit();
        let mut app = RSpiceApp::test_instance();
        let state = &mut app.state;
        let mut library = Library::new("work");
        let mut cell = Cell::new("amp");
        cell.add_view(View::new("schematic", ViewType::Schematic));
        cell.add_view(View::new("symbol", ViewType::Symbol));
        library.add_cell(cell);
        state.model.library_manager.add_library(library);
        state.open_workspace_view(CellViewRef::new("work", "amp", "symbol"));
        let document = SymbolDocument {
            body: vec![
                SymbolShape::Circle {
                    center: Point::origin(),
                    radius: 10,
                    style: Default::default(),
                },
                SymbolShape::Circle {
                    center: Point::new(100, 0),
                    radius: 20,
                    style: Default::default(),
                },
            ],
            ..Default::default()
        };
        state
            .store_active_symbol_editor_bundle(
                &document,
                &SymbolEditorMetadata::for_document(&document),
            )
            .unwrap();
        state.design.symbol.editor.select_shape(0);
        Self {
            ctx,
            app,
            controls: HashMap::new(),
            values: HashMap::new(),
        }
    }

    pub(crate) fn frame(&mut self, events: Vec<egui::Event>) -> SymbolInspectorRequest {
        let source = rspice_app_design::workbench::app::actions::workspace::symbol_document::symbol_editor_request_source(
            &self.app.state.model,
            &self.app.state.workbench,
        );
        rspice_schematic_editor::symbol_editor::interaction::bind_canvas_source(
            &mut self.app.state.design.symbol.editor,
            source,
        );
        let mut request = None;
        let output = self.ctx.run_headless(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(360.0, 800.0),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    panel_body(ui, |ui| {
                        let document = self.app.state.model.load_active_symbol_document().unwrap();
                        let metadata = rspice_app_design::workbench::app::actions::workspace::symbol_document::load_active_symbol_editor_metadata(
                            &self.app.state.model,
                            &document,
                        )
                        .unwrap();
                        request = Some(inspector::show(
                            ui,
                            rspice_app_design::workbench::app::actions::workspace::symbol_document::symbol_editor_request_source(
                                &self.app.state.model,
                                &self.app.state.workbench,
                            ),
                            document,
                            metadata,
                            &[],
                            "schematic",
                            &active_symbol_label_parameters(&self.app.state.model),
                            &self.app.state.design.symbol.editor,
                            SymbolEditCapabilities {
                                edit: !self.app.state.model.schematic_edit_read_only(),
                            },
                        ));
                    });
                });
            },
        );
        if let Some(update) = output.platform_output.accesskit_update {
            for (_, node) in update.nodes {
                if let (Some(label), Some(value)) = (node.label(), node.value()) {
                    self.values.insert(label.to_owned(), value.to_owned());
                }
                if let (Some(label), Some(bounds)) = (node.label(), node.bounds()) {
                    self.controls.insert(
                        label.to_owned(),
                        egui::Rect::from_min_max(
                            egui::pos2(bounds.x0 as f32, bounds.y0 as f32),
                            egui::pos2(bounds.x1 as f32, bounds.y1 as f32),
                        ),
                    );
                }
            }
        }
        request.unwrap()
    }

    fn pass(&mut self, events: Vec<egui::Event>) {
        let request = self.frame(events);
        apply_request(&mut self.app.design_cx(), request);
    }

    fn click(&mut self, label: &str) {
        let pos = self.controls[label].center();
        self.pass(vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ]);
        self.pass(vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        }]);
    }

    fn replace(&mut self, text: &str) {
        self.pass(vec![
            egui::Event::Key {
                key: egui::Key::A,
                physical_key: Some(egui::Key::A),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::COMMAND,
            },
            egui::Event::Text(text.to_owned()),
        ]);
    }
}
