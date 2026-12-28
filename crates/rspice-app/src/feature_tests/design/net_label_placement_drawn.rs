//! Placing a net label, drawn through a whole application.

use super::wiring_acceptance::Bench;
use crate::workbench::app::RSpiceApp;
use crate::workbench::app_state::AppState;
use egui::Context;
use rspice_app_design::schematic::view::selection_transform::SelectionTransform;
use rspice_app_design::workbench::app::dialogs::placement::net_label::open_net_label_placement_in;
use rspice_app_design::workbench::app::dialogs::placement::net_label::place_sequenced_net_label_in;
use rspice_app_design::workbench::app::dialogs::placement::net_label::tests::{
    self as entry, key_event,
};
use rspice_app_design::workbench::app::dialogs::placement::net_label::*;
use rspice_app_state::state::ComponentType;
use rspice_app_state::state::CrossSheetPortDirection;
use rspice_app_state::state::MoveSelectionMode;
use rspice_app_state::state::NetLabel;
use rspice_app_state::state::NetLabelKind;
use rspice_app_state::state::Point;
use rspice_app_state::state::Rotation;
use rspice_app_state::state::Tool;
use rspice_design::schematic::net_label::NetLabelSide;
use rspice_schematic_editor::view::pointer_target::PointerTarget;
use rspice_ui_kit::raster::HeadlessContext as _;

/// Draw the entry as its dialog step does.
fn render(app: &mut RSpiceApp, ctx: &Context) {
    let state = &mut app.state;
    entry::render(
        &mut state.design.net_label_placement,
        &mut state.model,
        &mut state.workbench,
        ctx,
    );
}

/// The draft's validation, over what the entry reads.
fn validate_draft(state: &AppState) -> DraftValidation {
    entry::validate_draft(&state.design.net_label_placement, &state.model)
}

/// The entry's publication, over what it writes.
fn apply_commit(state: &mut AppState, commit: NetLabelPlacementCommit) -> Result<u64, String> {
    entry::apply_commit(&mut state.model, &mut state.workbench, commit)
}

fn dialog_input(events: Vec<egui::Event>) -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1_100.0, 850.0),
        )),
        events,
        ..Default::default()
    }
}

fn open_at(app: &mut RSpiceApp, anchor: Point) {
    app.state.model.schematic.session.editor.tool = Tool::Label;
    let dialog_modal_open = app.state.dialog_modal_open();
    assert!(open_net_label_placement_in(
        &mut app.state.design.net_label_placement,
        &mut app.state.model,
        &mut app.state.workbench,
        dialog_modal_open,
        anchor
    ));
}

fn open_connector_at(app: &mut RSpiceApp, anchor: Point) {
    app.state.model.schematic.session.editor.tool = Tool::OffSheetConnector;
    let dialog_modal_open = app.state.dialog_modal_open();
    assert!(open_net_label_placement_in(
        &mut app.state.design.net_label_placement,
        &mut app.state.model,
        &mut app.state.workbench,
        dialog_modal_open,
        anchor
    ));
}

#[test]
fn opening_input_reaches_the_name_field_for_both_placement_kinds() {
    for connector in [false, true] {
        let ctx = Context::default();
        rspice_app_workbench::ui::Theme::default().apply(&ctx);
        let mut app = RSpiceApp::test_instance();
        if connector {
            open_connector_at(&mut app, Point::origin());
        } else {
            open_at(&mut app, Point::origin());
        }
        // The entry asks for the caret once its field exists, so the
        // frame that builds it is the frame before the one that can be
        // typed into.
        let _ = ctx.run_headless(dialog_input(Vec::new()), |ctx| {
            render(&mut app, ctx);
        });
        let _ = ctx.run_headless(
            dialog_input(vec![egui::Event::Paste("BUSY".into())]),
            |ctx| {
                render(&mut app, ctx);
            },
        );
        assert_eq!(app.state.design.net_label_placement.name, "BUSY");
        assert!(app.state.model.schematic.document().net_labels.is_empty());
    }
}

#[test]
fn anchor_capture_is_non_mutating_and_valid_commit_is_one_undo_unit() {
    let mut app = RSpiceApp::test_instance();
    let topology_before = app.state.model.schematic.topology_version();
    open_at(&mut app, Point::new(40, -20));
    assert!(app.state.model.schematic.document().net_labels.is_empty());
    assert!(!app.state.model.schematic.can_undo());
    assert_eq!(
        app.state.model.schematic.topology_version(),
        topology_before
    );

    app.state.design.net_label_placement.name = "DATA[7]".to_owned();
    let DraftValidation::Valid(commit) = validate_draft(&app.state) else {
        panic!("valid typed label draft");
    };
    let id = apply_commit(&mut app.state, *commit).expect("placement");
    assert_eq!(
        app.state.model.schematic.document().net_labels,
        vec![NetLabel::new(id, Point::new(40, -20), "DATA[7]")]
    );
    assert!(app.state.model.schematic.can_undo());
    assert_eq!(app.state.model.schematic.session.editor.tool, Tool::Label);
    assert!(app.state.model.schematic.undo());
    assert!(app.state.model.schematic.document().net_labels.is_empty());
    assert!(!app.state.model.schematic.can_undo());
}

#[test]
fn invalid_name_cannot_produce_a_commit_or_history() {
    let mut app = RSpiceApp::test_instance();
    open_at(&mut app, Point::origin());
    app.state.design.net_label_placement.name = "bell\u{7}node".to_owned();
    assert!(matches!(
        validate_draft(&app.state),
        DraftValidation::Invalid(_)
    ));
    // One bad name in a list refuses the whole entry, naming it.
    app.state.design.net_label_placement.name = "a DATA[7 c".to_owned();
    match validate_draft(&app.state) {
        DraftValidation::Invalid(message) => assert!(message.starts_with("DATA[7:")),
        other => panic!("a list with a bad name was accepted: {other:?}"),
    }
    assert!(app.state.model.schematic.document().net_labels.is_empty());
    assert!(!app.state.model.schematic.can_undo());

    app.state.design.net_label_placement.name = "DATA[7".to_owned();
    assert!(matches!(
        validate_draft(&app.state),
        DraftValidation::Invalid(_)
    ));
    assert!(app.state.model.schematic.document().net_labels.is_empty());
    assert!(!app.state.model.schematic.can_undo());
}

/// Place what the entry names at `anchor`.
fn commit_entry(state: &mut AppState, anchor: Point, entry: &str) {
    state.model.schematic.session.editor.tool = Tool::Label;
    let dialog_modal_open = state.dialog_modal_open();
    assert!(open_net_label_placement_in(
        &mut state.design.net_label_placement,
        &mut state.model,
        &mut state.workbench,
        dialog_modal_open,
        anchor
    ));
    state.design.net_label_placement.name = entry.to_owned();
    let DraftValidation::Valid(commit) = validate_draft(state) else {
        panic!("{entry} is a valid entry");
    };
    apply_commit(state, *commit).expect("placement");
    state.design.net_label_placement.close();
}

fn label_names(app: &RSpiceApp) -> Vec<String> {
    app.state
        .model
        .schematic
        .document()
        .net_labels
        .iter()
        .map(|label| label.name.clone())
        .collect()
}

fn next_name(app: &RSpiceApp) -> Option<String> {
    app.state
        .model
        .schematic
        .session
        .editor
        .pending_net_label_sequence
        .as_ref()
        .and_then(|sequence| sequence.next_name())
}

/// After `D0` the tool stays armed with `D1`: each click places the
/// next number without the entry, as its own undo step (audit G-6).
#[test]
fn a_numbered_label_keeps_the_tool_armed_with_the_next_name() {
    let mut app = RSpiceApp::test_instance();
    commit_entry(&mut app.state, Point::new(0, 0), "D0");
    assert_eq!(next_name(&app).as_deref(), Some("D1"));

    let dialog_modal_open = app.state.dialog_modal_open();
    assert!(place_sequenced_net_label_in(
        &mut app.state.model,
        &mut app.state.workbench,
        dialog_modal_open,
        Point::new(0, 20)
    ));
    let dialog_modal_open = app.state.dialog_modal_open();
    assert!(place_sequenced_net_label_in(
        &mut app.state.model,
        &mut app.state.workbench,
        dialog_modal_open,
        Point::new(0, 40)
    ));
    assert!(!app.state.design.net_label_placement.open);
    assert_eq!(label_names(&app), ["D0", "D1", "D2"]);
    assert_eq!(next_name(&app).as_deref(), Some("D3"));
    assert_eq!(app.state.model.schematic.session.editor.tool, Tool::Label);

    assert!(app.state.model.schematic.undo());
    assert_eq!(label_names(&app), ["D0", "D1"]);
    // Esc ends the tool and the sequence with it.
    app.state.model.schematic.cancel_interaction_step();
    assert_eq!(next_name(&app), None);
}

/// With the Label strip's Count up off, a numbered name places again on the
/// next click, the usual way to join two points by name: OUT1, then OUT1.
/// Ticking it mid-sequence counts on from the name placed last.
#[test]
fn with_count_up_off_a_numbered_label_places_the_same_name_again() {
    let mut app = RSpiceApp::test_instance();
    let place = |app: &mut RSpiceApp, y: i32| {
        let dialog_modal_open = app.state.dialog_modal_open();
        assert!(place_sequenced_net_label_in(
            &mut app.state.model,
            &mut app.state.workbench,
            dialog_modal_open,
            Point::new(0, y)
        ));
    };
    app.state
        .model
        .schematic
        .session
        .editor
        .set_net_label_count_up(false);
    commit_entry(&mut app.state, Point::new(0, 0), "OUT1");
    assert_eq!(next_name(&app).as_deref(), Some("OUT1"));
    place(&mut app, 20);
    assert_eq!(label_names(&app), ["OUT1", "OUT1"]);

    app.state
        .model
        .schematic
        .session
        .editor
        .set_net_label_count_up(true);
    assert_eq!(next_name(&app).as_deref(), Some("OUT2"));
    place(&mut app, 40);
    assert_eq!(label_names(&app), ["OUT1", "OUT1", "OUT2"]);
    assert!(!app.state.design.net_label_placement.open);
}

/// A list or a bus range places one name per click, then the next click
/// asks for a name again; a range typed onto a bus names the bus.
#[test]
fn a_list_or_a_bus_range_places_one_name_per_click() {
    for (entry, expected) in [
        ("a b c", vec!["a", "b", "c"]),
        ("D<0:2>", vec!["D<0>", "D<1>", "D<2>"]),
    ] {
        let mut app = RSpiceApp::test_instance();
        commit_entry(&mut app.state, Point::new(0, 0), entry);
        let mut y = 0;
        while next_name(&app).is_some() {
            y += 20;
            let dialog_modal_open = app.state.dialog_modal_open();
            assert!(place_sequenced_net_label_in(
                &mut app.state.model,
                &mut app.state.workbench,
                dialog_modal_open,
                Point::new(0, y)
            ));
        }
        assert_eq!(label_names(&app), expected);
        let dialog_modal_open = app.state.dialog_modal_open();
        assert!(!place_sequenced_net_label_in(
            &mut app.state.model,
            &mut app.state.workbench,
            dialog_modal_open,
            Point::new(0, 200)
        ));
    }

    let mut app = RSpiceApp::test_instance();
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .buses
        .push(
            rspice_app_state::state::Bus::segment(90, Point::new(-50, 0), Point::new(50, 0), None)
                .expect("bus"),
        );
    commit_entry(&mut app.state, Point::new(0, 0), "D<0:2>");
    assert_eq!(label_names(&app), ["D<0:2>"]);
    assert_eq!(next_name(&app), None);
}

/// Leaving the entry leaves the document alone and keeps the tool armed,
/// so the next click names the next net.
#[test]
fn closing_the_entry_leaves_schematic_and_history_untouched() {
    let mut app = RSpiceApp::test_instance();
    open_at(&mut app, Point::new(10, 20));
    app.state.design.net_label_placement.name = "sense".to_owned();
    app.state.design.net_label_placement.close();
    assert!(!app.state.design.net_label_placement.open);
    assert!(app.state.model.schematic.document().net_labels.is_empty());
    assert!(!app.state.model.schematic.can_undo());
    assert_eq!(app.state.model.schematic.session.editor.tool, Tool::Label);
}

#[test]
fn read_only_and_stale_authority_fail_closed() {
    let mut app = RSpiceApp::test_instance();
    open_at(&mut app, Point::origin());
    app.state.design.net_label_placement.name = "sense".to_owned();
    app.state.model.schematic.session.read_only = true;
    assert!(matches!(
        validate_draft(&app.state),
        DraftValidation::Invalid(_)
    ));
    app.state.model.schematic.session.read_only = false;
    let DraftValidation::Valid(commit) = validate_draft(&app.state) else {
        panic!("authority should recover after read-only mode is cleared");
    };
    app.state.model.schematic.bump_topology_version();
    assert!(matches!(
        validate_draft(&app.state),
        DraftValidation::Invalid(_)
    ));
    assert!(apply_commit(&mut app.state, *commit).is_err());
    assert!(app.state.model.schematic.document().net_labels.is_empty());
    assert!(!app.state.model.schematic.can_undo());
}

/// Enter places the label; Escape leaves at once, because the entry owns
/// nothing there is anything to confirm the discard of.
#[test]
fn rendered_enter_commits_and_escape_closes_at_once() {
    let ctx = Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut app = RSpiceApp::test_instance();
    open_at(&mut app, Point::new(30, 50));
    app.state.design.net_label_placement.name = "sense_out".to_owned();

    let _ = ctx.run_headless(dialog_input(Vec::new()), |ctx| render(&mut app, ctx));
    let _ = ctx.run_headless(dialog_input(vec![key_event(egui::Key::Enter)]), |ctx| {
        render(&mut app, ctx)
    });
    assert!(!app.state.design.net_label_placement.open);
    assert_eq!(
        app.state.model.schematic.document().net_labels[0].name,
        "sense_out"
    );
    assert!(app.state.model.schematic.can_undo());

    open_at(&mut app, Point::new(60, 50));
    app.state.design.net_label_placement.name = "discard_me".to_owned();
    let _ = ctx.run_headless(dialog_input(Vec::new()), |ctx| render(&mut app, ctx));
    let _ = ctx.run_headless(dialog_input(vec![key_event(egui::Key::Escape)]), |ctx| {
        render(&mut app, ctx)
    });
    assert!(!app.state.design.net_label_placement.open);
    assert_eq!(app.state.model.schematic.document().net_labels.len(), 1);
}

/// The entry sits where the click did, not in the middle of the screen,
/// and stays there while the name is typed.
#[test]
fn the_entry_is_anchored_at_the_click_and_does_not_follow_the_pointer() {
    let ctx = Context::default();
    rspice_app_workbench::ui::Theme::default().apply(&ctx);
    let mut app = RSpiceApp::test_instance();
    open_at(&mut app, Point::new(30, 50));
    let click = egui::pos2(420.0, 260.0);
    let mut input = dialog_input(vec![egui::Event::PointerMoved(click)]);
    input.events.push(egui::Event::PointerMoved(click));
    let _ = ctx.run_headless(input, |ctx| render(&mut app, ctx));
    let anchored = app
        .state
        .design
        .net_label_placement
        .screen_anchor
        .expect("the entry took its place from the click");
    assert_eq!(anchored, click);

    let _ = ctx.run_headless(
        dialog_input(vec![egui::Event::PointerMoved(egui::pos2(900.0, 700.0))]),
        |ctx| render(&mut app, ctx),
    );
    assert_eq!(
        app.state.design.net_label_placement.screen_anchor,
        Some(anchored),
        "the card does not chase the pointer"
    );
}

#[test]
fn committed_label_is_synchronized_to_the_project_owned_cell_view() {
    let mut app = RSpiceApp::test_instance();
    open_at(&mut app, Point::new(80, 30));
    app.state.design.net_label_placement.name = "project_net".to_owned();
    let DraftValidation::Valid(commit) = validate_draft(&app.state) else {
        panic!("valid label draft");
    };

    apply_commit(&mut app.state, *commit).expect("placement");

    let key = app
        .state
        .model
        .workspace
        .content
        .active_schematic_reference()
        .key();
    let retained = app
        .state
        .model
        .workspace
        .content
        .schematic_buffers
        .get(&key)
        .expect("active schematic is retained by the project workspace");
    assert_eq!(retained.document().net_labels.len(), 1);
    assert_eq!(retained.document().net_labels[0].pos, Point::new(80, 30));
    assert_eq!(retained.document().net_labels[0].name, "project_net");
}

#[test]
fn the_armed_tool_decides_the_kind_and_publishes_it_with_the_name() {
    let mut app = RSpiceApp::test_instance();
    open_connector_at(&mut app, Point::new(60, -40));
    assert_eq!(
        app.state.design.net_label_placement.kind,
        NetLabelKind::OffSheet {
            direction: CrossSheetPortDirection::default()
        }
    );

    app.state.design.net_label_placement.name = "BIAS".to_owned();
    app.state.design.net_label_placement.kind = NetLabelKind::OffSheet {
        direction: CrossSheetPortDirection::Output,
    };
    let DraftValidation::Valid(commit) = validate_draft(&app.state) else {
        panic!("valid connector draft");
    };
    let id = apply_commit(&mut app.state, *commit).expect("placement");

    assert_eq!(
        app.state.model.schematic.document().net_labels,
        vec![NetLabel::off_sheet(
            id,
            Point::new(60, -40),
            "BIAS",
            CrossSheetPortDirection::Output
        )]
    );
    assert_eq!(
        app.state.model.schematic.undo_description(),
        Some("place off-sheet connector"),
        "history must name what was placed"
    );
    assert!(app.state.model.schematic.undo());
    assert!(app.state.model.schematic.document().net_labels.is_empty());

    // The plain label tool still publishes a local label through the same
    // transaction. The primary action closes the dialog after a commit,
    // and no placement opens over a modal that is still up.
    app.state.design.net_label_placement.close();
    open_at(&mut app, Point::new(10, 10));
    assert_eq!(
        app.state.design.net_label_placement.kind,
        NetLabelKind::Local
    );
}

fn side_of(app: &RSpiceApp, name: &str) -> NetLabelSide {
    app.state
        .model
        .schematic
        .document()
        .net_labels
        .iter()
        .find(|label| label.name == name)
        .map(|label| label.side)
        .expect("the label")
}

/// The ends of the resistor `id`: left first lying down, top first stood up.
fn ends_of(app: &RSpiceApp, id: u64) -> [Point; 2] {
    let part = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|part| part.id == id)
        .expect("the resistor");
    let mut ends: Vec<Point> = part
        .terminal_positions()
        .into_iter()
        .map(|(_, end)| end)
        .collect();
    ends.sort_by_key(|end| (end.x, end.y));
    [ends[0], ends[1]]
}

/// A label put down on a pin end names its net away from the part, in the
/// step that places it, from the entry and from an armed sequence alike; one
/// on the middle of a wire reads to the right of its point as before.
#[test]
fn a_label_put_down_on_a_pin_end_reads_away_from_the_part() {
    let mut app = RSpiceApp::test_instance();
    let resistor = app
        .state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(200, 100));
    let [left, right] = ends_of(&app, resistor);
    app.state
        .model
        .schematic
        .add_wire(vec![Point::new(400, 100), Point::new(500, 100)]);
    app.state.model.schematic.recalculate_runtime_state();

    commit_entry(&mut app.state, left, "N0");
    assert_eq!(side_of(&app, "N0"), NetLabelSide::Left);
    let dialog_modal_open = app.state.dialog_modal_open();
    assert!(place_sequenced_net_label_in(
        &mut app.state.model,
        &mut app.state.workbench,
        dialog_modal_open,
        right
    ));
    assert_eq!(side_of(&app, "N1"), NetLabelSide::Right);
    app.state.model.schematic.cancel_interaction_step();
    commit_entry(&mut app.state, Point::new(440, 100), "mid");
    assert_eq!(side_of(&app, "mid"), NetLabelSide::Right);

    assert!(app.state.model.schematic.undo());
    assert!(app.state.model.schematic.undo());
    assert_eq!(label_names(&app), ["N0"], "each placement is one step");
}

/// A label put down on a pin end letters its name beyond the pin, clear of
/// the part: left of a pin that points left, right of one that points
/// right, over one that points up and under one that points down, however
/// the part is turned. A part drawn off the grid and snapped to it with its
/// labels selected keeps each name beyond its pin.
#[test]
fn a_label_on_a_pin_end_letters_its_name_beyond_the_pin() {
    use rspice_schematic_editor::view::net_labels::world_bounds;

    let mut wrong = Vec::new();
    for rotation in [Rotation::R0, Rotation::R90, Rotation::R180, Rotation::R270] {
        for snapped in [false, true] {
            let at = if snapped {
                Point::new(203, 97)
            } else {
                Point::new(200, 100)
            };
            let mut bench = Bench::new(&[("r1", ComponentType::Resistor, at, rotation)]);
            let resistor = bench.state().model.schematic.document().components[0].id;
            for (end, name) in ends_of(&bench.app, resistor).into_iter().zip(["a", "b"]) {
                commit_entry(&mut bench.app.state, end, name);
            }
            if snapped {
                let labels: Vec<u64> = bench
                    .state()
                    .model
                    .schematic
                    .document()
                    .net_labels
                    .iter()
                    .map(|label| label.id)
                    .collect();
                bench.select(|selection| {
                    selection.select_component(resistor);
                    for label in &labels {
                        selection.select_net_label(*label);
                    }
                });
                bench.command("snap-selection-to-grid");
            }
            let ends = ends_of(&bench.app, resistor);
            let middle = Point::new((ends[0].x + ends[1].x) / 2, (ends[0].y + ends[1].y) / 2);
            let snap = if snapped { ", snapped" } else { "" };
            for label in &bench.state().model.schematic.document().net_labels {
                let case = format!("{} on r1 turned {rotation:?}{snap}", label.name);
                let anchor = label.pos;
                if !ends.contains(&anchor) {
                    wrong.push(format!(
                        "{case} stands at {anchor:?}, off the pins {ends:?}"
                    ));
                    continue;
                }
                let (min, max) = world_bounds(label);
                let beyond = match (
                    (anchor.x - middle.x).signum(),
                    (anchor.y - middle.y).signum(),
                ) {
                    (-1, 0) => max.x <= anchor.x,
                    (1, 0) => min.x >= anchor.x,
                    (0, -1) => max.y <= anchor.y,
                    _ => min.y >= anchor.y,
                };
                if !beyond {
                    wrong.push(format!(
                        "{case}: its name stands over {min:?}..{max:?}, toward the part from \
                         its pin at {anchor:?}"
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A label dragged by itself onto a pin end turns to read away from the
/// part, in the drag's one step; dragged off it again onto open sheet, it
/// keeps the side it has.
#[test]
fn a_label_dragged_onto_a_pin_end_turns_away_from_the_part() {
    let mut bench = Bench::new(&[(
        "r1",
        ComponentType::Resistor,
        Point::new(200, 100),
        Rotation::R0,
    )]);
    let resistor = bench.state().model.schematic.document().components[0].id;
    let [left, _] = ends_of(&bench.app, resistor);
    let from = Point::new(100, 500);
    let id = bench.place_label(from, "in");
    bench.forget_history();
    assert_eq!(side_of(&bench.app, "in"), NetLabelSide::Right);

    bench.select(|selection| selection.select_only_net_label(id));
    bench.drag(
        PointerTarget::NetLabel(id),
        from,
        &[Point::new(left.x - from.x, left.y - from.y)],
    );
    let label = &bench.state().model.schematic.document().net_labels[0];
    assert_eq!((label.pos, label.side), (left, NetLabelSide::Left));

    bench.drag(PointerTarget::NetLabel(id), left, &[Point::new(0, 200)]);
    assert_eq!(side_of(&bench.app, "in"), NetLabelSide::Left);

    bench.undo();
    bench.undo();
    let label = &bench.state().model.schematic.document().net_labels[0];
    assert_eq!((label.pos, label.side), (from, NetLabelSide::Right));
}

/// A label put down on the second sheet where the first sheet's part has a
/// pin end stands on open sheet: the other sheet's pin does not turn it.
#[test]
fn another_sheets_pin_under_a_placed_label_does_not_turn_it() {
    let mut bench = Bench::new(&[(
        "r1",
        ComponentType::Resistor,
        Point::new(200, 100),
        Rotation::R0,
    )]);
    let resistor = bench.state().model.schematic.document().components[0].id;
    let [left, _] = ends_of(&bench.app, resistor);
    bench.activate_sheet(1);

    commit_entry(&mut bench.app.state, left, "in");
    bench.state_mut().sync_active_schematic_to_workspace();
    let label = bench
        .state()
        .model
        .schematic
        .document()
        .net_labels
        .iter()
        .find(|label| label.name == "in")
        .map(|label| label.id)
        .expect("the label");
    assert_eq!(bench.sheet_of(label), 1);
    assert_eq!(bench.sheet_of(resistor), 0);
    assert_eq!(side_of(&bench.app, "in"), NetLabelSide::Right);
}

/// A bench with the resistor r1 at (200, 100) turned to `rotation`, "in"
/// on its first end and "out" on its second, each reading away from it, and
/// nothing on the undo history. The resistor's id and the labels' ids.
fn labelled_resistor(rotation: Rotation) -> (Bench, u64, [u64; 2]) {
    let mut bench = Bench::new(&[(
        "r1",
        ComponentType::Resistor,
        Point::new(200, 100),
        rotation,
    )]);
    let resistor = bench.state().model.schematic.document().components[0].id;
    let [first, second] = ends_of(&bench.app, resistor);
    let labels = [
        bench.place_label(first, "in"),
        bench.place_label(second, "out"),
    ];
    bench.forget_history();
    (bench, resistor, labels)
}

/// The label `id`: where it stands and the side its name reads on.
fn reading(app: &RSpiceApp, id: u64) -> (Point, NetLabelSide) {
    app.state
        .model
        .schematic
        .document()
        .net_labels
        .iter()
        .find(|label| label.id == id)
        .map(|label| (label.pos, label.side))
        .expect("the label")
}

/// The side the one label at `at` reads on.
fn side_at(app: &RSpiceApp, at: Point) -> NetLabelSide {
    let found: Vec<NetLabelSide> = app
        .state
        .model
        .schematic
        .document()
        .net_labels
        .iter()
        .filter(|label| label.pos == at)
        .map(|label| label.side)
        .collect();
    assert_eq!(found.len(), 1, "one label at {at:?}");
    found[0]
}

fn rotation_of(app: &RSpiceApp, id: u64) -> Rotation {
    app.state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|part| part.id == id)
        .map(|part| part.rotation)
        .expect("the part")
}

/// Stand the label `id`'s name on `side`, as the Inspector does.
fn stand_by_hand(bench: &mut Bench, id: u64, side: NetLabelSide) {
    let state = bench.state_mut();
    let label = state
        .model
        .schematic
        .document()
        .net_labels
        .iter()
        .find(|label| label.id == id)
        .cloned()
        .expect("the label");
    let kind = label.kind;
    assert_eq!(
        state
            .model
            .schematic
            .change_net_label_kind(label, kind, side),
        Ok(true)
    );
    state.sync_active_schematic_to_workspace();
    bench.forget_history();
}

/// Turning a part turns the labels its pins carry: each reads away from the
/// part where its pin points now, in the turn's one step, and an undo puts
/// back the part and the sides together.
#[test]
fn turning_a_part_turns_the_labels_on_its_pins() {
    let (mut bench, resistor, [input, output]) = labelled_resistor(Rotation::R0);
    assert_eq!(reading(&bench.app, input).1, NetLabelSide::Left);
    assert_eq!(reading(&bench.app, output).1, NetLabelSide::Right);

    bench.select(|selection| selection.select_component(resistor));
    bench.turn_selection(SelectionTransform::RotateClockwise);
    let [top, bottom] = ends_of(&bench.app, resistor);
    assert_eq!(side_at(&bench.app, top), NetLabelSide::Above);
    assert_eq!(side_at(&bench.app, bottom), NetLabelSide::Below);

    bench.select(|selection| selection.select_component(resistor));
    bench.turn_selection(SelectionTransform::RotateClockwise);
    // Two quarter turns are a half turn, in which the pins change places and
    // what was connected there first stays.
    let [left, right] = ends_of(&bench.app, resistor);
    assert_eq!(rotation_of(&bench.app, resistor), Rotation::R180);
    assert_eq!(reading(&bench.app, input), (left, NetLabelSide::Left));
    assert_eq!(reading(&bench.app, output), (right, NetLabelSide::Right));

    bench.undo();
    assert_eq!(rotation_of(&bench.app, resistor), Rotation::R90);
    assert_eq!(side_at(&bench.app, top), NetLabelSide::Above);
    assert_eq!(side_at(&bench.app, bottom), NetLabelSide::Below);
    bench.undo();
    assert_eq!(rotation_of(&bench.app, resistor), Rotation::R0);
    assert_eq!(reading(&bench.app, input), (left, NetLabelSide::Left));
    assert_eq!(reading(&bench.app, output), (right, NetLabelSide::Right));
}

/// Mirroring a part whose pins change places leaves what is connected there
/// where it is, a label as well as a wire: the part is turned round between
/// its nets, and each label keeps its side, one chosen by hand too. A turn
/// that takes the pins elsewhere takes the labels along, and a side chosen by
/// hand gives way to the rule.
#[test]
fn a_mirrored_part_leaves_the_labels_where_its_pins_change_places() {
    let (mut bench, resistor, [input, output]) = labelled_resistor(Rotation::R0);
    stand_by_hand(&mut bench, output, NetLabelSide::Above);
    let [left, right] = ends_of(&bench.app, resistor);
    let first_pin = |bench: &Bench| {
        let parts = &bench.app.state.model.schematic.document().components;
        parts[0].terminal_positions()[0].1
    };
    assert_eq!(first_pin(&bench), left);

    for (flip, first) in [
        (SelectionTransform::MirrorVertical, left),
        (SelectionTransform::MirrorHorizontal, right),
    ] {
        bench.select(|selection| selection.select_component(resistor));
        bench.turn_selection(flip);
        assert_eq!(first_pin(&bench), first);
        assert_eq!(reading(&bench.app, input), (left, NetLabelSide::Left));
        assert_eq!(reading(&bench.app, output), (right, NetLabelSide::Above));
    }

    bench.undo();
    assert_eq!(first_pin(&bench), left);
    bench.select(|selection| selection.select_component(resistor));
    bench.turn_selection(SelectionTransform::RotateClockwise);
    let [top, bottom] = ends_of(&bench.app, resistor);
    assert_eq!(reading(&bench.app, input), (top, NetLabelSide::Above));
    assert_eq!(reading(&bench.app, output), (bottom, NetLabelSide::Below));
}

/// A part selected with its labels turns and moves as one body: the turn
/// turns the labels, and the Move that carries them all leaves them reading
/// as the turn left them.
#[test]
fn a_part_and_its_labels_turned_and_moved_together_read_away_from_it() {
    let (mut bench, resistor, [input, output]) = labelled_resistor(Rotation::R0);
    let select_all = |selection: &mut rspice_app_state::state::Selection| {
        selection.select_component(resistor);
        selection.select_net_label(input);
        selection.select_net_label(output);
    };

    bench.select(select_all);
    bench.turn_selection(SelectionTransform::RotateCounterClockwise);
    let [top, bottom] = ends_of(&bench.app, resistor);
    assert_eq!(reading(&bench.app, input), (bottom, NetLabelSide::Below));
    assert_eq!(reading(&bench.app, output), (top, NetLabelSide::Above));

    bench.select(select_all);
    bench.move_selection(Point::new(200, 40), MoveSelectionMode::Connected);
    let [top, bottom] = ends_of(&bench.app, resistor);
    assert_eq!(reading(&bench.app, input), (bottom, NetLabelSide::Below));
    assert_eq!(reading(&bench.app, output), (top, NetLabelSide::Above));

    bench.undo();
    bench.undo();
    let [left, right] = ends_of(&bench.app, resistor);
    assert_eq!(reading(&bench.app, input), (left, NetLabelSide::Left));
    assert_eq!(reading(&bench.app, output), (right, NetLabelSide::Right));
}

/// A part dragged with the labels on its pins to where a wire runs up from
/// its top pin: the label there stands to the right, off the wire, in the
/// drag's one step. A side chosen by hand on a pin the drag does not turn
/// stays.
#[test]
fn a_part_dragged_with_its_labels_onto_a_wire_turns_the_label_the_wire_reaches() {
    let (mut bench, resistor, [input, output]) = labelled_resistor(Rotation::R90);
    let [top, _] = ends_of(&bench.app, resistor);
    assert_eq!(reading(&bench.app, input), (top, NetLabelSide::Above));
    let step = Point::new(300, 0);
    let landing = top + step;
    bench.draw_wire(&[landing, Point::new(landing.x, landing.y - 80)]);
    stand_by_hand(&mut bench, output, NetLabelSide::Left);

    bench.select(|selection| selection.select_component(resistor));
    bench.drag_part(resistor, &[step]);
    let [top, bottom] = ends_of(&bench.app, resistor);
    assert_eq!(top, landing);
    assert_eq!(reading(&bench.app, input), (top, NetLabelSide::Right));
    assert_eq!(reading(&bench.app, output), (bottom, NetLabelSide::Left));

    bench.undo();
    let [top, _] = ends_of(&bench.app, resistor);
    assert_eq!(reading(&bench.app, input), (top, NetLabelSide::Above));
}

/// A Move that breaks the part's connections leaves the label on its pin
/// behind on the end of the wire it shared: the label reads away from the
/// wire now, in the Move's one step.
#[test]
fn a_label_a_move_leaves_behind_on_a_wire_end_reads_away_from_the_wire() {
    let (mut bench, resistor, [input, _]) = labelled_resistor(Rotation::R90);
    let [top, _] = ends_of(&bench.app, resistor);
    bench.draw_wire(&[top, Point::new(top.x - 80, top.y)]);
    bench.forget_history();
    assert_eq!(reading(&bench.app, input), (top, NetLabelSide::Above));

    bench.select(|selection| selection.select_component(resistor));
    bench.move_selection(Point::new(0, 200), MoveSelectionMode::BreakConnections);
    assert_eq!(reading(&bench.app, input), (top, NetLabelSide::Right));

    bench.undo();
    assert_eq!(reading(&bench.app, input), (top, NetLabelSide::Above));
}

/// The labels on the drawing that are not among `old`, as (name, point,
/// side), by name.
fn new_labels(app: &RSpiceApp, old: &[u64]) -> Vec<(String, Point, NetLabelSide)> {
    let mut labels: Vec<(String, Point, NetLabelSide)> = app
        .state
        .model
        .schematic
        .document()
        .net_labels
        .iter()
        .filter(|label| !old.contains(&label.id))
        .map(|label| (label.name.clone(), label.pos, label.side))
        .collect();
    labels.sort_by(|a, b| a.0.cmp(&b.0));
    labels
}

/// The ends of the part that is not `old`: left first, top first.
fn new_ends(app: &RSpiceApp, old: u64) -> [Point; 2] {
    let id = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .map(|part| part.id)
        .find(|id| *id != old)
        .expect("the copy");
    ends_of(app, id)
}

/// A pasted copy turned before it lands, and a duplicate mirrored before it
/// lands, put their labels down reading away from the copied part, each in
/// its one step.
#[test]
fn a_pasted_or_duplicated_part_turned_while_it_floats_lands_its_labels_turned() {
    use rspice_app_design::workbench::app::dialogs::selection::commands::{
        duplicate_schematic_selection_at, floating::place_floating_paste,
        floating::turn_floating_paste, paste_schematic_clipboard_at,
    };

    let (mut bench, resistor, [input, output]) = labelled_resistor(Rotation::R0);
    let select_all = |selection: &mut rspice_app_state::state::Selection| {
        selection.select_component(resistor);
        selection.select_net_label(input);
        selection.select_net_label(output);
    };
    let land = |bench: &mut Bench, transform: SelectionTransform| {
        let state = bench.state_mut();
        assert!(turn_floating_paste(
            &mut state.design.floating_paste,
            transform
        ));
        assert!(place_floating_paste(
            &mut state.design.floating_paste,
            &mut state.model,
            &mut state.workbench,
        ));
        state.sync_active_schematic_to_workspace();
    };

    bench.select(select_all);
    bench.copy_selection();
    let state = bench.state_mut();
    assert_eq!(
        paste_schematic_clipboard_at(
            state.design.floating_copy_parts(),
            &mut state.model,
            &mut state.workbench,
            Point::new(600, 400),
        ),
        Ok(true)
    );
    land(&mut bench, SelectionTransform::RotateClockwise);
    let [top, bottom] = new_ends(&bench.app, resistor);
    let pasted = new_labels(&bench.app, &[input, output]);
    assert_eq!(pasted.len(), 2);
    for (name, at, side) in pasted {
        let expected = if at == top {
            NetLabelSide::Above
        } else {
            assert_eq!(at, bottom, "{name} on an end of the copy");
            NetLabelSide::Below
        };
        assert_eq!(side, expected, "{name}");
    }
    bench.undo();
    assert!(new_labels(&bench.app, &[input, output]).is_empty());

    bench.select(select_all);
    let state = bench.state_mut();
    assert!(duplicate_schematic_selection_at(
        state.design.floating_copy_parts(),
        &mut state.model,
        &mut state.workbench,
        Point::new(600, 400),
    ));
    land(&mut bench, SelectionTransform::MirrorHorizontal);
    let [left, right] = new_ends(&bench.app, resistor);
    assert_eq!(
        new_labels(&bench.app, &[input, output]),
        [
            ("in".to_owned(), right, NetLabelSide::Right),
            ("out".to_owned(), left, NetLabelSide::Left),
        ]
    );
    bench.undo();
    assert!(new_labels(&bench.app, &[input, output]).is_empty());
}

/// A part pasted, and one duplicated, without a turn land their labels as
/// they were copied: a side chosen by hand stays, and the label beside it
/// still reads away from the part.
#[test]
fn a_pasted_or_duplicated_label_set_by_hand_keeps_its_side() {
    use rspice_app_design::workbench::app::dialogs::selection::commands::{
        duplicate_schematic_selection_at, floating::place_floating_paste,
        paste_schematic_clipboard_at,
    };

    let (mut bench, resistor, [input, output]) = labelled_resistor(Rotation::R0);
    stand_by_hand(&mut bench, output, NetLabelSide::Above);
    let select_all = |selection: &mut rspice_app_state::state::Selection| {
        selection.select_component(resistor);
        selection.select_net_label(input);
        selection.select_net_label(output);
    };
    let land = |bench: &mut Bench| {
        let state = bench.state_mut();
        assert!(place_floating_paste(
            &mut state.design.floating_paste,
            &mut state.model,
            &mut state.workbench,
        ));
        state.sync_active_schematic_to_workspace();
    };
    let as_copied = |bench: &Bench| {
        let [left, right] = new_ends(&bench.app, resistor);
        vec![
            ("in".to_owned(), left, NetLabelSide::Left),
            ("out".to_owned(), right, NetLabelSide::Above),
        ]
    };

    bench.select(select_all);
    bench.copy_selection();
    let state = bench.state_mut();
    assert_eq!(
        paste_schematic_clipboard_at(
            state.design.floating_copy_parts(),
            &mut state.model,
            &mut state.workbench,
            Point::new(600, 400),
        ),
        Ok(true)
    );
    land(&mut bench);
    assert_eq!(new_labels(&bench.app, &[input, output]), as_copied(&bench));
    bench.undo();
    assert!(new_labels(&bench.app, &[input, output]).is_empty());

    bench.select(select_all);
    let state = bench.state_mut();
    assert!(duplicate_schematic_selection_at(
        state.design.floating_copy_parts(),
        &mut state.model,
        &mut state.workbench,
        Point::new(600, 400),
    ));
    land(&mut bench);
    assert_eq!(new_labels(&bench.app, &[input, output]), as_copied(&bench));
}

/// Snap to Grid lands an off-grid part's pin on a label standing on open
/// sheet: the label reads away from the part in the snap's one step, and
/// an undo puts back the part and the side together.
#[test]
fn a_part_snapped_onto_a_label_turns_the_label_in_the_snaps_step() {
    use rspice_app_design::workbench::design::commands::DesignCommand;

    let mut bench = Bench::new(&[(
        "r1",
        ComponentType::Resistor,
        Point::new(200, 100),
        Rotation::R0,
    )]);
    let resistor = bench.state().model.schematic.document().components[0].id;
    let [left, _] = ends_of(&bench.app, resistor);
    let state = bench.state_mut();
    state.model.schematic.document_mut_for_test().components[0].pos = Point::new(201, 100);
    state.sync_active_schematic_to_workspace();
    let label = bench.place_label(left, "in");
    bench.forget_history();
    // To its right the name would stand on the part, one unit away.
    assert_eq!(reading(&bench.app, label), (left, NetLabelSide::Above));

    bench.select(|selection| selection.select_component(resistor));
    bench
        .app
        .execute_command_key(DesignCommand::SnapSelectionToGrid.key());
    bench.state_mut().sync_active_schematic_to_workspace();
    assert_eq!(ends_of(&bench.app, resistor)[0], left, "the pin landed");
    assert_eq!(reading(&bench.app, label), (left, NetLabelSide::Left));

    bench.undo();
    assert_ne!(ends_of(&bench.app, resistor)[0], left);
    assert_eq!(reading(&bench.app, label), (left, NetLabelSide::Above));
    assert!(
        !bench.state().model.schematic.can_undo(),
        "the snap and the turn are one step"
    );
}

/// A part put down with the placement tool so that a pin lands on a label
/// standing on open sheet, and a wire drawn so that it ends on one, turn the
/// label to read away from the pin and the wire in their one step, as the
/// same part pasted there does; an undo puts back the label's side with the
/// part or the wire.
#[test]
fn a_part_placed_or_a_wire_drawn_onto_a_label_turns_the_label_in_its_step() {
    let mut bench = Bench::new(&[]);
    let pin = Point::new(100, 100);
    let free = bench.place_label(pin, "free");
    let end = Point::new(300, 300);
    let wired = bench.place_label(end, "wired");
    bench.forget_history();
    assert_eq!(reading(&bench.app, free), (pin, NetLabelSide::Right));
    assert_eq!(reading(&bench.app, wired), (end, NetLabelSide::Right));

    let resistor = bench.place(ComponentType::Resistor, Point::new(120, 100), Rotation::R0);
    assert_eq!(ends_of(&bench.app, resistor)[0], pin, "the left pin landed");
    assert_eq!(reading(&bench.app, free), (pin, NetLabelSide::Left));

    bench.draw_wire(&[Point::new(400, 300), end]);
    assert_eq!(reading(&bench.app, wired), (end, NetLabelSide::Left));

    bench.undo();
    assert_eq!(reading(&bench.app, wired), (end, NetLabelSide::Right));
    assert!(bench.state().model.schematic.document().wires.is_empty());
    bench.undo();
    assert_eq!(reading(&bench.app, free), (pin, NetLabelSide::Right));
    let document = bench.state().model.schematic.document();
    assert!(document.components.is_empty());
    assert!(
        !bench.state().model.schematic.can_undo(),
        "each edit and its turn are one step"
    );
}
