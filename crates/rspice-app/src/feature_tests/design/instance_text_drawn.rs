//! A part's name and value on the canvas, through real frames: a click on
//! either takes the part, and a drag moves the text alone, as one undo step,
//! to where the canvas then letters it.

use super::gestures_drawn::Fixture;
use egui::{Event, Modifiers, PointerButton, Pos2, vec2};
use rspice_app_state::state::Component;
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_design::schematic::label_layout::{self, INSTANCE_NAME_WORLD, INSTANCE_VALUE_WORLD};
use rspice_design::schematic::label_position::{InstanceText, LabelPosition};
use rspice_schematic_editor::session::drag::DragType;

fn part(fixture: &Fixture) -> Component {
    fixture.app.state.model.schematic.document().components[0].clone()
}

/// Where the world point `(x, y)` is on the fixture's screen.
fn screen(fixture: &Fixture, x: f32, y: f32) -> Pos2 {
    let editor = &fixture.app.state.model.schematic.session.editor;
    let zoom = editor.zoom as f32;
    fixture.origin
        + vec2(
            editor.pan.0 as f32 + x * zoom,
            editor.pan.1 as f32 + y * zoom,
        )
}

/// The centre of the box the part's `text` takes, in world units.
fn centre(fixture: &Fixture, text: InstanceText) -> (f32, f32) {
    let part = part(fixture);
    let (lettering, size) = match text {
        InstanceText::Name => (part.name.clone(), INSTANCE_NAME_WORLD),
        InstanceText::Value => (part.value.clone(), INSTANCE_VALUE_WORLD),
    };
    let placed = label_layout::instance_text_placement(&part, None, text);
    let rect = label_layout::text_box(placed, &lettering, size);
    (rect.center().x, rect.center().y)
}

fn button(at: Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos: at,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

/// Where the frame painted `text`, if it did.
fn painted(output: &egui::FullOutput, text: &str) -> Option<egui::Rect> {
    fn find(shape: &egui::Shape, text: &str) -> Option<egui::Rect> {
        match shape {
            egui::Shape::Text(run) if run.galley.text() == text => {
                Some(shape.visual_bounding_rect())
            }
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| find(shape, text)),
            _ => None,
        }
    }
    output
        .shapes
        .iter()
        .find_map(|clipped| find(&clipped.shape, text))
}

#[test]
fn shift_drag_previews_a_net_name_then_moves_only_the_text_in_one_step() {
    use rspice_app_state::state::Point;
    let mut fixture = Fixture::new(true);
    let sheet = &mut fixture.app.state.model.schematic;
    let anchor = Point::new(150, 100);
    let id = sheet.add_net_label(anchor, "SCLK".to_owned());
    sheet.clear_undo_history();
    let wires = sheet.document().wires.clone();
    fixture.app.state.sync_active_schematic_to_workspace();
    let output = fixture.frame_output(vec![], true);
    let from = painted(&output, "SCLK").expect("net label").center();
    let to = from + vec2(37.0, -26.0);
    let shifted = |pos, pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::SHIFT,
    };
    let _ = fixture.frame_with_modifiers(
        vec![Event::PointerMoved(from), shifted(from, true)],
        true,
        Modifiers::SHIFT,
    );
    let _ = fixture.frame_with_modifiers(
        vec![Event::PointerMoved(from + vec2(10.0, 0.0))],
        true,
        Modifiers::SHIFT,
    );
    let preview =
        fixture.frame_with_modifiers(vec![Event::PointerMoved(to)], true, Modifiers::SHIFT);
    assert_eq!(
        fixture.app.state.design.interaction.drag.drag_type,
        DragType::MoveNetName(id)
    );
    assert_eq!(
        fixture.app.state.model.schematic.document().net_labels[0].text_offset,
        None
    );
    assert!(painted(&preview, "SCLK").unwrap().center().distance(to) < 2.0);
    let _ = fixture.frame_with_modifiers(vec![shifted(to, false)], true, Modifiers::SHIFT);
    let sheet = &mut fixture.app.state.model.schematic;
    let label = &sheet.document().net_labels[0];
    assert_eq!(label.pos, anchor);
    assert_eq!(label.text_offset, Some(Point::new(37, -26)));
    assert_eq!(sheet.document().wires, wires);
    assert!(!sheet.has_pending_operation());
    assert!(sheet.undo());
    assert_eq!(sheet.document().net_labels[0].text_offset, None);
    assert!(!sheet.can_undo());
}

#[test]
fn dragging_a_parts_value_moves_the_text_alone_as_one_undo_step() {
    let mut fixture = Fixture::new(false);
    let before = part(&fixture);
    let (x, y) = centre(&fixture, InstanceText::Value);
    let from = screen(&fixture, x, y);
    let to = screen(&fixture, x, y + 40.0);

    fixture.frame(vec![Event::PointerMoved(from), button(from, true)], true);
    fixture.frame(vec![Event::PointerMoved(from + vec2(0.0, 10.0))], true);
    fixture.frame(vec![Event::PointerMoved(to)], true);
    assert_eq!(
        fixture.app.state.design.interaction.drag.drag_type,
        DragType::MoveText(before.id, InstanceText::Value),
        "the press on the value picked up the value"
    );
    fixture.frame(vec![button(to, false)], true);
    let output = fixture.frame_output(vec![], true);

    let after = part(&fixture);
    assert_eq!(after.pos, before.pos, "the part stays where it was");
    assert_eq!(after.rotation, before.rotation);
    assert_eq!(
        after.name_label_pos,
        LabelPosition::Auto,
        "the name stays where the layout puts it"
    );
    assert!(
        matches!(after.value_label_pos, LabelPosition::Placed { .. }),
        "the value keeps the place it was dragged to: {:?}",
        after.value_label_pos
    );
    let (moved_x, moved_y) = centre(&fixture, InstanceText::Value);
    assert!(
        (moved_x - x).abs() < 1.0 && (moved_y - (y + 40.0)).abs() < 1.0,
        "the value stands 40 below where it stood: ({moved_x}, {moved_y}) from ({x}, {y})"
    );
    let drawn = painted(&output, &after.value).expect("the canvas letters the value");
    assert!(
        (drawn.center().x - to.x).abs() < 3.0 && (drawn.center().y - to.y).abs() < 3.0,
        "the canvas letters the value where it was dropped: {drawn:?}, dropped at {to:?}"
    );

    let selection = &fixture.app.state.model.schematic.session.editor.selection;
    assert!(
        selection.has_component(before.id),
        "the text's part is selected"
    );
    assert_eq!(selection.components.len(), 1);

    assert!(!fixture.app.state.model.schematic.has_pending_operation());
    assert!(fixture.app.state.model.schematic.undo());
    assert_eq!(part(&fixture), before, "one undo puts the value back");
    assert!(
        !fixture.app.state.model.schematic.can_undo(),
        "the drag was one undo step"
    );
}

#[test]
fn a_click_on_a_parts_name_selects_the_part() {
    let mut fixture = Fixture::new(false);
    fixture
        .app
        .state
        .model
        .schematic
        .session
        .editor
        .selection
        .clear();
    let before = part(&fixture);
    let (x, y) = centre(&fixture, InstanceText::Name);
    let at = screen(&fixture, x, y);

    fixture.frame(vec![Event::PointerMoved(at), button(at, true)], true);
    fixture.frame(vec![button(at, false)], true);

    let selection = &fixture.app.state.model.schematic.session.editor.selection;
    assert!(
        selection.has_component(before.id),
        "the name's part is selected"
    );
    assert_eq!(selection.components.len(), 1);
    assert_eq!(part(&fixture), before, "a click moves nothing");
    assert!(!fixture.app.state.model.schematic.can_undo());
}

fn key(key: egui::Key) -> Event {
    Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

/// Double-click the part's `text`, then let the entry take the caret.
fn double_click(fixture: &mut Fixture, text: InstanceText) {
    let (x, y) = centre(fixture, text);
    let at = screen(fixture, x, y);
    fixture.frame(vec![Event::PointerMoved(at), button(at, true)], true);
    fixture.frame(vec![button(at, false)], true);
    fixture.frame(vec![button(at, true)], true);
    fixture.frame(vec![button(at, false)], true);
    fixture.frame(vec![], true);
}

/// Draw the canvas after an entry has closed, so it has the keyboard again. A
/// command raised sooner would wait for the entry's field to let go.
fn hand_the_keyboard_back(fixture: &mut Fixture) {
    for _ in 0..2 {
        fixture.frame(vec![], true);
    }
}

/// Long enough that egui counts the next two clicks as a double-click of their
/// own, not as the third and fourth of a triple-click.
fn wait_out_the_double_click(fixture: &mut Fixture) {
    for _ in 0..40 {
        fixture.frame(vec![], true);
    }
}

#[test]
fn a_double_click_on_a_value_edits_it_where_it_stands_as_one_undo_step() {
    let mut fixture = Fixture::new(false);
    let before = part(&fixture);

    double_click(&mut fixture, InstanceText::Value);
    assert!(
        fixture.app.state.design.interaction.text_entry_open(),
        "the double-click opened the value's entry"
    );
    // What is typed goes to the entry, not to the canvas's keys: R would
    // turn the part.
    fixture.frame(
        vec![key(egui::Key::R), Event::Text("4.7k".to_owned())],
        true,
    );
    fixture.frame(vec![key(egui::Key::Enter)], true);

    let after = part(&fixture);
    assert_eq!(after.value, "4.7k", "Enter commits the typed value");
    assert_eq!(after.rotation, before.rotation, "typing turned nothing");
    assert_eq!(after.pos, before.pos);
    assert!(!fixture.app.state.design.interaction.text_entry_open());
    hand_the_keyboard_back(&mut fixture);
    fixture.app.execute_command_key(ids::UNDO);
    assert_eq!(part(&fixture), before, "one undo puts the value back");
    assert!(!fixture.app.state.model.schematic.can_undo());
}

/// The value's entry reads what is typed as every other field does: a number
/// with a decimal comma or a space is the number it means, and one the
/// simulator would take for another is refused where it stands.
#[test]
fn a_value_typed_on_the_canvas_is_stored_as_the_number_it_means() {
    let mut fixture = Fixture::new(false);
    fixture
        .app
        .state
        .workbench
        .set_number_locale(rspice_vocabulary::quantity::UiNumberLocale {
            decimal_separator: Some(','),
        });
    for (typed, stored) in [("3,3", "3.3"), ("10 k", "10k"), ("4k7", "4.7k")] {
        double_click(&mut fixture, InstanceText::Value);
        fixture.frame(vec![Event::Text(typed.to_owned())], true);
        fixture.frame(vec![key(egui::Key::Enter)], true);
        assert_eq!(part(&fixture).value, stored, "{typed}");
        wait_out_the_double_click(&mut fixture);
    }

    let before = part(&fixture);
    double_click(&mut fixture, InstanceText::Value);
    fixture.frame(vec![Event::Text("10kk".to_owned())], true);
    fixture.frame(vec![key(egui::Key::Enter)], true);
    assert_eq!(part(&fixture), before, "a value it refuses changes nothing");
    assert!(
        fixture.app.state.design.interaction.text_entry_open(),
        "the refused text stays in its entry"
    );
}

#[test]
fn a_double_click_on_a_name_renames_the_part_and_escape_leaves_it() {
    let mut fixture = Fixture::new(false);
    let before = part(&fixture);

    double_click(&mut fixture, InstanceText::Name);
    assert!(fixture.app.state.design.interaction.text_entry_open());
    fixture.frame(vec![Event::Text("R9".to_owned())], true);
    fixture.frame(vec![key(egui::Key::Escape)], true);
    assert!(!fixture.app.state.design.interaction.text_entry_open());
    assert_eq!(part(&fixture), before, "Escape leaves the name as it was");

    wait_out_the_double_click(&mut fixture);
    double_click(&mut fixture, InstanceText::Name);
    assert!(
        fixture.app.state.design.interaction.text_entry_open(),
        "the second double-click opened the name's entry"
    );
    fixture.frame(vec![Event::Text("R9".to_owned())], true);
    fixture.frame(vec![key(egui::Key::Enter)], true);
    assert_eq!(part(&fixture).name, "R9", "Enter renames the part");
    hand_the_keyboard_back(&mut fixture);
    fixture.app.execute_command_key(ids::UNDO);
    assert_eq!(
        part(&fixture).name,
        before.name,
        "one undo puts the name back"
    );
}

/// A long value lettered across a neighbouring part never takes the click
/// meant for that part: the part drawn under the pointer takes it.
#[test]
fn a_click_on_a_part_under_a_neighbours_value_selects_that_part() {
    let mut fixture = Fixture::new(false);
    let schematic = &mut fixture.app.state.model.schematic;
    schematic.document_mut_for_test().components[0].value =
        "V = v(b0)*(1.8-v(samp_d))/1.8".to_owned();
    let first = part(&fixture);
    let placed = label_layout::instance_text_placement(&first, None, InstanceText::Value);
    let text = label_layout::text_box(placed, &first.value, INSTANCE_VALUE_WORLD);
    let under = rspice_app_state::state::Point::new(
        (text.min.x + 0.7 * text.width()).round() as i32,
        text.center().y.round() as i32,
    );
    assert!(
        (text.min.x..=text.max.x).contains(&(under.x as f32))
            && (text.min.y..=text.max.y).contains(&(under.y as f32)),
        "the second part stands under the first's value: {under:?} in {text:?}"
    );
    let schematic = &mut fixture.app.state.model.schematic;
    schematic.add_component(rspice_app_state::state::ComponentType::Resistor, under);
    schematic.document_mut_for_test().components[1].pos = under;
    schematic.recalculate_runtime_state();
    schematic.clear_undo_history();
    schematic.session.editor.snap_engine.enabled = false;
    schematic.session.editor.selection.clear();
    fixture.app.state.sync_active_schematic_to_workspace();
    fixture.frame(vec![], true);
    let second = fixture.app.state.model.schematic.document().components[1].clone();
    let at = screen(&fixture, under.x as f32, under.y as f32);

    fixture.frame(vec![Event::PointerMoved(at), button(at, true)], true);
    fixture.frame(vec![button(at, false)], true);

    let selection = &fixture.app.state.model.schematic.session.editor.selection;
    assert!(
        selection.has_component(second.id),
        "the part under the pointer is selected, not {}",
        first.name
    );
    assert_eq!(selection.components.len(), 1);
}

/// A part the run set sweeps letters its values where its value stands, the
/// drawing keeping its own; the pointer over them names each value, and a
/// click on them opens the sweep's card again, at their far end too, past
/// where the drawn value would end.
#[test]
fn a_swept_parts_values_name_themselves_and_a_click_opens_the_sweep() {
    use rspice_simulation_contract::run_set::{AxisTarget, RunSetDimension, RunSetDimensionKind};
    use rspice_vocabulary::hierarchy_path::InstancePath;

    let mut fixture = Fixture::new(false);
    let drawn = part(&fixture);
    let mut axis = RunSetDimension::new(
        "r1-sweep",
        RunSetDimensionKind::InstanceParameter,
        &["1k", "2k", "4k"],
    );
    axis.target = AxisTarget::InstanceParameter {
        part: Some(InstancePath::root().child(&drawn.name).expect("a path")),
        parameter: "value".to_owned(),
    };
    axis.name = format!("{} resistance", drawn.name);
    fixture.app.state.model.sim_setup.run_set.dimensions = vec![axis];

    let output = fixture.frame_output(vec![], true);
    let swept = painted(&output, "1k\u{2026}4k (3)").expect("the canvas letters the swept values");
    assert_eq!(
        part(&fixture).value,
        drawn.value,
        "the drawing keeps its value"
    );

    let at = Pos2::new(swept.right() - 2.0, swept.center().y);
    fixture.frame(vec![Event::PointerMoved(at)], true);
    let output = fixture.frame_output(vec![], true);
    assert!(
        painted(&output, &format!("{} resistance: 1k, 2k, 4k", drawn.name)).is_some(),
        "the pointer over the swept values names each"
    );

    assert!(!fixture.app.state.design.interaction.part_sweep_open());
    fixture.frame(vec![button(at, true)], true);
    fixture.frame(vec![button(at, false)], true);
    assert!(
        fixture.app.state.design.interaction.part_sweep_open(),
        "a click on the swept values opens the sweep's card"
    );
    assert!(
        fixture
            .app
            .state
            .model
            .schematic
            .session
            .editor
            .selection
            .has_component(drawn.id)
    );
}
