//! Defects the acceptance suite found, each pinned at its shortest
//! reproduction.

use super::Bench;
use super::property::{Drawing, Pick, Step::*, Turn, p, replay, replay_on};
use rspice_app_design::schematic::view::selection_transform::SelectionTransform;
use rspice_app_design::workbench::app::dialogs::replace_instance::replace_instance_refusal;
use rspice_app_state::state::{ComponentType, MoveSelectionMode, Point, Rotation};
use rspice_schematic_editor::view::pointer_target::PointerTarget;

/// Replay a shrunk sequence the property test reported, from the wiring
/// fixture it was found on.
fn holds(steps: &[super::property::Step]) {
    if let Err(failure) = replay(steps) {
        panic!("{failure}");
    }
}

/// Replay a shrunk sequence the property test reported from the annotated
/// fixture.
fn holds_annotated(steps: &[super::property::Step]) {
    if let Err(failure) = replay_on(Drawing::Annotated, steps) {
        panic!("{failure}");
    }
}

/// Both fixture sheets draw a T at (200, 100). Deleting the T's right
/// branch on Sheet 1 leaves two wire ends there, which no dot marks; the
/// deletion's own dot cleanup counted Sheet 2's T at the same point as well
/// and kept Sheet 1's dot.
#[test]
fn deleting_a_t_branch_drops_its_dot_though_another_sheet_has_a_t_there() {
    holds(&[Delete(Pick::Wire(8))]);
}

/// R3 hangs upright under the T's stem. Turned, flipped and moved, then
/// dragged up and right, its top pin came to rest on the stem's line short
/// of the stem's lower end, and the stem ran down past the pin and back up
/// to it: [(240, 140), (200, 140), (200, 220), (200, 200)].
#[test]
fn a_dragged_part_never_leaves_its_wire_doubled_back() {
    holds(&[
        Transform(
            vec![Pick::Part(4), Pick::Wire(8), Pick::Part(2)],
            Turn::Clockwise,
        ),
        Transform(vec![Pick::Part(3), Pick::Part(4)], Turn::MirrorHorizontal),
        Move(
            vec![Pick::Wire(8), Pick::Part(3), Pick::Part(1)],
            p(-20, 0),
            false,
        ),
        Drag(3, vec![p(60, -20)]),
    ]);
}

/// The L right of R2 is two wires: a run from R2's pin to the corner and a
/// leg down from it. Flipping the leg top to bottom twice puts it back
/// where it was drawn; the run followed both flips, and after the second
/// it ran down to (360, 160) and back up over itself:
/// [(320, 100), (360, 100), (360, 160), (360, 100)].
#[test]
fn a_wire_flipped_back_leaves_its_neighbour_square() {
    holds(&[
        Transform(vec![Pick::Wire(12)], Turn::MirrorVertical),
        Transform(vec![Pick::Wire(12)], Turn::MirrorVertical),
    ]);
}

/// A wire drawn from R2's pin on the T's right branch to the crossing
/// wire, then R1 mirrored top to bottom with two wires: the mirror moved a
/// dot onto a point that already had one, leaving two dots on (140, 100).
#[test]
fn a_mirrored_selection_leaves_one_dot_per_point() {
    holds(&[
        Sheet,
        Sheet,
        Draw(vec![p(280, 100), p(140, 180)]),
        Transform(
            vec![Pick::Part(1), Pick::Wire(38), Pick::Wire(29)],
            Turn::MirrorVertical,
        ),
    ]);
}

/// A resistor dropped with its `-` pin on R2's `+` pin, where the T's
/// right branch ends: a pin, a pin and a wire end meet there, and the dot
/// was never placed because no wire had to split.
#[test]
fn a_part_dropped_onto_a_pin_and_a_wire_end_gets_its_dot() {
    holds(&[
        Draw(vec![p(240, 20), p(240, 140)]),
        Place(p(240, 100), Rotation::R0),
    ]);
}

/// R1 flipped down onto R4 brought wire 29 up onto the run of wire 27.
/// Flipping the crossing wire with R3 and R4 then moved both ends of wire
/// 27, which was squared again before wire 29 followed, and it ran out to
/// (120, 100) and back over wire 29:
/// [(200, 180), (200, 100), (120, 100), (180, 100)].
#[test]
fn a_followed_wire_never_doubles_back_over_a_wire_beside_it() {
    holds(&[
        Sheet,
        Sheet,
        Draw(vec![p(280, 100), p(140, 180)]),
        Draw(vec![p(280, 180), p(240, 100)]),
        Transform(
            vec![Pick::Part(1), Pick::Wire(38), Pick::Wire(29)],
            Turn::MirrorVertical,
        ),
        Transform(
            vec![Pick::Wire(35), Pick::Part(3), Pick::Part(4)],
            Turn::MirrorHorizontal,
        ),
    ]);
}

/// R4 flipped left to right put a pin on the crossing wire where the T's
/// stem crosses it, a crossing no dot is added to. Deleting the stem left
/// the pin on the wire with nothing crossing there, which earns a dot, and
/// the deletion placed none: it only takes dots away.
#[test]
fn deleting_a_wire_places_the_dot_it_makes_due() {
    holds(&[
        Draw(vec![p(220, 100), p(180, 100)]),
        Transform(vec![Pick::Part(4), Pick::Wire(25)], Turn::MirrorHorizontal),
        Delete(Pick::Wire(6)),
    ]);
}

/// A wire drawn along Sheet 2's top wire where wires already run adds
/// nothing, but the merge laid one of those wires again at another place
/// in the drawing order: a step nobody can see, which Undo then took back
/// instead of the flip before it.
#[test]
fn a_route_laid_over_existing_wires_adds_no_step() {
    holds(&[
        Sheet,
        Transform(
            vec![Pick::Part(15), Pick::Wire(23), Pick::Part(14)],
            Turn::MirrorHorizontal,
        ),
        Draw(vec![p(120, 100), p(240, 100)]),
        Undo,
    ]);
}

/// A wire drawn from R4's right pin out over R4 holds that pin at one of
/// its corners. R4 dragged down and right carried the corner with it, and
/// the run beyond was squared the way it was drawn, straight back from the
/// pin over R4: [(200, 140), (120, 140), (120, 260), (140, 260), (100, 260)].
#[test]
fn a_dragged_pin_at_a_wire_corner_never_doubles_the_wire_back() {
    holds(&[
        Transform(
            vec![Pick::Wire(8), Pick::Part(3), Pick::Wire(7)],
            Turn::Clockwise,
        ),
        Draw(vec![p(120, 180), p(40, 180)]),
        Drag(3, vec![p(40, 20), p(80, -40)]),
        Drag(4, vec![p(40, 60), p(80, 100), p(20, 80)]),
    ]);
}

/// On Sheet 2, the wire drawn from R2's pin back over R1 turns down at
/// R1's left pin. Dragging R1 up carried that corner up the wire's own
/// downward run, which was squared out to the corner and straight back
/// down: [(140, 40), (140, 100), (80, 100), (80, 80), (80, 180)].
#[test]
fn a_pin_dragged_onto_its_own_wire_never_doubles_it_back() {
    holds(&[
        Sheet,
        Draw(vec![p(280, 100), p(80, 180)]),
        Transform(vec![Pick::Wire(19), Pick::Wire(25)], Turn::Clockwise),
        Drag(13, vec![p(60, 40), p(0, -20)]),
    ]);
}

/// A resistor dropped across the T's left branch, then R1 and the new
/// resistor dragged in turn, left a wire from the pins they share out to
/// the new resistor's other pin and straight back to where it began:
/// [(160, 120), (200, 120), (160, 120)].
#[test]
fn a_wire_never_runs_out_and_back_to_where_it_began() {
    holds(&[
        Place(p(160, 100), Rotation::R180),
        Drag(1, vec![p(40, 20)]),
        Drag(25, vec![p(60, -40), p(40, 20)]),
    ]);
}

/// The T's right branch turned, R2 and R4 moved, then R3 flipped top to
/// bottom with a wire: the stem, which ends on R3's pin and starts at the
/// T, was laid up to the T and straight back down to the pin, and the T
/// still needs the stretch it doubles over:
/// [(240, 60), (240, 260), (200, 260), (200, 100), (200, 140)].
#[test]
fn a_wire_doubled_back_to_a_t_is_laid_as_two_wires() {
    holds(&[
        Transform(vec![Pick::Wire(8)], Turn::Clockwise),
        Move(vec![Pick::Part(2), Pick::Part(4)], p(-40, 0), false),
        Transform(
            vec![Pick::Part(3), Pick::Wire(39), Pick::Part(2)],
            Turn::MirrorVertical,
        ),
    ]);
}

/// A junction-tool click on the dot where a wire tees into R3's moved
/// stem took the dot away, though the wires still meet there and automatic
/// junctions mark that point.
#[test]
fn a_junction_click_keeps_a_dot_the_wires_need() {
    holds(&[
        Draw(vec![p(200, 260), p(220, 120)]),
        Drag(3, vec![p(60, -60), p(80, -40)]),
        Move(vec![Pick::Wire(33), Pick::Wire(6)], p(20, 0), false),
        Junction(p(220, 180)),
    ]);
}

/// A move undone on Sheet 1 can no longer be redone once anything is drawn,
/// on Sheet 1 or on Sheet 2: the drawing keeps one history whichever sheet
/// is in view.
#[test]
fn an_edit_after_undo_on_either_sheet_cuts_redo() {
    let moved = Move(vec![Pick::Part(1)], p(40, 0), false);
    let drawn = Draw(vec![p(400, 300), p(500, 300)]);
    holds(&[moved.clone(), Undo, drawn.clone(), Redo]);
    holds(&[moved, Undo, Sheet, drawn, Redo]);
}

/// Opening Sheet 2 after undoing a move on Sheet 1 is navigation, not an
/// edit: Redo still puts the move back, and shows Sheet 1 to do it.
#[test]
fn a_sheet_switch_after_undo_leaves_the_move_redoable() {
    holds(&[
        Move(vec![Pick::Part(1)], p(40, 0), false),
        Undo,
        Sheet,
        Redo,
    ]);
}

/// Both annotated sheets tap their bus onto the L's corner at (360, 100).
/// Moving the L's leg on Sheet 1 carried Sheet 2's tap along with it, to
/// (380, 60).
#[test]
fn moving_a_wire_leaves_another_sheets_tap_on_its_own_wire() {
    holds_annotated(&[Move(vec![Pick::Wire(12)], p(20, -40), false)]);
}

/// Sheet 2 draws what Sheet 1 does, a wire from (100, 100) to (240, 100),
/// and taps a bus onto it at (160, 100). Moving, dragging or stretching
/// Sheet 1's wire carried Sheet 2's tap along: those edits find a tap by
/// where it ends, and the sheet scope left every sheet's taps in reach.
#[test]
fn a_wire_edited_on_one_sheet_leaves_another_sheets_tap_where_it_was() {
    let mut wrong = Vec::new();
    for edit in ["move", "drag", "stretch"] {
        let mut bench = Bench::new(&[]);
        bench.draw_wire(&[p(100, 100), p(240, 100)]);
        bench.activate_sheet(1);
        bench.draw_wire(&[p(100, 100), p(240, 100)]);
        let bus = bench.draw_bus(&[p(100, 40), p(240, 40)], "DATA[7:0]");
        let tap = bench.place_tap(bus, p(160, 40), p(160, 100), "DATA[3]");
        assert_ne!(tap, 0, "no tap on Sheet 2\n{}", bench.describe());
        bench.activate_sheet(0);
        let document = bench.state().model.schematic.document();
        let wire = document
            .wires
            .iter()
            .map(|wire| wire.id)
            .find(|id| bench.sheet_of(*id) == 0)
            .expect("Sheet 1's wire");
        let taps = document.bus_taps.clone();
        match edit {
            "move" => {
                bench.select(|selection| selection.select_wire(wire));
                bench.move_selection(p(0, 40), MoveSelectionMode::Connected);
            }
            "drag" => {
                bench.select(|selection| selection.select_wire(wire));
                bench.drag(PointerTarget::Wire(wire), p(120, 100), &[p(0, 40)]);
            }
            _ => {
                bench.select(|selection| selection.select_only_wire_segment(wire, 0));
                bench.stretch_selection(p(0, 40));
            }
        }
        let document = bench.state().model.schematic.document();
        let moved = document.wires.iter().find(|candidate| candidate.id == wire);
        if moved.map(|wire| wire.points.as_slice()) != Some(&[p(100, 140), p(240, 140)][..]) {
            wrong.push(format!("the {edit} left Sheet 1's wire at {moved:?}"));
        }
        if document.bus_taps != taps {
            wrong.push(format!(
                "the {edit} on Sheet 1 carried Sheet 2's tap:\n{}",
                bench.describe()
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A dot copied alone pastes only where two of the open sheet's wires
/// meet, and not onto a dot that sheet already has. Sheet 2 draws a
/// crossing at (300, 100); pasted there on Sheet 1, which draws nothing
/// there, the dot was placed on Sheet 1 and only its cleanup took it away
/// again, and the paste said it had pasted it. With Sheet 1 drawing the
/// crossing too and Sheet 2 dotting it, the paste on Sheet 1 was refused:
/// the paste read every sheet's wires and dots.
#[test]
fn a_dot_pasted_alone_reads_only_the_open_sheets_wires_and_dots() {
    let mut wrong = Vec::new();
    for sheet_one_crosses_there in [false, true] {
        let mut bench = Bench::new(&[]);
        let cross = |bench: &mut Bench, x: i32| {
            bench.draw_wire(&[p(x - 40, 100), p(x + 40, 100)]);
            bench.draw_wire(&[p(x, 60), p(x, 140)]);
        };
        cross(&mut bench, 100);
        bench.click_junction(p(100, 100));
        if sheet_one_crosses_there {
            cross(&mut bench, 300);
        }
        bench.activate_sheet(1);
        cross(&mut bench, 300);
        if sheet_one_crosses_there {
            bench.click_junction(p(300, 100));
        }
        bench.activate_sheet(0);
        bench.select(|selection| selection.select_junction(p(100, 100)));
        bench.copy_selection();
        let mut expected = bench.dots();
        if sheet_one_crosses_there {
            expected.insert((0, 300, 100));
        }

        bench.paste_at(p(300, 100));

        let prompt = bench.state().prompt_text();
        if !sheet_one_crosses_there && prompt != Some("Nothing was pasted.") {
            wrong.push(format!(
                "with Sheet 1 empty at (300, 100), the paste said {prompt:?}"
            ));
        }
        if bench.dots() != expected {
            wrong.push(format!(
                "with Sheet 1 {} at (300, 100), the paste left dots {:?}, not {expected:?}\n{}",
                if sheet_one_crosses_there {
                    "crossing"
                } else {
                    "empty"
                },
                bench.dots(),
                bench.describe()
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Undo and Redo show the sheet each step changed. A part placed on
/// Sheet 2 and then a wire drawn on Sheet 1: the first Undo takes the wire
/// back with Sheet 1 in view, the second takes the part back on Sheet 2 and
/// shows it, and Redo puts each back on its own sheet in turn, showing it.
#[test]
fn undo_of_a_part_placed_on_sheet_2_then_a_wire_on_sheet_1_shows_each_sheet_in_turn() {
    let mut bench = Bench::new(&[]);
    bench.activate_sheet(1);
    bench.place(ComponentType::Resistor, Point::new(100, 100), Rotation::R0);
    bench.activate_sheet(0);
    bench.draw_wire(&[Point::new(0, 0), Point::new(100, 0)]);
    let counts = |bench: &Bench| {
        let document = bench.state().model.schematic.document();
        (document.components.len(), document.wires.len())
    };
    assert_eq!(counts(&bench), (1, 1));

    bench.undo();
    assert_eq!(counts(&bench), (1, 0), "the wire is undone first");
    assert_eq!(
        bench.active_sheet(),
        0,
        "Sheet 1, where the wire was, stays in view"
    );
    bench.undo();
    assert_eq!(counts(&bench), (0, 0), "then the part");
    assert_eq!(
        bench.active_sheet(),
        1,
        "the part's undo shows Sheet 2: {:?}",
        bench.state().prompt_text()
    );

    bench.redo();
    assert_eq!(counts(&bench), (1, 0), "the part is redone first");
    assert_eq!(bench.active_sheet(), 1, "on Sheet 2, in view");
    let part = bench.state().model.schematic.document().components[0].id;
    assert_eq!(bench.sheet_of(part), 1, "the part is back on Sheet 2");
    bench.redo();
    assert_eq!(counts(&bench), (1, 1), "then the wire");
    assert_eq!(
        bench.active_sheet(),
        0,
        "the wire's redo shows Sheet 1: {:?}",
        bench.state().prompt_text()
    );
    let wire = bench.state().model.schematic.document().wires[0].id;
    assert_eq!(bench.sheet_of(wire), 0, "the wire is back on Sheet 1");
}

/// A resistor dropped with both pins inside one straight wire stands in
/// series on it. The wire split at each pin and the piece between the pins
/// stayed under the body, wired from pin to pin, so the resistor was
/// shorted: the deck joined both its ends and both neighbours on one net.
#[test]
fn a_part_dropped_across_a_wire_stands_in_series_on_it() {
    let mut bench = Bench::new(&[
        ("R1", ComponentType::Resistor, p(100, 100), Rotation::R0),
        ("R2", ComponentType::Resistor, p(400, 100), Rotation::R0),
    ]);
    bench.draw_wire(&[p(120, 100), p(380, 100)]);
    bench.place(ComponentType::Resistor, p(250, 100), Rotation::R0);
    assert_eq!(
        bench.nets(),
        super::nets(&[&["R1.-", "R3.+"], &["R2.+", "R3.-"]]),
        "{}",
        bench.describe()
    );
    assert_eq!(bench.dots(), super::dots(&[]), "{}", bench.describe());

    bench.undo();
    assert_eq!(
        bench.nets(),
        super::nets(&[&["R1.-", "R2.+"]]),
        "{}",
        bench.describe()
    );
}

/// It stands in series there too when one of its pins lands on the wire's
/// corner, on its end at another part's pin, or on a branch. The wire was
/// only opened with both pins strictly inside one leg, so one grid step
/// decided whether the resistor counted or was shorted.
#[test]
fn a_part_dropped_with_a_pin_on_a_corner_an_end_or_a_branch_stands_in_series() {
    let parts = |r2: Point| {
        [
            ("R1", ComponentType::Resistor, p(100, 100), Rotation::R0),
            ("R2", ComponentType::Resistor, r2, Rotation::R0),
        ]
    };
    let in_series = super::nets(&[&["R1.-", "R3.+"], &["R2.+", "R3.-"]]);

    let mut corner = Bench::new(&parts(p(320, 200)));
    corner.draw_wire(&[p(120, 100), p(300, 100), p(300, 200)]);
    corner.place(ComponentType::Resistor, p(280, 100), Rotation::R0);
    assert_eq!(corner.nets(), in_series, "corner: {}", corner.describe());

    let mut end = Bench::new(&parts(p(400, 100)));
    end.draw_wire(&[p(120, 100), p(380, 100)]);
    end.place(ComponentType::Resistor, p(360, 100), Rotation::R0);
    assert_eq!(end.nets(), in_series, "end: {}", end.describe());

    let mut branch = Bench::new(&[
        parts(p(400, 100))[0],
        parts(p(400, 100))[1],
        ("C1", ComponentType::Capacitor, p(280, 200), Rotation::R0),
    ]);
    branch.draw_wire(&[p(120, 100), p(380, 100)]);
    branch.draw_wire(&[p(260, 100), p(260, 200)]);
    branch.place(ComponentType::Resistor, p(240, 100), Rotation::R0);
    assert_eq!(
        branch.nets(),
        super::nets(&[&["R1.-", "R3.+"], &["C1.+", "R2.+", "R3.-"]]),
        "branch: {}",
        branch.describe()
    );
}

/// A wire drawn across a part to bypass it goes where the part goes: a
/// Move of both, connected or not, a drag of the part and a paste of both
/// keep it, although both pins stand on it.
#[test]
fn a_wire_that_bypasses_a_part_stays_when_the_part_moves() {
    let build = || {
        let mut bench = Bench::new(&[("R1", ComponentType::Resistor, p(250, 300), Rotation::R0)]);
        bench.draw_wire(&[p(230, 300), p(270, 300)]);
        let bypass = bench.state().model.schematic.document().wires[0].id;
        let part = bench.state().model.schematic.document().components[0].id;
        bench.select(|selection| {
            selection.select_component(part);
            selection.select_wire(bypass);
        });
        (bench, part)
    };
    let bypassed = super::nets(&[&["R1.+", "R1.-"]]);
    for mode in [
        MoveSelectionMode::Connected,
        MoveSelectionMode::BreakConnections,
    ] {
        let (mut bench, _) = build();
        bench.move_selection(p(100, 40), mode);
        assert_eq!(bench.nets(), bypassed, "{mode:?}: {}", bench.describe());
    }
    let (mut dragged, part) = build();
    dragged.drag_part(part, &[p(100, 40)]);
    assert_eq!(dragged.nets(), bypassed, "drag: {}", dragged.describe());

    let (mut pasted, _) = build();
    pasted.copy_selection();
    pasted.paste_at(p(500, 300));
    assert_eq!(
        pasted.nets(),
        super::nets(&[&["R1.+", "R1.-"], &["R2.+", "R2.-"]]),
        "paste: {}",
        pasted.describe()
    );
}

/// R1 is wired to R2 by one straight wire. Dragging R1 about lays the wire
/// with other corners each time, and which of them stood on a pin was kept
/// in a list that was not renumbered with them: Move then refused R1, and
/// Replace its neighbour, until the drawing was opened again. A pin's wires
/// are the ones that end where it stands.
#[test]
fn a_part_dragged_about_can_still_be_moved_and_its_neighbour_replaced() {
    let mut bench = Bench::new(&[
        ("R1", ComponentType::Resistor, p(100, 100), Rotation::R0),
        ("R2", ComponentType::Resistor, p(240, 100), Rotation::R0),
    ]);
    bench.draw_wire(&[p(120, 100), p(220, 100)]);
    bench.open_cell("parts");
    bench.open_cell("top");
    let joined = super::nets(&[&["R1.-", "R2.+"]]);
    let [r1, r2] = [0, 1].map(|at| bench.state().model.schematic.document().components[at].id);

    bench.drag_part(r1, &[p(-20, -20)]);
    bench.drag_part(r1, &[p(20, -20)]);
    assert_eq!(bench.nets(), joined, "{}", bench.describe());

    bench.select(|selection| selection.select_only_component(r1));
    bench.move_selection(p(0, 60), MoveSelectionMode::Connected);
    let part = &bench.state().model.schematic.document().components[0];
    assert_eq!(part.pos, p(100, 120), "Move takes R1");
    assert_eq!(bench.nets(), joined, "{}", bench.describe());

    bench.select(|selection| selection.select_only_component(r2));
    let state = bench.state();
    assert_eq!(
        replace_instance_refusal(&state.design.property_registry, &state.model),
        None,
        "R2 can be replaced"
    );
}

/// R1's output wire ends at (200, 100), where the wire on to R2 starts, or
/// runs on past it so the wire to R2 meets its run in a T. Dragging R1 and
/// its wire up, or moving them with Move, carried the part and its wire and
/// left the wire to R2 behind on the old spot: the stage was cut off and
/// the deck split the net. Turning them left the wire to R2 behind at the
/// T. The wire to R2 follows the stage's wire as it follows a pin, square,
/// and one undo puts both back.
#[test]
fn a_moved_stage_keeps_the_wire_that_hangs_on_its_own_wire() {
    let mut wrong = Vec::new();
    for meeting in ["end", "tee"] {
        for edit in ["drag", "move", "turn"] {
            let mut bench = Bench::new(&[
                ("R1", ComponentType::Resistor, p(100, 100), Rotation::R0),
                ("R2", ComponentType::Resistor, p(300, 200), Rotation::R0),
            ]);
            bench.draw_wire(&[p(120, 100), p(200, 100)]);
            bench.draw_wire(&[p(200, 100), p(200, 200), p(280, 200)]);
            let stage = wire_with_end(&bench, p(120, 100));
            if meeting == "tee" {
                // The stage's wire runs on through the T without a vertex
                // there, as one drawn before the T or dragged over it does.
                let state = bench.state_mut();
                let document = state.model.schematic.document_mut_for_test();
                for wire in &mut document.wires {
                    if wire.id == stage {
                        wire.points = vec![p(120, 100), p(240, 100)];
                    }
                }
                state.model.schematic.recalculate_runtime_state();
                state.model.schematic.clear_undo_history();
                state.sync_active_schematic_to_workspace();
            }
            let document = bench.state().model.schematic.document();
            let r1 = document
                .components
                .iter()
                .find(|part| part.name == "R1")
                .map(|part| part.id)
                .expect("R1");
            let drawn = document.wires.clone();
            let joined = super::nets(&[&["R1.-", "R2.+"]]);
            assert_eq!(bench.nets(), joined, "{meeting}\n{}", bench.describe());
            bench.select(|selection| {
                selection.select_component(r1);
                selection.select_wire(stage);
            });
            match edit {
                "drag" => bench.drag_part(r1, &[p(0, -20), p(0, -40)]),
                "move" => bench.move_selection(p(0, -40), MoveSelectionMode::Connected),
                _ => bench.turn_selection(SelectionTransform::RotateClockwise),
            }
            let case = format!("the {edit} of a stage whose wire meets the next at its {meeting}");
            let document = bench.state().model.schematic.document();
            let follows = document.wires.iter().any(|wire| {
                wire.id != stage
                    && (wire.points.first() == Some(&p(200, 60))
                        || wire.points.last() == Some(&p(200, 60)))
            });
            if edit != "turn" && !follows {
                wrong.push(format!(
                    "{case} left the wire to R2 behind:\n{}",
                    bench.describe()
                ));
            }
            if let Some(slanted) = document.wires.iter().find(|wire| !wire.is_orthogonal()) {
                wrong.push(format!("{case} slanted {:?}", slanted.points));
            }
            if bench.nets() != joined {
                wrong.push(format!("{case} split the net:\n{}", bench.describe()));
            }
            bench.undo();
            let document = bench.state().model.schematic.document();
            let r1_at = document.components.iter().find(|part| part.id == r1);
            if document.wires != drawn || r1_at.map(|part| part.pos) != Some(p(100, 100)) {
                wrong.push(format!("one undo of {case} left:\n{}", bench.describe()));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The wire with an end at `point` on the active document.
fn wire_with_end(bench: &Bench, point: Point) -> u64 {
    bench
        .state()
        .model
        .schematic
        .document()
        .wires
        .iter()
        .find(|wire| wire.points.first() == Some(&point) || wire.points.last() == Some(&point))
        .map(|wire| wire.id)
        .unwrap_or_else(|| panic!("no wire ends at {point:?}\n{}", bench.describe()))
}

/// R1 stands off the grid, as a drawing made on another grid leaves it,
/// with the label IN on its left pin and a probe on its right pin. Snap
/// Selection to Grid with the part, the label and the probe selected moved
/// the label and the probe with the part and then once more by their own
/// steps: both left the pins and the pin's net lost its name. They land on
/// the pins, and one undo puts all three back.
#[test]
fn aligning_parts_keeps_a_selected_probe_on_its_pin() {
    let mut wrong = Vec::new();
    for command in ["align-selection-left", "align-selection-top"] {
        let mut bench = Bench::new(&[
            ("R1", ComponentType::Resistor, p(0, 0), Rotation::R0),
            ("R2", ComponentType::Resistor, p(200, 100), Rotation::R0),
        ]);
        let probe = bench.place_probe(p(220, 100));
        let document = bench.state().model.schematic.document();
        let parts = document
            .components
            .iter()
            .map(|part| part.id)
            .collect::<Vec<_>>();
        let drawn = document.clone();
        bench.select(|selection| {
            for part in &parts {
                selection.select_component(*part);
            }
            selection.select_probe(probe);
        });
        bench.command(command);
        let document = bench.state().model.schematic.document();
        let r2 = document.components.iter().find(|part| part.name == "R2");
        let pin = r2.map(|part| part.pos + p(20, 0));
        if r2.map(|part| part.pos) == Some(p(200, 100)) {
            wrong.push(format!(
                "{command} left R2 where it was:\n{}",
                bench.describe()
            ));
        }
        let probe_at = document.probes.iter().find(|probe_| probe_.id == probe);
        if probe_at.map(|probe| probe.position) != pin {
            wrong.push(format!(
                "{command} took the probe to {:?}, off R2's pin at {pin:?}",
                probe_at.map(|probe| probe.position)
            ));
        }
        bench.undo();
        let document = bench.state().model.schematic.document();
        if document.components != drawn.components || document.probes != drawn.probes {
            wrong.push(format!("one undo of {command} left:\n{}", bench.describe()));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A lone straight wire flipped along its own run, or turned twice, lies
/// where it lay. The wire that met its end swung round onto the far end and
/// came back along the flipped wire to its own run: two wires lay on each
/// other there, and a later click or drag picked the hidden one. After the
/// flip the wire on the end keeps its course; after two turns it still meets
/// the turned wire and lies on no other wire. One undo takes each turn back.
#[test]
fn a_wire_flipped_along_its_run_leaves_the_wire_on_its_end_in_place() {
    let mut wrong = Vec::new();
    for turns in [
        &[SelectionTransform::MirrorVertical][..],
        &[SelectionTransform::RotateClockwise; 2][..],
        &[SelectionTransform::RotateCounterClockwise; 2][..],
    ] {
        let mut bench = Bench::new(&[]);
        bench.draw_wire(&[p(200, 340), p(200, 400)]);
        bench.draw_wire(&[p(200, 400), p(380, 400)]);
        let flipped = wire_with_end(&bench, p(200, 340));
        let drawn = bench.state().model.schematic.document().wires.clone();
        bench.select(|selection| selection.select_wire(flipped));
        for turn in turns {
            bench.turn_selection(*turn);
        }
        let document = bench.state().model.schematic.document();
        let turned = document.wires.iter().find(|wire| wire.id == flipped);
        let follower = document.wires.iter().find(|wire| wire.id != flipped);
        let (Some(turned), Some(follower)) = (turned, follower) else {
            panic!("{turns:?} lost a wire:\n{}", bench.describe());
        };
        let mut ends =
            [turned.points[0], turned.points[turned.points.len() - 1]].map(|end| (end.x, end.y));
        ends.sort_unstable();
        if ends != [(200, 340), (200, 400)] {
            wrong.push(format!("{turns:?} moved the wire:\n{}", bench.describe()));
        }
        let meets = [
            follower.points[0],
            follower.points[follower.points.len() - 1],
        ]
        .into_iter()
        .any(|end| turned.contains_point(end));
        if !meets || doubled_stretch(document.wires.iter().map(|wire| wire.points.as_slice())) {
            wrong.push(format!("{turns:?} left:\n{}", bench.describe()));
        }
        if turns.len() == 1 && follower.points != [p(200, 400), p(380, 400)] {
            wrong.push(format!(
                "the flip moved the wire on its end:\n{}",
                bench.describe()
            ));
        }
        for _ in turns {
            bench.undo();
        }
        if bench.state().model.schematic.document().wires != drawn {
            wrong.push(format!("undoing {turns:?} left:\n{}", bench.describe()));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Whether two of `wires`, each its vertices, square and on the 10 grid,
/// run along the same stretch.
fn doubled_stretch<'a>(wires: impl IntoIterator<Item = &'a [Point]>) -> bool {
    let mut stretches = std::collections::HashSet::new();
    for points in wires {
        let mut own = std::collections::HashSet::new();
        for leg in points.windows(2) {
            let step = Point::new(
                (leg[1].x - leg[0].x).signum() * 10,
                (leg[1].y - leg[0].y).signum() * 10,
            );
            let mut at = leg[0];
            while at != leg[1] {
                let next = Point::new(at.x + step.x, at.y + step.y);
                own.insert((
                    (at.x.min(next.x), at.y.min(next.y)),
                    (at.x.max(next.x), at.y.max(next.y)),
                ));
                at = next;
            }
        }
        if !stretches.is_disjoint(&own) {
            return true;
        }
        stretches.extend(own);
    }
    false
}

/// R1's wire drops into the middle of the run from R2 to R3 and ends there,
/// a T with no vertex on the run, as a wire drawn before the T or dragged
/// onto it leaves it. A Connected Move or a drag of R1 with its wire took
/// the wire's end off the run: R1 was cut off and the netlist split. The
/// wire's end stays on the run, the run stays straight, the wire keeps
/// square corners and lies on no other, moved across the run as well, and
/// one undo puts it all back.
#[test]
fn a_moved_wire_keeps_the_run_its_end_tees_into() {
    let mut wrong = Vec::new();
    for edit in ["move", "drag"] {
        for travel in [p(0, -40), p(40, -40), p(40, 0), p(0, 40)] {
            let mut bench = Bench::new(&[
                ("R1", ComponentType::Resistor, p(200, 60), Rotation::R90),
                ("R2", ComponentType::Resistor, p(80, 200), Rotation::R0),
                ("R3", ComponentType::Resistor, p(320, 200), Rotation::R0),
            ]);
            bench.draw_wire(&[p(100, 200), p(300, 200)]);
            bench.draw_wire(&[p(200, 80), p(200, 200)]);
            // The run goes on through the T without a vertex there.
            let state = bench.state_mut();
            let document = state.model.schematic.document_mut_for_test();
            document
                .wires
                .retain(|wire| wire.points != [p(200, 200), p(300, 200)]);
            for wire in &mut document.wires {
                if wire.points == [p(100, 200), p(200, 200)] {
                    wire.points = vec![p(100, 200), p(300, 200)];
                }
            }
            state.model.schematic.recalculate_runtime_state();
            state.model.schematic.clear_undo_history();
            state.sync_active_schematic_to_workspace();
            let drop = wire_with_end(&bench, p(200, 80));
            let run = wire_with_end(&bench, p(100, 200));
            let document = bench.state().model.schematic.document();
            let r1 = document
                .components
                .iter()
                .find(|part| part.name == "R1")
                .map(|part| part.id)
                .expect("R1");
            let drawn = document.wires.clone();
            let joined = bench.nets();
            assert_eq!(drawn.len(), 2, "{}", bench.describe());
            assert!(
                joined.iter().any(|net| net.len() == 3),
                "R1, R2 and R3 share the run\n{}",
                bench.describe()
            );
            bench.select(|selection| {
                selection.select_component(r1);
                selection.select_wire(drop);
            });
            match edit {
                "move" => bench.move_selection(travel, MoveSelectionMode::Connected),
                _ => bench.drag_part(r1, &[p(travel.x / 2, travel.y / 2), travel]),
            }
            let case = format!("a {edit} by {travel:?}");
            let document = bench.state().model.schematic.document();
            if bench.nets() != joined {
                wrong.push(format!("{case} split the net:\n{}", bench.describe()));
            }
            if let Some(slanted) = document.wires.iter().find(|wire| !wire.is_orthogonal()) {
                wrong.push(format!("{case} slanted {:?}", slanted.points));
            }
            let run_now = document.wires.iter().find(|wire| wire.id == run);
            if run_now.map(|wire| wire.points.as_slice()) != Some(&[p(100, 200), p(300, 200)][..]) {
                wrong.push(format!("{case} bent the run:\n{}", bench.describe()));
            }
            if doubled_stretch(document.wires.iter().map(|wire| wire.points.as_slice())) {
                wrong.push(format!("{case} doubled a wire:\n{}", bench.describe()));
            }
            bench.undo();
            if bench.state().model.schematic.document().wires != drawn {
                wrong.push(format!("one undo of {case} left:\n{}", bench.describe()));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The net `part.pin` is on in the deck, by name.
fn net_name_of(bench: &Bench, part: &str, pin: &str) -> Option<String> {
    let document = bench.projected();
    let extracted = rspice_design::connectivity::extract(&document, |_| None, |_| None);
    let id = document.components.iter().find(|c| c.name == part)?.id;
    extracted
        .terminals
        .iter()
        .find(|terminal| terminal.component_id == id && terminal.pin == pin)
        .map(|terminal| terminal.net_name.clone())
}

/// R1 stands off the grid, as a drawing made on another grid leaves it,
/// with the label IN on its left pin and a probe on its right pin. Snap
/// Selection to Grid with the part, the label and the probe selected moved
/// the label and the probe with the part and then once more by their own
/// steps: both left the pins and the pin's net lost its name. They land on
/// the pins, and one undo puts all three back.
#[test]
fn snapping_a_part_to_the_grid_keeps_its_label_and_probe_on_its_pins() {
    let mut wrong = Vec::new();
    for with_probe in [false, true] {
        let mut bench = Bench::new(&[("R1", ComponentType::Resistor, p(103, 47), Rotation::R0)]);
        let label = bench.place_label(p(83, 47), "IN");
        let probe = bench.place_probe(p(123, 47));
        let document = bench.state().model.schematic.document();
        let r1 = document.components[0].id;
        let grid = document.grid_size;
        let drawn = document.clone();
        bench.select(|selection| {
            selection.select_component(r1);
            selection.select_net_label(label);
            if with_probe {
                selection.select_probe(probe);
            }
        });
        bench.command("snap-selection-to-grid");
        let case = if with_probe {
            "the part, its label and its probe"
        } else {
            "the part and its label"
        };
        let document = bench.state().model.schematic.document();
        let at = document.components[0].pos;
        if at.x % grid != 0 || at.y % grid != 0 {
            wrong.push(format!("snapping {case} left R1 off the grid at {at:?}"));
        }
        let label_at = document.net_labels.iter().find(|l| l.id == label);
        if label_at.map(|label| label.pos) != Some(at + p(-20, 0)) {
            wrong.push(format!(
                "snapping {case} took the label off R1's pin:\n{}",
                bench.describe()
            ));
        }
        let probe_at = document.probes.iter().find(|probe_| probe_.id == probe);
        if probe_at.map(|probe| probe.position) != Some(at + p(20, 0)) {
            wrong.push(format!(
                "snapping {case} took the probe off R1's pin: {:?}",
                probe_at.map(|probe| probe.position)
            ));
        }
        if net_name_of(&bench, "R1", "+").as_deref() != Some("IN") {
            wrong.push(format!(
                "snapping {case} renamed R1's left net {:?}",
                net_name_of(&bench, "R1", "+")
            ));
        }
        bench.undo();
        let document = bench.state().model.schematic.document();
        if document.components != drawn.components
            || document.net_labels != drawn.net_labels
            || document.probes != drawn.probes
        {
            wrong.push(format!(
                "one undo of snapping {case} left:\n{}",
                bench.describe()
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
