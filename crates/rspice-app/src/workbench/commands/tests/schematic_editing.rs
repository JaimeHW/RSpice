//! Commands that act on what is selected in the active schematic.
//!
//! Availability is the assertion. Each command is offered only when the
//! selection it needs is live, editable, and of a class it can actually
//! operate on; where it is not, the command reports unavailable instead of
//! dispatching into a selection it cannot serve. A command enabled over an
//! empty or read-only selection has already lied to the user.

use super::*;
use crate::workbench::commands::vocabulary::command_registry;
use rspice_app_design::workbench::design::commands::DesignCommand;
use rspice_ui_kit::raster::HeadlessContext as _;

#[test]
fn descend_requires_a_resolved_schematic_master() {
    use rspice_app_state::state::{
        Cell, Component, Library, LibraryCellInstance, Point, View, ViewType,
    };

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.workspace = Workspace::Design;
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(Component::new(1, ComponentType::Resistor, Point::origin()));
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(1);
    assert!(
        !app.command_availability(DesignCommand::DescendHierarchy.key())
            .is_available(),
        "a primitive is not hierarchy"
    );

    let mut cell = Cell::new("child");
    cell.add_view(View::new("schematic", ViewType::Schematic));
    cell.add_view(View::new("symbol", ViewType::Symbol));
    let mut library = Library::new("work");
    library.add_cell(cell);
    app.state.model.library_manager.add_library(library);

    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .clear();
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(
            Component::new(2, ComponentType::CellInstance, Point::origin())
                .with_library_cell(LibraryCellInstance::new("work", "child", "schematic")),
        );
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(2);
    assert!(
        app.command_availability(DesignCommand::DescendHierarchy.key())
            .is_available(),
        "a resolved schematic master is descendable"
    );
    let parent = app.state.model.workspace.content.active_view.clone();
    app.execute_command_key(DesignCommand::DescendHierarchy.key());
    assert!(
        app.state.design.descend_hierarchy.open,
        "the menu/palette command owns the explicit edit-context transaction"
    );
    assert_eq!(
        app.state.model.workspace.content.active_view, parent,
        "opening the transaction must not navigate before commit"
    );
    app.state.design.descend_hierarchy.close();

    app.state.model.schematic.document_mut_for_test().components[0]
        .library_cell
        .as_mut()
        .expect("binding")
        .view = "symbol".to_owned();
    assert!(
        !app.command_availability(DesignCommand::DescendHierarchy.key())
            .is_available(),
        "a symbol binding is not a descendable schematic master"
    );
}

#[test]
fn transform_commands_keep_wires_attached_to_authored_symbol_pins() {
    use rspice_app_state::state::Rotation;

    // The part turns about the middle of the selection rather than its own
    // origin (audit E-2), so the pin's new place is read back from the
    // resolved symbol rather than written down.
    let cases = [
        (DesignCommand::RotateSelection, Rotation::R90, false, false),
        (
            DesignCommand::MirrorSelectionHorizontal,
            Rotation::R0,
            true,
            false,
        ),
        (
            DesignCommand::MirrorSelectionVertical,
            Rotation::R0,
            false,
            true,
        ),
    ];

    for (command, rotation, mirror_h, mirror_v) in cases {
        let mut app = app_with_selected_authored_symbol();

        app.execute_command_key(command.key());

        let document = app.state.model.schematic.document();
        let part = &document.components[0];
        assert_eq!(
            (part.rotation, part.mirror_h, part.mirror_v),
            (rotation, mirror_h, mirror_v),
            "{command:?}"
        );
        let pins = rspice_app_design::schematic::view::schematic_symbol_context(&app.state)
            .terminal_points(part);
        let end = document.wires[0].points[0];
        assert!(
            pins.contains(&end),
            "{command:?} left the wire at {end:?}, on no pin"
        );
    }
}

/// Two resistors, the wire between their facing pins and a label on it, all
/// selected, plus `stub`: a wire from R2's right pin running on to the
/// right, left unselected.
fn app_with_selected_resistor_pair() -> (RSpiceApp, u64) {
    use rspice_app_state::state::{Component, ComponentType, NetLabel, Point, Wire};

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    let first = Component::new(1, ComponentType::Resistor, Point::new(0, 0));
    let second = Component::new(2, ComponentType::Resistor, Point::new(200, 0));
    let symbols = rspice_app_design::schematic::view::schematic_symbol_context(&app.state);
    let first_pins = symbols.terminal_points(&first);
    let second_pins = symbols.terminal_points(&second);
    let document = app.state.model.schematic.document_mut_for_test();
    document.components.extend([first, second]);
    let joint = Wire::segment(3, first_pins[1], second_pins[0]);
    let label_at = Point::new((first_pins[1].x + second_pins[0].x) / 2, first_pins[1].y);
    document.wires.push(joint);
    document.wires.push(Wire::segment(
        4,
        second_pins[1],
        Point::new(second_pins[1].x + 100, second_pins[1].y),
    ));
    document.net_labels.push(NetLabel::new(5, label_at, "MID"));
    let selection = &mut app.state.model.schematic.session.editor.selection;
    selection.select_component(1);
    selection.select_component(2);
    selection.select_wire(3);
    selection.select_net_label(5);
    (app, 4)
}

fn rotated_cw(vector: rspice_app_state::state::Point) -> rspice_app_state::state::Point {
    rspice_app_state::state::Point::new(-vector.y, vector.x)
}

/// Rotate used to turn each selected part about its own origin and leave
/// wires, labels and notes where they were, scrambling the layout. The whole
/// selection turns as one body about one pivot.
#[test]
fn rotate_turns_the_whole_selection_as_one_body() {
    let (mut app, _) = app_with_selected_resistor_pair();
    let before = app.state.model.schematic.document().clone();

    app.execute_command_key(DesignCommand::RotateSelection.key());

    let after = app.state.model.schematic.document();
    let pos = |document: &rspice_design::schematic::document::SchematicDocument, id: u64| {
        document
            .components
            .iter()
            .find(|component| component.id == id)
            .map(|component| component.pos)
            .expect("component")
    };
    assert_eq!(
        pos(after, 2) - pos(after, 1),
        rotated_cw(pos(&before, 2) - pos(&before, 1)),
        "the parts keep their places relative to each other"
    );
    assert_eq!(
        after.net_labels[0].pos - pos(after, 1),
        rotated_cw(before.net_labels[0].pos - pos(&before, 1)),
        "the label turns with the parts"
    );
    let symbols = rspice_app_design::schematic::view::schematic_symbol_context(&app.state);
    let pins: Vec<_> = after
        .components
        .iter()
        .flat_map(|component| symbols.terminal_points(component))
        .collect();
    let joint = after.wires.iter().find(|wire| wire.id == 3).expect("joint");
    assert!(
        joint.points.iter().all(|point| pins.contains(point)),
        "the selected wire still joins the two pins"
    );
}

/// Rotate and Mirror were offered only when a part was selected, so a label,
/// a note or a wire on its own could not be turned.
#[test]
fn rotate_and_mirror_are_offered_for_any_selected_object() {
    let (mut app, _) = app_with_selected_resistor_pair();
    app.state.model.schematic.session.editor.selection.clear();
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_net_label(5);
    for command in [
        DesignCommand::RotateSelection,
        DesignCommand::MirrorSelectionHorizontal,
        DesignCommand::MirrorSelectionVertical,
    ] {
        assert!(app.command_key_enabled(command.key()), "{command:?}");
    }
}

/// A wire left attached to a turned part was dragged to the new pin and went
/// slanted. It is rerouted with square corners, as Move reroutes it.
#[test]
fn a_wire_attached_to_a_turned_part_keeps_square_corners() {
    let (mut app, stub) = app_with_selected_resistor_pair();
    app.execute_command_key(DesignCommand::RotateSelection.key());
    let after = app.state.model.schematic.document();
    let wire = after
        .wires
        .iter()
        .find(|wire| wire.id == stub)
        .expect("stub");
    assert!(
        wire.points
            .windows(2)
            .all(|pair| pair[0].x == pair[1].x || pair[0].y == pair[1].y),
        "the attached wire went slanted: {:?}",
        wire.points
    );
    let symbols = rspice_app_design::schematic::view::schematic_symbol_context(&app.state);
    let turned = after
        .components
        .iter()
        .find(|component| component.id == 2)
        .expect("R2");
    assert!(
        symbols.terminal_points(turned).contains(&wire.points[0])
            || symbols
                .terminal_points(turned)
                .contains(wire.points.last().expect("end")),
        "the attached wire still ends on R2's pin"
    );
}

/// R1 and R2 touch pin to pin with no wire: one node. Turning R2 took its
/// pin off R1's and parted the node silently. The turn now
/// runs a square wire from the pin that stayed to the one that turned, in
/// the turn's one undo step.
#[test]
fn turning_a_part_off_a_pin_it_touched_wires_the_two_pins() {
    use rspice_app_state::state::{Component, ComponentType, Point};

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    let probe = Component::new(0, ComponentType::Resistor, Point::origin());
    let left = probe.terminal_positions()[0].1;
    let shared = probe.terminal_positions()[1].1;
    let document = app.state.model.schematic.document_mut_for_test();
    document.wires.clear();
    document.components = vec![
        Component::new(1, ComponentType::Resistor, Point::origin()),
        Component::new(2, ComponentType::Resistor, shared - left),
    ];
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(2);
    app.state.model.schematic.init_undo_history();

    app.execute_command_key(DesignCommand::RotateSelection.key());

    let symbols = rspice_app_design::schematic::view::schematic_symbol_context(&app.state);
    let document = app.state.model.schematic.document();
    let turned = document
        .components
        .iter()
        .find(|component| component.id == 2)
        .expect("R2");
    let turned_pins = symbols.terminal_points(turned);
    assert!(!turned_pins.contains(&shared), "R2 turned off R1's pin");
    assert!(
        document.wires.iter().any(|wire| {
            let ends = [wire.points[0], *wire.points.last().expect("end")];
            wire.is_orthogonal()
                && ends.contains(&shared)
                && turned_pins.iter().any(|pin| ends.contains(pin))
        }),
        "no square wire joins the two pins: {:?}",
        document.wires
    );
    assert!(app.state.model.schematic.undo());
    assert!(app.state.model.schematic.document().wires.is_empty());
}

/// Ctrl+R turns the selection clockwise and Ctrl+Shift+R counter-clockwise;
/// Ctrl+M mirrors it horizontally and Ctrl+Shift+M vertically. No key turned
/// a placed selection before, and there was no counter-clockwise turn. The
/// keys hold in the edit context, so a symbol canvas turns its selection
/// with them as a schematic does.
#[test]
fn rotate_and_mirror_have_their_keys_on_the_canvas() {
    use rspice_app_state::state::command_catalog::{CommandKey, CommandPlatform, ShortcutContext};

    let counter_clockwise = DesignCommand::from_key(CommandKey::new("rotate-selection-ccw"))
        .expect("a counter-clockwise rotate");
    for (command, key) in [
        (DesignCommand::RotateSelection, "Ctrl+R"),
        (counter_clockwise, "Ctrl+Shift+R"),
        (DesignCommand::MirrorSelectionHorizontal, "Ctrl+M"),
        (DesignCommand::MirrorSelectionVertical, "Ctrl+Shift+M"),
    ] {
        let spec = command.declared_spec();
        let label = spec
            .bindings
            .iter()
            .find(|binding| binding.supports(CommandPlatform::Desktop))
            .map_or("", |binding| binding.chord.label);
        assert_eq!(label, key, "{command:?}");
        assert_eq!(spec.context, ShortcutContext::EditContext, "{command:?}");
    }
}

/// While Move is carrying the selection, plain R turns what is being moved
/// instead of arming the resistor tool, and the move carries on. The turn
/// floats with the move: the sheet is untouched until the move lands.
#[test]
fn plain_r_turns_the_selection_while_move_carries_it() {
    use rspice_app_design::schematic::view::selection_transform::SelectionTransform;

    let (mut app, _) = app_with_selected_resistor_pair();
    arm_move(&mut app);
    let before = app.state.model.schematic.document().clone();

    let ctx = egui::Context::default();
    let mut handled = false;
    let _ = ctx.run_headless(
        egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::R,
                physical_key: Some(egui::Key::R),
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        },
        |ctx| {
            handled = rspice_app_design::schematic::view::handle_pre_render_placement_transform(
                ctx,
                &mut app.state.canvas_parts(),
                true,
            );
        },
    );

    assert!(handled, "R belonged to the floating selection");
    assert_eq!(
        app.state.design.move_selection.turns,
        vec![SelectionTransform::RotateClockwise]
    );
    let after = app.state.model.schematic.document();
    assert_eq!(
        (&after.components, &after.wires),
        (&before.components, &before.wires),
        "the sheet is untouched while the turn floats"
    );
    assert!(app.state.design.move_selection.armed, "the move carries on");
}

/// Rotate and Mirror, from the toolbar, the menus or Ctrl+R, turned the
/// selection in place while Move carried it, and the next frame cancelled
/// the Move because the drawing had changed under it. They turn what Move
/// carries, as R does, and the Move carries on.
#[test]
fn rotate_command_turns_what_move_carries_and_the_move_carries_on() {
    use rspice_app_design::schematic::view::selection_transform::SelectionTransform;
    use rspice_app_design::workbench::app::dialogs::selection::move_selection::armed_move_selection_authority;

    let (mut app, _) = app_with_selected_resistor_pair();
    arm_move(&mut app);
    let before = app.state.model.schematic.document().clone();

    for command in [
        DesignCommand::RotateSelection,
        DesignCommand::MirrorSelectionVertical,
    ] {
        assert!(app.command_key_enabled(command.key()), "{command:?}");
        app.execute_command_key(command.key());
    }

    assert_eq!(
        app.state.design.move_selection.turns,
        vec![
            SelectionTransform::RotateClockwise,
            SelectionTransform::MirrorVertical
        ]
    );
    let after = app.state.model.schematic.document();
    assert_eq!(
        (&after.components, &after.wires),
        (&before.components, &before.wires),
        "the sheet is untouched while the turn floats"
    );
    assert!(app.state.design.move_selection.armed);
    assert!(
        armed_move_selection_authority(&app.state.design.move_selection, &app.state.model).is_ok(),
        "the Move stands"
    );
}

/// With a part on the cursor and nothing selected, Rotate and Mirror were
/// greyed and only the bare R and M keys turned the part. The commands turn
/// the part being placed, whichever route asks.
#[test]
fn rotate_and_mirror_turn_the_part_being_placed() {
    use rspice_app_state::state::{ComponentType, Rotation, Tool};

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    app.state.model.schematic.session.editor.selection.clear();
    app.state
        .model
        .schematic
        .arm_tool(Tool::Place(ComponentType::Resistor));

    for command in [
        DesignCommand::RotateSelection,
        DesignCommand::MirrorSelectionHorizontal,
    ] {
        assert!(app.command_key_enabled(command.key()), "{command:?}");
        app.execute_command_key(command.key());
    }

    // Turned to the right and then mirrored, it stands turned to the left.
    let editor = &app.state.model.schematic.session.editor;
    assert_eq!(editor.preview_rotation, Rotation::R270);
    assert!(editor.preview_mirror_h);
    assert_eq!(editor.tool, Tool::Place(ComponentType::Resistor));
    assert!(app.state.model.schematic.document().components.is_empty());
}

fn arm_move(app: &mut RSpiceApp) {
    rspice_app_design::workbench::app::dialogs::selection::move_selection::arm_move_selection_in(
        &mut app.state.design.move_selection,
        &mut app.state.design.stretch_selection,
        &mut app.state.design.array_selection,
        &mut app.state.model,
    );
    assert!(app.state.design.move_selection.armed);
}

fn app_with_every_complete_schematic_object() -> RSpiceApp {
    use rspice_app_state::state::{
        Bus, BusDeclaration, BusSlice, BusTap, BusTapOrientation, Component, Junction, NetLabel,
        Point, Wire,
    };

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.workspace = Workspace::Design;
    let bus = Bus::segment(
        5,
        Point::new(0, 20),
        Point::new(20, 20),
        Some(BusDeclaration::parse("DATA[3:0]").unwrap()),
    )
    .unwrap();
    let tap = BusTap::new(
        6,
        &bus,
        Point::new(10, 20),
        Point::new(10, 30),
        BusSlice::parse("DATA[1]").unwrap(),
        BusTapOrientation::Down,
    )
    .unwrap();
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(Component::new(1, ComponentType::Resistor, Point::origin()));
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(Wire::segment(2, Point::new(0, 0), Point::new(20, 0)));
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .junctions
        .push(Junction::new(3, Point::new(10, 0)));
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .net_labels
        .push(NetLabel::new(4, Point::new(10, 0), "sense_out"));
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .buses
        .push(bus);
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .bus_taps
        .push(tap);
    app
}

#[test]
fn edit_command_enablement_covers_every_complete_schematic_object_class() {
    let mut app = app_with_every_complete_schematic_object();

    let selectable = [
        ("component", 1_u64),
        ("wire", 2),
        ("net label", 4),
        ("bus", 5),
        ("bus tap", 6),
    ];
    for (kind, id) in selectable {
        app.state.model.schematic.session.editor.selection.clear();
        match kind {
            "component" => app
                .state
                .model
                .schematic
                .session
                .editor
                .selection
                .select_component(id),
            "wire" => app
                .state
                .model
                .schematic
                .session
                .editor
                .selection
                .select_wire(id),
            "net label" => app
                .state
                .model
                .schematic
                .session
                .editor
                .selection
                .select_net_label(id),
            "bus" => app
                .state
                .model
                .schematic
                .session
                .editor
                .selection
                .select_bus(id),
            "bus tap" => app
                .state
                .model
                .schematic
                .session
                .editor
                .selection
                .select_bus_tap(id),
            _ => unreachable!(),
        }
        assert!(
            app.command_key_enabled(ids::COPY),
            "copy disabled for {kind}"
        );
        assert!(app.command_key_enabled(ids::CUT), "cut disabled for {kind}");
        assert!(
            app.command_key_enabled(ids::DELETE),
            "delete disabled for {kind}"
        );
        assert!(
            app.command_key_enabled(ids::DUPLICATE),
            "duplicate disabled for {kind}"
        );
    }

    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_junction(rspice_app_state::state::Point::new(10, 0));
    assert!(app.command_key_enabled(ids::COPY));
    assert!(app.command_key_enabled(ids::CUT));
    assert!(app.command_key_enabled(ids::DELETE));
    assert!(
        !app.command_key_enabled(ids::DUPLICATE),
        "a fixed-offset duplicate cannot invent a valid junction target"
    );
}

#[test]
fn delete_promotes_live_wire_handles_without_enabling_partial_copy_or_cut() {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.workspace = Workspace::Design;
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(Wire::new(
            17,
            vec![
                rspice_app_state::state::Point::new(0, 0),
                rspice_app_state::state::Point::new(20, 0),
                rspice_app_state::state::Point::new(20, 20),
            ],
        ));

    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_wire_segment(17, 1);
    assert!(app.command_key_enabled(ids::DELETE));
    assert!(!app.command_key_enabled(ids::COPY));
    assert!(!app.command_key_enabled(ids::CUT));
    assert!(!app.command_key_enabled(ids::DUPLICATE));

    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_wire_vertex(17, 1);
    assert!(app.command_key_enabled(ids::DELETE));
    assert!(!app.command_key_enabled(ids::COPY));
    assert!(!app.command_key_enabled(ids::CUT));
    assert!(!app.command_key_enabled(ids::DUPLICATE));

    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_wire_segment(17, 2);
    assert!(
        !app.command_key_enabled(ids::DELETE),
        "an out-of-range wire handle is stale, not a deletable object"
    );
}

#[test]
fn select_all_command_selects_the_active_sheet_without_a_dialog() {
    let mut app = app_with_every_complete_schematic_object();
    assert_eq!(command_registry().label(ids::SELECT_ALL), "Select all");

    app.execute_command_key(ids::SELECT_ALL);

    assert!(!app.state.dialog_modal_open());
    for id in [1_u64, 2, 5, 6] {
        assert!(
            app.state
                .model
                .schematic
                .session
                .editor
                .selection
                .has_component(id)
                || app
                    .state
                    .model
                    .schematic
                    .session
                    .editor
                    .selection
                    .has_wire(id)
                || app
                    .state
                    .model
                    .schematic
                    .session
                    .editor
                    .selection
                    .has_bus(id)
                || app
                    .state
                    .model
                    .schematic
                    .session
                    .editor
                    .selection
                    .has_bus_tap(id),
            "object {id} is on the active sheet and passes the filter"
        );
    }
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .has_net_label(4)
    );
    assert_eq!(
        app.state.model.schematic.session.editor.selection.count(),
        6
    );
}

#[test]
fn delete_cut_and_duplicate_act_on_the_schematic_without_a_dialog() {
    let mut app = app_with_every_complete_schematic_object();
    app.state.sync_active_schematic_to_workspace();
    app.state.model.schematic.init_undo_history();
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(1);

    app.execute_command_key(ids::DUPLICATE);
    assert!(!app.state.dialog_modal_open());
    assert!(rspice_app_design::workbench::app::dialogs::selection::commands::floating::place_floating_paste(
        &mut app.state.design.floating_paste,
        &mut app.state.model,
        &mut app.state.workbench
    ));
    assert_eq!(app.state.model.schematic.document().components.len(), 2);

    app.execute_command_key(ids::CUT);
    assert!(!app.state.dialog_modal_open());
    assert_eq!(app.state.model.schematic.document().components.len(), 1);
    assert_eq!(app.state.design.schematic_clipboard.components.len(), 1);

    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(1);
    app.execute_command_key(ids::DELETE);
    assert!(!app.state.dialog_modal_open());
    assert!(app.state.model.schematic.document().components.is_empty());
}

#[test]
fn move_selection_requires_one_live_object_in_an_editable_active_schematic() {
    use rspice_app_state::state::{Component, Point};

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.workspace = Workspace::Design;
    assert!(!app.command_key_enabled(DesignCommand::MoveSelection.key()));

    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(404);
    assert!(
        !app.command_key_enabled(DesignCommand::MoveSelection.key()),
        "a stale selection identity is not a movable object"
    );

    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(Component::new(
            404,
            ComponentType::Resistor,
            Point::origin(),
        ));
    assert!(app.command_key_enabled(DesignCommand::MoveSelection.key()));
    assert_eq!(
        app.command_availability(DesignCommand::MoveSelection.key()),
        CommandAvailability::Available
    );

    app.state.model.schematic.session.read_only = true;
    assert!(!app.command_key_enabled(DesignCommand::MoveSelection.key()));
    assert_eq!(
        app.command_availability(DesignCommand::MoveSelection.key()),
        CommandAvailability::Disabled("the active schematic is read-only")
    );

    app.state.model.schematic.session.read_only = false;
    app.state.workbench.workspace = Workspace::Results;
    assert!(!app.command_key_enabled(DesignCommand::MoveSelection.key()));
}

#[test]
fn stretch_selection_requires_one_live_eligible_geometry_target() {
    use rspice_app_state::state::{Point, Wire};

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.workspace = Workspace::Design;
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_wire_segment(17, 0);
    assert!(
        !app.command_key_enabled(DesignCommand::StretchSelection.key()),
        "a stale segment identity cannot open the workflow"
    );

    app.state
        .model
        .schematic
        .document_mut_for_test()
        .wires
        .push(Wire::new(17, vec![Point::new(0, 0), Point::new(40, 0)]));
    assert!(app.command_key_enabled(DesignCommand::StretchSelection.key()));
    assert_eq!(
        app.command_availability(DesignCommand::StretchSelection.key()),
        CommandAvailability::Available
    );

    app.state.model.schematic.session.read_only = true;
    assert!(!app.command_key_enabled(DesignCommand::StretchSelection.key()));
    assert_eq!(
        app.command_availability(DesignCommand::StretchSelection.key()),
        CommandAvailability::Disabled("the active schematic is read-only")
    );

    app.state.model.schematic.session.read_only = false;
    app.state.workbench.workspace = Workspace::Results;
    assert!(!app.command_key_enabled(DesignCommand::StretchSelection.key()));
}

#[test]
fn array_selection_requires_a_live_eligible_editable_selection() {
    use rspice_app_state::state::{Component, Point};

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.workspace = Workspace::Design;
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(404);
    assert!(
        !app.command_key_enabled(DesignCommand::ArraySelection.key()),
        "a stale selection identity cannot open the workflow"
    );

    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .push(Component::new(
            404,
            ComponentType::Resistor,
            Point::origin(),
        ));
    assert!(app.command_key_enabled(DesignCommand::ArraySelection.key()));
    assert_eq!(
        app.command_availability(DesignCommand::ArraySelection.key()),
        CommandAvailability::Available
    );

    app.state.model.schematic.session.read_only = true;
    assert!(!app.command_key_enabled(DesignCommand::ArraySelection.key()));
    assert_eq!(
        app.command_availability(DesignCommand::ArraySelection.key()),
        CommandAvailability::Disabled("the active schematic is read-only")
    );

    app.state.model.schematic.session.read_only = false;
    app.state.workbench.workspace = Workspace::Results;
    assert!(!app.command_key_enabled(DesignCommand::ArraySelection.key()));
}

#[test]
fn cancel_retires_an_armed_array_transaction_and_restores_select() {
    let mut app = RSpiceApp::test_instance();
    app.state.design.array_selection.armed = true;
    app.state.model.schematic.session.editor.tool = Tool::ArraySelection;

    app.execute_command_key(ids::CANCEL);

    assert!(!app.state.design.array_selection.armed);
    assert_eq!(app.state.model.schematic.session.editor.tool, Tool::Select);
}

#[test]
fn rename_command_opens_the_stable_target_dialog() {
    use rspice_app_state::state::Point;

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.workspace = Workspace::Design;
    let id = app
        .state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(0, 0));
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(id);
    assert!(app.command_key_enabled(DesignCommand::RenameSelection.key()));
    app.execute_command_key(DesignCommand::RenameSelection.key());
    assert!(app.state.design.rename_selection.open);
    assert!(matches!(
        app.state.design.rename_selection.target.as_ref(),
        Some(rspice_app_design::workbench::app::dialogs::selection::rename::RenameSelectionTarget::Component(component))
            if component.id == id
    ));
}

#[test]
fn object_properties_dispatches_selected_buses_and_taps_and_refuses_read_only() {
    use rspice_app_state::state::{
        Bus, BusDeclaration, BusSlice, BusTap, BusTapOrientation, Point,
    };

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.workspace = Workspace::Design;
    let bus = Bus::segment(
        80,
        Point::new(0, 0),
        Point::new(20, 0),
        Some(BusDeclaration::parse("DATA[7:0]").unwrap()),
    )
    .unwrap();
    let tap = BusTap::new(
        81,
        &bus,
        Point::new(5, 0),
        Point::new(5, 5),
        BusSlice::parse("DATA[3]").unwrap(),
        BusTapOrientation::Down,
    )
    .unwrap();
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .buses
        .push(bus);
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .bus_taps
        .push(tap);

    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_bus(80);
    assert!(app.command_key_enabled(DesignCommand::ObjectProperties.key()));
    app.execute_command_key(DesignCommand::ObjectProperties.key());
    assert!(matches!(
        app.state.design.object_properties.draft,
        Some(rspice_schematic_editor::object_properties::ObjectPropertiesDraft::Bus(_))
    ));
    app.state.design.object_properties.close();

    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_bus_tap(81);
    app.execute_command_key(DesignCommand::ObjectProperties.key());
    assert!(matches!(
        app.state.design.object_properties.draft,
        Some(rspice_schematic_editor::object_properties::ObjectPropertiesDraft::BusTap(_))
    ));
    app.state.design.object_properties.close();

    app.state.model.schematic.session.read_only = true;
    assert!(!app.command_key_enabled(DesignCommand::ObjectProperties.key()));
    app.execute_command_key(DesignCommand::ObjectProperties.key());
    assert!(!app.state.design.object_properties.open);
}

#[test]
fn object_properties_availability_includes_one_selected_net_label() {
    use rspice_app_state::state::Point;

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.workspace = Workspace::Design;
    let id = app
        .state
        .model
        .schematic
        .add_net_label(Point::new(0, 0), "gain_node".to_owned());
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_net_label(id);

    assert!(app.command_key_enabled(DesignCommand::ObjectProperties.key()));
    app.execute_command_key(DesignCommand::ObjectProperties.key());
    assert!(matches!(
        app.state.design.object_properties.draft,
        Some(rspice_schematic_editor::object_properties::ObjectPropertiesDraft::NetLabel(ref draft))
            if draft.original.id == id
    ));
    app.state.design.object_properties.close();
    app.state.model.schematic.session.read_only = true;
    assert!(!app.command_key_enabled(DesignCommand::ObjectProperties.key()));
    app.state.model.schematic.session.read_only = false;
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .net_labels
        .clear();
    assert!(
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .single_net_label()
            .is_some()
    );
    assert!(!app.command_key_enabled(DesignCommand::ObjectProperties.key()));
}

/// Reconciling a symbol against its interface needs an interface. Offering
/// the command without one puts a control on screen whose only outcome is a
/// console warning.
#[test]
fn updating_pins_from_contract_needs_an_open_symbol_with_an_interface() {
    use rspice_app_state::state::{
        Cell, CellViewRef, Library, Point, SchematicState, View, ViewType,
    };

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.workspace = Workspace::Design;

    let mut library = Library::new("work");
    let mut amp = Cell::new("amp");
    amp.add_view(View::new("schematic", ViewType::Schematic));
    amp.add_view(View::new("symbol", ViewType::Symbol));
    library.add_cell(amp);
    app.state.model.library_manager.add_library(library);
    app.state
        .open_workspace_view(CellViewRef::new("work", "amp", "symbol"));

    assert!(
        !app.command_availability(DesignCommand::SymbolUpdatePinsFromContract.key())
            .is_available(),
        "no declared interface is nothing to reconcile against"
    );

    let mut schematic = SchematicState::default();
    let port = schematic.add_component(ComponentType::Port, Point::origin());
    schematic
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.id == port)
        .expect("port exists")
        .value = "IN".to_owned();
    app.state.model.workspace.insert_schematic_editor(
        CellViewRef::new("work", "amp", "schematic").key(),
        schematic,
    );

    assert!(
        app.command_availability(DesignCommand::SymbolUpdatePinsFromContract.key())
            .is_available()
    );

    app.execute_command_key(DesignCommand::SymbolUpdatePinsFromContract.key());

    let document = app
        .state
        .model
        .load_active_symbol_document()
        .expect("document loads");
    assert!(
        document.pin("IN").is_some_and(|pin| pin.position.is_some()),
        "the declared port gained a placed pin"
    );

    app.state.model.safe_mode.active = true;
    app.state.model.safe_mode.applied.open_project_read_only = true;
    assert!(
        !app.command_availability(DesignCommand::SymbolUpdatePinsFromContract.key())
            .is_available(),
        "safe mode locks the symbol editor's edit commands"
    );
}

/// The stale-interface repair fixture: `work/div` with two ports, one
/// instance of it in the active schematic bound to the interface as it stood
/// at placement, and a testbench around the instance so the deck has a
/// complete circuit to emit.
fn app_with_a_placed_cell_instance() -> (RSpiceApp, String) {
    use rspice_app_state::state::{
        Cell, CellViewRef, Library, LibraryCellInstance, Point, SchematicState, View, ViewType,
        Wire,
    };

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.workspace = Workspace::Design;

    let mut library = Library::new("work");
    let mut div = Cell::new("div");
    div.add_view(View::new("schematic", ViewType::Schematic));
    library.add_cell(div);
    app.state.model.library_manager.add_library(library);

    let mut master = SchematicState::default();
    for (name, position) in [("a", Point::new(20, 0)), ("b", Point::new(60, 0))] {
        let id = master.add_component(ComponentType::Port, position);
        master
            .document_mut_for_test()
            .components
            .iter_mut()
            .find(|component| component.id == id)
            .expect("the placed port is retained")
            .value = name.to_owned();
    }
    master.add_component(ComponentType::Resistor, Point::new(30, 0));
    let master_key = CellViewRef::new("work", "div", "schematic").key();

    let mut binding = LibraryCellInstance::new("work", "div", "schematic");
    binding.bind_interface(&master.interface_ports());
    app.state
        .model
        .workspace
        .insert_schematic_editor(master_key.clone(), master);

    let schematic = &mut app.state.model.schematic;
    let instance = schematic.add_library_cell_component(Point::new(100, 0), binding);
    schematic.add_component(ComponentType::VoltageSource, Point::new(40, 40));
    schematic.add_component(ComponentType::Ground, Point::new(130, 20));
    schematic.add_component(ComponentType::Ground, Point::new(40, 70));
    schematic.document_mut_for_test().wires.push(Wire::new(
        1,
        vec![Point::new(40, 20), Point::new(40, 0), Point::new(70, 0)],
    ));
    schematic
        .document_mut_for_test()
        .wires
        .push(Wire::new(2, vec![Point::new(130, 0), Point::new(130, 10)]));
    schematic.recalculate_runtime_state();
    schematic
        .session
        .editor
        .selection
        .select_only_component(instance);
    (app, master_key)
}

fn rename_master_port(master: &mut rspice_app_state::state::SchematicState, from: &str, to: &str) {
    master
        .document_mut_for_test()
        .components
        .iter_mut()
        .find(|component| component.value == from)
        .unwrap_or_else(|| panic!("the master declares port '{from}'"))
        .value = to.to_owned();
}

fn placed_interface(app: &RSpiceApp) -> Vec<String> {
    app.state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.kind == ComponentType::CellInstance)
        .and_then(|component| component.library_cell.as_ref())
        .expect("the fixture places one bound cell instance")
        .terminal_order
        .clone()
}

/// The repair answers one question — is this placement stale — and it must
/// answer it the same way the deck does. Offered for a current placement it
/// would be a control whose only outcome is a refusal.
#[test]
fn updating_an_instance_interface_is_offered_only_for_a_stale_placement() {
    let (mut app, master_key) = app_with_a_placed_cell_instance();

    assert!(
        !app.command_availability(DesignCommand::UpdateInstanceInterface.key())
            .is_available(),
        "a placement that still matches its master is not stale"
    );

    rename_master_port(
        &mut app
            .state
            .model
            .workspace
            .schematic_editor_mut(&master_key)
            .expect("the fixture registers the master")
            .editor,
        "a",
        "ain",
    );

    assert!(
        app.command_availability(DesignCommand::UpdateInstanceInterface.key())
            .is_available()
    );
    app.execute_command_key(DesignCommand::UpdateInstanceInterface.key());

    assert_eq!(placed_interface(&app), ["ain", "b"]);
    assert!(
        !app.command_availability(DesignCommand::UpdateInstanceInterface.key())
            .is_available(),
        "the repaired placement is no longer stale"
    );
    assert_eq!(
        app.state.model.schematic.undo_description(),
        Some("update instance interface")
    );
}

/// Update all instances repairs every stale placement of the drawing without
/// selecting them, and the whole repair is one step of the history: one undo
/// puts every placement back.
#[test]
fn updating_all_instances_repairs_every_stale_placement_as_one_undo_step() {
    let (mut app, master_key) = app_with_a_placed_cell_instance();
    let first = app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|component| component.kind == ComponentType::CellInstance)
        .expect("the fixture places one bound cell instance")
        .clone();
    let binding = first
        .library_cell
        .clone()
        .expect("the fixture binds the instance");
    app.state
        .model
        .schematic
        .add_library_cell_component(rspice_app_state::state::Point::new(100, 200), binding);
    app.state.model.schematic.session.editor.selection.clear();
    let update_all = DesignCommand::UpdateAllInstanceInterfaces.key();
    assert!(
        !app.command_availability(update_all).is_available(),
        "nothing is stale before the master changes"
    );

    rename_master_port(
        &mut app
            .state
            .model
            .workspace
            .schematic_editor_mut(&master_key)
            .expect("the fixture registers the master")
            .editor,
        "a",
        "ain",
    );
    let interfaces = |app: &RSpiceApp| {
        app.state
            .model
            .schematic
            .document()
            .components
            .iter()
            .filter_map(|component| component.library_cell.as_ref())
            .map(|binding| binding.terminal_order.clone())
            .collect::<Vec<_>>()
    };
    assert!(app.command_availability(update_all).is_available());

    app.execute_command_key(update_all);

    assert_eq!(interfaces(&app), [["ain", "b"], ["ain", "b"]]);
    assert!(!app.command_availability(update_all).is_available());

    assert!(app.state.model.schematic.undo());
    assert_eq!(interfaces(&app), [["a", "b"], ["a", "b"]]);
    assert!(app.command_availability(update_all).is_available());
}

/// The repair exists so the deck emits the instance again. Asserting the
/// binding alone would pass on a repair that left the generator refusing.
#[test]
fn repairing_a_stale_instance_restores_its_x_line() {
    use rspice_design::hierarchy::HierarchySource;
    use rspice_simulation::netlist_gen::generate_netlist_hierarchical;

    let (mut app, master_key) = app_with_a_placed_cell_instance();
    rename_master_port(
        &mut app
            .state
            .model
            .workspace
            .schematic_editor_mut(&master_key)
            .expect("the fixture registers the master")
            .editor,
        "a",
        "ain",
    );

    let stale = {
        let hierarchy =
            HierarchySource::from_buffers(&app.state.model.workspace.content.schematic_buffers);
        generate_netlist_hierarchical(
            &app.state.model.schematic,
            &[],
            &hierarchy,
            &rspice_app_state::simulation::table_route::fixture_source_data(),
        )
    };
    assert!(
        stale
            .defects
            .iter()
            .any(|defect| defect.kind() == "stale-interface"),
        "the fixture reproduces the defect the repair exists for: {:?}",
        stale.defects
    );
    assert!(
        !stale
            .netlist
            .lines()
            .any(|line| line.trim_start().to_ascii_lowercase().starts_with("x1 ")),
        "a stale instance emits no X-line:\n{}",
        stale.netlist
    );

    app.execute_command_key(DesignCommand::UpdateInstanceInterface.key());

    let repaired = {
        let hierarchy =
            HierarchySource::from_buffers(&app.state.model.workspace.content.schematic_buffers);
        generate_netlist_hierarchical(
            &app.state.model.schematic,
            &[],
            &hierarchy,
            &rspice_app_state::simulation::table_route::fixture_source_data(),
        )
    };
    assert!(
        !repaired
            .defects
            .iter()
            .any(|defect| defect.kind() == "stale-interface"),
        "the defect the repair exists for is gone: {:?}",
        repaired.defects
    );
    assert!(
        repaired
            .netlist
            .lines()
            .any(|line| line.trim_start().to_ascii_lowercase().starts_with("x1 ")),
        "the repaired instance emits again:\n{}",
        repaired.netlist
    );
}

/// A design app with `wires` on the canvas, the wire with id `copied`
/// selected and copied, and the pointer over grid point `hover`.
fn app_with_copied_wire(
    wires: Vec<rspice_app_state::state::Wire>,
    copied: u64,
    hover: (f64, f64),
) -> RSpiceApp {
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    app.state.model.schematic.document_mut_for_test().wires = wires;
    app.state.model.schematic.init_undo_history();
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_wire(copied);
    app.execute_command_key(ids::COPY);
    app.state.model.schematic.session.editor.selection.clear();
    app.state.design.canvas_hover = Some(hover);
    app
}

/// Paste dropped its wires in and stopped: a pasted wire ending inside
/// another made a T the netlister joins with no split and no dot. The
/// paste now splits the wire it lands on and dots the T in the same undo
/// step (audit W-9).
#[test]
fn a_pasted_wire_ending_inside_another_splits_it_and_dots_the_t() {
    use rspice_app_state::state::{Point, Wire};

    let through = Wire::segment(1, Point::new(0, 100), Point::new(200, 100));
    let stub = Wire::segment(2, Point::new(300, 0), Point::new(300, 50));
    let mut app = app_with_copied_wire(vec![through.clone(), stub.clone()], 2, (10.0, 5.0));

    super::paste_by_key(&mut app);
    assert!(rspice_app_design::workbench::app::dialogs::selection::commands::floating::place_floating_paste(
        &mut app.state.design.floating_paste,
        &mut app.state.model,
        &mut app.state.workbench
    ));

    let document = app.state.model.schematic.document();
    let tee = Point::new(100, 100);
    let ends_at_tee = document
        .wires
        .iter()
        .flat_map(|wire| [wire.points[0], *wire.points.last().expect("end")])
        .filter(|point| *point == tee)
        .count();
    assert_eq!(
        ends_at_tee, 3,
        "the through wire was not split: {:?}",
        document.wires
    );
    assert!(
        document
            .junctions
            .iter()
            .any(|junction| junction.pos == tee),
        "the T has no dot"
    );

    assert!(
        app.state.model.schematic.undo(),
        "the paste is one undo step"
    );
    let document = app.state.model.schematic.document();
    assert_eq!(document.wires, vec![through, stub]);
    assert!(document.junctions.is_empty());
}

/// A pasted part whose pin lands inside a wire owns a vertex there, as a
/// placed or moved part does (audit W-9, with the pin rule of W-5).
#[test]
fn a_pasted_pin_landing_inside_a_wire_splits_it() {
    use rspice_app_state::state::{Component, ComponentType, Point, Wire};

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    let part = Component::new(1, ComponentType::Resistor, Point::new(500, 500));
    let left = part.terminal_positions()[0].1 - part.pos;
    let rail = Wire::segment(2, Point::new(100, 0), Point::new(100, 200));
    let document = app.state.model.schematic.document_mut_for_test();
    document.components.push(part);
    document.wires.push(rail);
    app.state.model.schematic.init_undo_history();
    app.state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_component(1);
    app.execute_command_key(ids::COPY);
    app.state.model.schematic.session.editor.selection.clear();
    let grid = f64::from(app.state.model.schematic.document().grid_size);
    let target = Point::new(100 - left.x, 100 - left.y);
    app.state.design.canvas_hover = Some((f64::from(target.x) / grid, f64::from(target.y) / grid));

    super::paste_by_key(&mut app);
    assert!(rspice_app_design::workbench::app::dialogs::selection::commands::floating::place_floating_paste(
        &mut app.state.design.floating_paste,
        &mut app.state.model,
        &mut app.state.workbench
    ));

    let document = app.state.model.schematic.document();
    assert_eq!(document.components.len(), 2, "the part was pasted");
    let pin = Point::new(100, 100);
    let ends_at_pin = document
        .wires
        .iter()
        .flat_map(|wire| [wire.points[0], *wire.points.last().expect("end")])
        .filter(|point| *point == pin)
        .count();
    assert_eq!(
        ends_at_pin, 2,
        "the rail was not split: {:?}",
        document.wires
    );
}

/// Library `work` with cells `a` and `b`, each with a schematic view; `a`
/// is open on the design canvas.
fn app_with_two_cells() -> RSpiceApp {
    use rspice_app_state::state::{Cell, Library, View, ViewType};

    let mut app = RSpiceApp::test_instance();
    let mut library = Library::new("work");
    for name in ["a", "b"] {
        let mut cell = Cell::new(name);
        cell.add_view(View::new("schematic", ViewType::Schematic));
        library.add_cell(cell);
    }
    app.state.model.library_manager.add_library(library);
    app.state
        .open_workspace_view(rspice_app_state::state::CellViewRef::new(
            "work",
            "a",
            "schematic",
        ));
    app.state.workbench.activate(Workspace::Design);
    app
}

/// Two inductors named L1 and L2 and a K1 coupling them, ids from `first`.
fn coupled_pair(first: u64) -> Vec<rspice_app_state::state::Component> {
    use rspice_app_state::state::{Component, ComponentType, Point};

    let x = i32::try_from(first).expect("small id") * 100;
    let mut l1 = Component::new(first, ComponentType::Inductor, Point::new(x, 0));
    l1.name = "L1".to_owned();
    let mut l2 = Component::new(first + 1, ComponentType::Inductor, Point::new(x, 100));
    l2.name = "L2".to_owned();
    let mut k1 = Component::new(
        first + 2,
        ComponentType::CoupledInductor,
        Point::new(x + 50, 50),
    );
    k1.name = "K1".to_owned();
    k1.params = "inductors=\"L1 L2\"".to_owned();
    vec![l1, l2, k1]
}

/// The clipboard belonged to each cell's editor, so a copy made in one cell
/// was gone once another cell opened, and Paste was disabled there. It
/// belongs to the app now. Copy a coupled pair in cell A, open cell B,
/// which has its own L1, L2 and K1, and paste: the copies take B's next
/// free names and the new K couples the new pair (audit E-8).
#[test]
fn a_copy_in_one_cell_pastes_into_another_with_its_coupling() {
    let mut app = app_with_two_cells();
    app.state.model.schematic.document_mut_for_test().components = coupled_pair(1);
    for id in [1, 2, 3] {
        app.state
            .model
            .schematic
            .session
            .editor
            .selection
            .select_component(id);
    }
    app.execute_command_key(ids::COPY);

    app.state
        .open_workspace_view(rspice_app_state::state::CellViewRef::new(
            "work",
            "b",
            "schematic",
        ));
    app.state.workbench.activate(Workspace::Design);
    app.state.model.schematic.document_mut_for_test().components = coupled_pair(11);
    app.state.model.schematic.init_undo_history();
    assert!(
        app.command_key_enabled(ids::PASTE),
        "a copy from cell A pastes here"
    );

    super::paste_by_key(&mut app);
    assert!(rspice_app_design::workbench::app::dialogs::selection::commands::floating::place_floating_paste(
        &mut app.state.design.floating_paste,
        &mut app.state.model,
        &mut app.state.workbench
    ));

    let document = app.state.model.schematic.document();
    assert_eq!(document.components.len(), 6);
    let pasted: Vec<_> = document
        .components
        .iter()
        .filter(|component| ![11, 12, 13].contains(&component.id))
        .collect();
    let mut names: Vec<&str> = pasted
        .iter()
        .map(|component| component.name.as_str())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["K2", "L3", "L4"]);
    let coupling = pasted
        .iter()
        .find(|component| component.name == "K2")
        .expect("K2");
    assert!(
        coupling.params.contains("L3") && coupling.params.contains("L4"),
        "the pasted K couples {}",
        coupling.params
    );
}

/// Ctrl+Z pressed while a drag was still held undid the step before it, and
/// the release then committed the drag against the snapshot taken before
/// that undo: the undone edit came back as part of "drag selection" and the
/// redo stack was lost (audit E-7). Undo and Redo now wait for the edit in
/// progress, by menu, palette or key.
#[test]
fn undo_and_redo_wait_for_the_edit_in_progress() {
    use rspice_app_state::state::{ComponentType, Point};

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    app.state
        .model
        .schematic
        .document_mut_for_test()
        .components
        .clear();
    let first = app
        .state
        .model
        .schematic
        .add_component(ComponentType::Resistor, Point::new(0, 0));
    app.state.model.schematic.clear_undo_history();
    app.state.model.schematic.init_undo_history();
    app.state
        .model
        .schematic
        .with_undo("place R2", |schematic| {
            schematic.add_component(ComponentType::Resistor, Point::new(200, 0));
        });
    let carry = |schematic: &mut rspice_app_state::state::SchematicState, to: Point| {
        schematic
            .document_mut_for_test()
            .components
            .iter_mut()
            .find(|component| component.id == first)
            .expect("R1")
            .pos = to;
    };
    let position = |app: &RSpiceApp| {
        app.state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == first)
            .map(|component| component.pos)
            .expect("R1")
    };
    let mid_drag = "finish or cancel the edit in progress first";

    // R1 is picked up and carried while the mouse is held.
    app.state.model.schematic.begin_operation("drag selection");
    carry(&mut app.state.model.schematic, Point::new(0, 100));
    assert_eq!(
        app.command_availability(ids::UNDO),
        CommandAvailability::Disabled(mid_drag)
    );
    app.execute_command_key(ids::UNDO);
    app.execute_command_key(ids::UNDO);
    assert_eq!(app.state.model.schematic.document().components.len(), 2);
    assert!(app.state.model.schematic.has_pending_operation());

    // The release commits the drag as its own step, and Undo takes back
    // exactly that, then the placement before it.
    assert!(app.state.model.schematic.end_operation());
    assert_eq!(
        app.command_availability(ids::UNDO),
        CommandAvailability::Available
    );
    app.execute_command_key(ids::UNDO);
    assert_eq!(position(&app), Point::new(0, 0));
    assert_eq!(app.state.model.schematic.document().components.len(), 2);
    app.execute_command_key(ids::UNDO);
    assert_eq!(app.state.model.schematic.document().components.len(), 1);

    // Redo waits the same way, and the redo stack survives the wait.
    app.state.model.schematic.begin_operation("drag selection");
    carry(&mut app.state.model.schematic, Point::new(0, 50));
    assert_eq!(
        app.command_availability(ids::REDO),
        CommandAvailability::Disabled(mid_drag)
    );
    app.execute_command_key(ids::REDO);
    assert_eq!(app.state.model.schematic.document().components.len(), 1);
    assert!(app.state.model.schematic.cancel_operation());
    assert_eq!(
        app.state.model.schematic.history().redo_description(),
        Some("place R2")
    );
    app.execute_command_key(ids::REDO);
    assert_eq!(app.state.model.schematic.document().components.len(), 2);
}

#[test]
fn reset_label_positions_releases_only_selected_net_names_in_one_undo() {
    use rspice_app_state::state::Point;
    use rspice_design::schematic::net_label::NetLabel;
    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    let schematic = &mut app.state.model.schematic;
    let original = (1..=3)
        .map(|id| {
            let mut label = NetLabel::new(id, Point::new(0, id as i32 * 100), format!("CLK{id}"));
            label.text_offset = Some(Point::new(40, -30));
            label
        })
        .collect::<Vec<_>>();
    let doc = schematic.document_mut_for_test();
    doc.components.clear();
    doc.wires.clear();
    doc.net_labels = original.clone();
    schematic.init_undo_history();
    for id in [1, 2] {
        schematic.session.editor.selection.select_net_label(id);
    }
    let command = DesignCommand::ResetLabelPosition.key();
    assert!(app.command_key_enabled(command));
    app.execute_command_key(command);
    let labels = &app.state.model.schematic.document().net_labels;
    for i in [0, 1] {
        assert_eq!(labels[i].pos, original[i].pos);
        assert_eq!(labels[i].text_offset, None);
    }
    assert_eq!(labels[2], original[2]);
    assert!(!app.command_key_enabled(command));
    assert!(app.state.model.schematic.undo());
    assert_eq!(app.state.model.schematic.document().net_labels, original);
    assert!(!app.state.model.schematic.can_undo());
}

#[test]
fn arrange_net_labels_repairs_a_collision_once_and_undo_keeps_the_anchor() {
    use rspice_app_state::state::{Point, Wire};
    use rspice_design::schematic::net_label::{NetLabel, NetLabelSide};

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    let document = app.state.model.schematic.document_mut_for_test();
    document.components.clear();
    document.junctions.clear();
    document.wires = vec![
        Wire::segment(1, Point::new(-100, -10), Point::new(100, -10)),
        Wire::segment(2, Point::new(-100, 0), Point::new(100, 0)),
    ];
    let original = NetLabel {
        side: NetLabelSide::Right,
        ..NetLabel::new(3, Point::origin(), "SCLK")
    };
    document.net_labels = vec![original.clone()];
    app.state.model.schematic.init_undo_history();
    let command = DesignCommand::ArrangeNetLabels.key();
    assert!(app.command_key_enabled(command));
    app.execute_command_key(command);
    let moved = &app.state.model.schematic.document().net_labels[0];
    assert_eq!(moved.pos, original.pos);
    assert_eq!(moved.side, NetLabelSide::BelowRight);
    app.execute_command_key(command);
    assert!(app.state.model.schematic.undo());
    assert_eq!(app.state.model.schematic.document().net_labels[0], original);
    assert!(!app.state.model.schematic.can_undo());
}

#[test]
fn cleanup_previews_sheet_local_repairs_then_applies_one_undo_step() {
    use rspice_app_state::state::{Point, Wire};
    use rspice_design::schematic::net_label::{NetLabel, NetLabelSide};

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    let document = app.state.model.schematic.document_mut_for_test();
    document.components.clear();
    document.junctions.clear();
    document.wires = vec![
        Wire::segment(1, Point::new(-100, -10), Point::new(100, -10)),
        Wire::segment(2, Point::new(-100, 0), Point::new(100, 0)),
    ];
    document.net_labels = vec![
        NetLabel::new(3, Point::new(-40, 0), "SCLK"),
        NetLabel::new(4, Point::new(40, 0), "MOSI"),
    ];
    let original = document.net_labels.clone();
    let wires = document.wires.clone();
    app.state.model.schematic.init_undo_history();
    let command = DesignCommand::CleanUpSchematic.key();
    assert!(app.command_key_enabled(command));
    app.execute_command_key(command);
    assert!(app.state.design.cleanup.open);
    assert_eq!(app.state.design.cleanup.change_count(), 2);
    assert_eq!(app.state.model.schematic.document().net_labels, original);
    assert!(!app.state.model.schematic.can_undo());
    let state = &mut app.state;
    state
        .design
        .cleanup
        .apply(&mut state.model, &mut state.workbench);
    assert!(!state.design.cleanup.open);
    let after = state.model.schematic.document();
    assert_eq!(after.wires, wires);
    assert!(
        after
            .net_labels
            .iter()
            .all(|label| label.side == NetLabelSide::BelowRight)
    );
    assert!(state.model.schematic.undo());
    assert_eq!(state.model.schematic.document().net_labels, original);
    assert!(!state.model.schematic.can_undo());

    // The sheet can become read-only while a preview is open.
    app.execute_command_key(command);
    let state = &mut app.state;
    state.model.schematic.session.read_only = true;
    state
        .design
        .cleanup
        .apply(&mut state.model, &mut state.workbench);
    assert_eq!(state.model.schematic.document().net_labels, original);
    assert!(!state.model.schematic.can_undo());
}

/// Two wires drawn end to end on one line stayed two wires, with a vertex
/// in the middle of a straight run, and there was no command to lay them as
/// one. Join collinear wires does, as one undo step.
#[test]
fn join_collinear_wires_lays_a_straight_run_as_one_wire_in_one_undo_step() {
    use rspice_app_state::state::{Point, Wire};

    let mut app = RSpiceApp::test_instance();
    app.state.workbench.activate(Workspace::Design);
    let first = Wire::segment(1, Point::new(0, 0), Point::new(50, 0));
    let second = Wire::segment(2, Point::new(50, 0), Point::new(100, 0));
    let document = app.state.model.schematic.document_mut_for_test();
    document.components.clear();
    document.junctions.clear();
    document.wires = vec![first.clone(), second.clone()];
    app.state.model.schematic.init_undo_history();
    assert!(app.command_key_enabled(DesignCommand::JoinCollinearWires.key()));

    app.execute_command_key(DesignCommand::JoinCollinearWires.key());

    let wires = &app.state.model.schematic.document().wires;
    assert_eq!(wires.len(), 1, "{wires:?}");
    assert_eq!(
        (wires[0].points[0], *wires[0].points.last().expect("end")),
        (Point::new(0, 0), Point::new(100, 0))
    );
    assert!(app.state.model.schematic.undo());
    assert_eq!(
        app.state.model.schematic.document().wires,
        vec![first, second]
    );
    assert!(!app.state.model.schematic.can_undo(), "one step, not two");
}

/// Repeat last command, on `.` over the canvas as Virtuoso and ADS repeat,
/// runs the last placement or edit again; an undo is never what it repeats
/// (audit G-11).
#[test]
fn repeat_runs_the_last_edit_again_on_the_canvas_key() {
    use crate::workbench::commands::vocabulary::{ShellCommand, last_repeatable};
    use rspice_app_state::state::command_catalog::{CommandPlatform, ShortcutContext};
    use rspice_app_workbench::workbench::framework::command_registry::CommandFlags;

    let repeat = ShellCommand::RepeatLastCommand;
    assert_eq!(repeat.default_shortcut_label(CommandPlatform::Desktop), ".");
    assert_eq!(
        repeat.shortcut_context(),
        ShortcutContext::EngineeringCanvas
    );
    let sharing: Vec<ShellCommand> = ShellCommand::ALL
        .iter()
        .copied()
        .filter(|command| {
            *command != repeat && command.default_shortcut_label(CommandPlatform::Desktop) == "."
        })
        .collect();
    assert!(sharing.is_empty(), "`.` is also bound to {sharing:?}");
    // Repeat remembers a command by its stable id, so every command it can
    // repeat must come back from that id as itself.
    for spec in command_registry()
        .ordered()
        .filter(|spec| spec.flags.contains(CommandFlags::REPEATABLE))
    {
        assert_eq!(
            last_repeatable(Some(spec.key.as_str())).map(|repeated| repeated.key),
            Some(spec.key),
            "{}",
            spec.key.as_str()
        );
    }

    let (mut app, _) = app_with_selected_resistor_pair();
    assert!(!repeat.is_enabled(&app), "nothing has run yet");
    let offset = |app: &RSpiceApp| {
        let components = &app.state.model.schematic.document().components;
        components[1].pos - components[0].pos
    };
    let before = offset(&app);

    app.execute_command_key(DesignCommand::RotateSelection.key());
    assert!(repeat.is_enabled(&app));
    app.execute_command_key(repeat.key());

    assert_eq!(
        offset(&app),
        rotated_cw(rotated_cw(before)),
        "Repeat turned the selection a second quarter"
    );
    app.execute_command_key(ids::UNDO);
    assert_eq!(
        vocabulary::last_repeatable(app.state.workbench.last_repeatable_command.as_deref())
            .map(|spec| spec.key),
        Some(DesignCommand::RotateSelection.key()),
        "an undo is not what Repeat repeats"
    );
}
