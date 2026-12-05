//! Sweep value on the canvas, through whole frames: a part's menu opens a
//! card beside the part, Run adds one axis to the run set and runs it, the
//! drawing keeps its value while the canvas letters the swept values, Undo
//! and Remove each take the axis away, and the card counts the points with
//! every other axis and refuses what the machine cannot hold. The card
//! lists the values a row each, Enter adding the next row, or runs a range,
//! linear or a decade at a time, listing the values it runs.

use super::veriloga_flow_tests::User;
use super::*;
use crate::workbench::session::project_transactions::create_example_project;
use rspice_app_design::schematic::view::context_menu::{
    ContextEntry, execute_context_action, menu_entries,
};
use rspice_app_design::schematic::view::schematic_symbol_context;
use rspice_app_design::workbench::app_state::interaction_state::ContextTarget;
use rspice_app_state::workbench::examples::EXAMPLES;
use rspice_app_state::workbench::workspace::Workspace;
use rspice_app_workbench::workbench::framework::command_registry::ids;
use rspice_schematic_editor::view::context_menu::ContextAction;
use rspice_simulation::execution::run_memory::{
    MachineMemory, forget_machine_memory_here, pretend_machine_memory_here,
};
use rspice_simulation_contract::run_set::{AxisTarget, RunSetDimensionKind, RunSetMachine};
use rspice_vocabulary::hierarchy_path::InstancePath;

/// The voltage divider example in Design: VCC swept from 0 to 5 V into R1
/// 10k over R2 10k, `out` between them.
fn divider() -> User {
    let mut app = RSpiceApp::test_instance();
    create_example_project(&mut app.state, EXAMPLES[1]).expect("the example opens as a project");
    let mut user = User::new(app);
    user.app.state.workbench.activate(Workspace::Design);
    user.settle();
    user
}

fn part_id(user: &User, name: &str) -> u64 {
    user.app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|part| part.name == name)
        .unwrap_or_else(|| panic!("{name} is drawn"))
        .id
}

fn part_value(user: &User, name: &str) -> String {
    let id = part_id(user, name);
    user.component(id).value
}

/// Right-click `name` and take its menu's Sweep value row: the row is
/// offered on the part's menu under that name, and opens the card.
fn sweep_value_on(user: &mut User, name: &str) {
    let id = part_id(user, name);
    let state = &mut user.app.state;
    state
        .model
        .schematic
        .session
        .editor
        .selection
        .select_only_component(id);
    let at = user.component(id).pos;
    let state = &mut user.app.state;
    state.design.interaction.context_target = Some((ContextTarget::Component(id), (at.x, at.y)));
    let offered = menu_entries(&state.canvas_facts(), ContextTarget::Component(id))
        .into_iter()
        .any(|entry| {
            matches!(entry, ContextEntry::Command(command)
                if command.action == ContextAction::SweepValue
                    && command.label == "Sweep value\u{2026}")
        });
    assert!(offered, "{name}'s menu offers Sweep value");
    let symbol_context = schematic_symbol_context(state);
    execute_context_action(
        ContextAction::SweepValue,
        &mut state.canvas_parts(),
        at,
        &symbol_context,
    );
    user.settle();
    assert!(user.app.state.design.interaction.part_sweep_open());
}

/// Type `values` into the card's list, a row each: the first over the
/// part's own value, which the first row holds selected, and Enter before
/// each of the rest, which adds its row and moves the caret into it.
fn type_rows(user: &mut User, values: &[&str]) {
    for (index, value) in values.iter().enumerate() {
        if index > 0 {
            user.frame(vec![key(egui::Key::Enter)]);
            user.settle();
        }
        user.frame(vec![egui::Event::Text((*value).to_owned())]);
        user.settle();
    }
}

/// Click the card's field `name` and type `text` over what it holds.
fn type_into(user: &mut User, name: &str, text: &str) {
    user.click(name);
    let select_all = egui::Event::Key {
        key: egui::Key::A,
        physical_key: Some(egui::Key::A),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::COMMAND,
    };
    user.frame(vec![select_all, egui::Event::Text(text.to_owned())]);
    user.settle();
}

fn key(key: egui::Key) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }
}

/// Finish the list from the keyboard, Enter after its last value adding an
/// empty row and Enter in that row running it, and frame until the run has
/// ended.
fn enter_and_run(user: &mut User) {
    user.frame(vec![key(egui::Key::Enter)]);
    user.settle();
    press_and_run(user, key(egui::Key::Enter));
}

/// Send `event`, which runs the card, and frame until the run has ended.
fn press_and_run(user: &mut User, event: egui::Event) {
    let before = user.app.state.model.simulation.retained.runs.len();
    user.frame(vec![event]);
    user.wait_for("the sweep's run", |app| {
        let simulation = &app.state.model.simulation;
        simulation.retained.runs.len() > before
            && !simulation.execution.has_active_execution()
            && !simulation.execution.trigger_simulation
    });
    user.settle();
}

/// The run set's part axes: each one's part, parameter, name and values.
fn part_axes(user: &User) -> Vec<(String, String, String, Vec<String>)> {
    user.app
        .state
        .model
        .sim_setup
        .run_set
        .dimensions
        .iter()
        .filter(|axis| axis.kind() == RunSetDimensionKind::InstanceParameter)
        .map(|axis| {
            let (part, parameter) = axis.target.instance_parameter().expect("a part is named");
            (
                part.to_string(),
                parameter.to_owned(),
                axis.name.clone(),
                axis.values()
                    .iter()
                    .map(|value| value.lexical.clone())
                    .collect(),
            )
        })
        .collect()
}

/// Whether the last frame lettered `text`.
fn painted(user: &User, text: &str) -> bool {
    fn holds(shape: &egui::Shape, text: &str) -> bool {
        match shape {
            egui::Shape::Text(run) => run.galley.text() == text,
            egui::Shape::Vec(shapes) => shapes.iter().any(|shape| holds(shape, text)),
            _ => false,
        }
    }
    user.shapes
        .iter()
        .any(|clipped| holds(&clipped.shape, text))
}

/// R1 swept from its menu over 1k, 2k and 4k: the card counts three points
/// and Enter runs them. The run set holds one axis on R1's resistance, the
/// drawing's R1 still reads 10k while the canvas letters `1k…4k (3)` in its
/// place, and the run holds three results, each labelled by R1's value and
/// each with V(out) at VCC = 5 V the divider's 5 · 10k / (R1 + 10k).
#[test]
fn sweep_value_on_a_part_runs_each_value_and_leaves_the_drawing_alone() {
    let mut user = divider();
    sweep_value_on(&mut user, "R1");
    user.expect("Sweep R1 \u{b7} resistance");
    type_rows(&mut user, &["1k", "2k", "4k"]);
    user.expect("3 points");
    enter_and_run(&mut user);

    assert!(!user.app.state.design.interaction.part_sweep_open());
    assert_eq!(
        part_axes(&user),
        [(
            "/R1".to_owned(),
            "value".to_owned(),
            "R1 resistance".to_owned(),
            vec!["1k".to_owned(), "2k".to_owned(), "4k".to_owned()],
        )]
    );
    assert_eq!(
        part_value(&user, "R1"),
        "10k",
        "the drawing keeps its value"
    );
    assert!(
        painted(&user, "1k\u{2026}4k (3)"),
        "the canvas letters the swept values in R1's place"
    );

    let run = user.app.state.model.simulation.active_run().expect("a run");
    // Each analysis of the test, at each of R1's values.
    let solved = run
        .analyses
        .iter()
        .map(|analysis| {
            let point = analysis
                .provenance()
                .and_then(|provenance| provenance.pvt_point())
                .expect("each result is a point of the sweep");
            let swept = point
                .swept_values()
                .iter()
                .map(|value| (value.name.clone(), value.value.clone()))
                .collect::<Vec<_>>();
            let out = analysis
                .waveforms
                .iter()
                .find(|wave| wave.name.eq_ignore_ascii_case("V(out)"))
                .expect("V(out) in the result");
            let at_five = out.y.sample(out.y.len() - 1).expect("a value at 5 V");
            (swept, at_five)
        })
        .collect::<Vec<_>>();
    let mut points = solved
        .iter()
        .map(|(swept, _)| swept.clone())
        .collect::<Vec<_>>();
    points.sort();
    points.dedup();
    assert_eq!(
        points,
        ["1k", "2k", "4k"].map(|value| vec![("R1".to_owned(), value.to_owned())]),
        "{solved:?}"
    );
    for (swept, out) in &solved {
        let value = &swept[0].1;
        let ohms = rspice_vocabulary::quantity::engineering::parse_engineering_value(value)
            .expect("a resistance");
        let expected = 5.0 * 10e3 / (ohms + 10e3);
        assert!(
            (out - expected).abs() < 1e-6,
            "R1 = {value}: V(out) = {out}, not {expected}"
        );
    }
}

/// Undo takes the swept axis back in one step and the canvas letters R1's
/// own value again; Redo restores it. The card opened again on the swept
/// part holds its values and offers Remove, which takes the axis away.
#[test]
fn undo_and_remove_each_take_the_sweep_away_in_one_step() {
    let mut user = divider();
    sweep_value_on(&mut user, "R1");
    type_rows(&mut user, &["1k", "2k"]);
    enter_and_run(&mut user);
    assert_eq!(part_axes(&user).len(), 1);
    assert!(painted(&user, "1k\u{2026}2k (2)"));

    user.app.execute_command_key(ids::UNDO);
    user.settle();
    assert!(part_axes(&user).is_empty(), "one Undo takes the sweep back");
    assert!(!painted(&user, "1k\u{2026}2k (2)"));
    assert_eq!(part_value(&user, "R1"), "10k");

    user.app.execute_command_key(ids::REDO);
    user.settle();
    assert_eq!(part_axes(&user).len(), 1, "Redo puts the sweep back");

    sweep_value_on(&mut user, "R1");
    user.expect("Remove");
    user.click("Remove");
    assert!(part_axes(&user).is_empty(), "Remove takes the axis away");
    assert!(!user.app.state.design.interaction.part_sweep_open());
    assert!(!painted(&user, "1k\u{2026}2k (2)"));
}

/// Where the last frame lettered `text`.
fn lettered_at(user: &User, text: &str) -> Option<egui::Rect> {
    fn find(shape: &egui::Shape, text: &str) -> Option<egui::Rect> {
        match shape {
            egui::Shape::Text(run) if run.galley.text() == text => {
                Some(shape.visual_bounding_rect())
            }
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| find(shape, text)),
            _ => None,
        }
    }
    user.shapes
        .iter()
        .find_map(|clipped| find(&clipped.shape, text))
}

/// Where the canvas draws the part `name`'s body.
fn body_on_screen(user: &User, name: &str) -> egui::Rect {
    let id = part_id(user, name);
    let (x0, y0, x1, y1) = user.component(id).bounding_box();
    let canvas = user.expect("Schematic canvas");
    let editor = &user.app.state.model.schematic.session.editor;
    let zoom = editor.zoom as f32;
    let at = |x: i32, y: i32| {
        canvas.min
            + egui::vec2(
                editor.pan.0 as f32 + x as f32 * zoom,
                editor.pan.1 as f32 + y as f32 * zoom,
            )
    };
    egui::Rect::from_two_pos(at(x0, y0), at(x1, y1))
}

/// Where the open card stands.
fn card(user: &User) -> egui::Rect {
    user.ctx
        .memory(|memory| memory.area_rect(egui::Id::new(("rspice.canvas-entry", "part-sweep"))))
        .expect("the card is open")
}

/// The card opens beside R1, clear of its body, its name and its value,
/// and, opened again once R1 is swept, clear of the swept values the canvas
/// letters in the value's place.
#[test]
fn the_card_stands_beside_the_part_clear_of_its_body_and_texts() {
    let mut user = divider();
    sweep_value_on(&mut user, "R1");
    let open = card(&user);
    let body = body_on_screen(&user, "R1");
    assert!(!open.intersects(body), "{open:?} covers R1's body {body:?}");
    for text in ["R1", "10k"] {
        let lettered = lettered_at(&user, text).expect("R1 letters its name and value");
        assert!(
            !open.intersects(lettered),
            "{open:?} covers {text} at {lettered:?}"
        );
    }
    assert!(
        open.left() >= body.right() || open.right() <= body.left(),
        "beside the part, not over or under it: {open:?}"
    );

    type_rows(&mut user, &["1k", "2k", "4k"]);
    enter_and_run(&mut user);
    sweep_value_on(&mut user, "R1");
    let open = card(&user);
    let swept = lettered_at(&user, "1k\u{2026}4k (3)").expect("R1 letters its swept values");
    assert!(!open.intersects(swept), "{open:?} covers {swept:?}");
    assert!(!open.intersects(body_on_screen(&user, "R1")));
}

/// Whether the card names a row of R1's list `row`, counted from 1.
fn lists_row(user: &User, row: usize) -> bool {
    let name = format!("R1 resistance {row}");
    user.named.iter().any(|(named, _)| *named == name)
}

/// R1's own value stands in the list's first row; Enter after a value adds
/// the next row and moves into it. A row's remove button is reached from
/// its value with Tab and pressed with Space, and the list runs without it.
#[test]
fn enter_adds_a_row_and_a_rows_remove_button_takes_it_away() {
    let mut user = divider();
    sweep_value_on(&mut user, "R1");
    assert!(lists_row(&user, 1) && !lists_row(&user, 2));
    user.expect("1 point");

    type_rows(&mut user, &["1k", "2k", "4k"]);
    assert!(lists_row(&user, 3) && !lists_row(&user, 4));
    user.expect("3 points");

    user.click("R1 resistance 2");
    user.frame(vec![key(egui::Key::Tab)]);
    user.settle();
    user.frame(vec![key(egui::Key::Space)]);
    user.settle();
    assert!(!lists_row(&user, 3), "the row is taken away");
    user.expect("2 points");

    enter_and_run(&mut user);
    assert_eq!(
        part_axes(&user)[0].3,
        ["1k", "4k"],
        "the run set sweeps what the list holds"
    );
}

/// A value that does not read is marked in its own row, saying why; the
/// card counts the values that read, says why it does not run, and does not.
#[test]
fn a_value_that_does_not_read_is_marked_in_its_row_and_not_run() {
    let mut user = divider();
    sweep_value_on(&mut user, "R1");
    type_rows(&mut user, &["1k", "abc"]);
    let marked: Vec<&String> = user
        .described
        .iter()
        .filter(|(_, description)| description.contains("abc"))
        .map(|(name, _)| name)
        .collect();
    assert_eq!(marked, ["R1 resistance 2"], "{:?}", user.described);
    user.expect("1 point");
    let why = rspice_simulation_contract::run_set::read_value(
        "abc",
        RunSetDimensionKind::InstanceParameter,
    )
    .expect_err("abc is not a value");
    assert!(painted(&user, &why), "the card says why it does not run");

    user.frame(vec![key(egui::Key::Enter)]);
    user.settle();
    user.frame(vec![key(egui::Key::Enter)]);
    user.settle();
    assert!(user.app.state.design.interaction.part_sweep_open());
    assert!(part_axes(&user).is_empty(), "nothing runs");
}

/// Range runs From to To in so many points, evenly, or so many a decade
/// with Log, listing the values it runs; Enter runs it, and the run set
/// holds the range as written.
#[test]
fn a_range_runs_its_points_evenly_or_a_decade_at_a_time() {
    let mut user = divider();
    sweep_value_on(&mut user, "R1");
    user.click("Range");
    type_into(&mut user, "From", "1k");
    type_into(&mut user, "To", "1Meg");
    type_into(&mut user, "Points", "4");
    user.expect("4 points");
    for value in ["1k \u{3a9}", "334k \u{3a9}", "667k \u{3a9}", "1Meg \u{3a9}"] {
        user.expect(value);
    }

    user.click("Log");
    assert!(painted(&user, "per decade"), "Log's points are a decade's");
    user.expect("13 points");
    user.expect("1.77828k \u{3a9}");
    press_and_run(&mut user, key(egui::Key::Enter));
    let axis = user
        .app
        .state
        .model
        .sim_setup
        .run_set
        .dimensions
        .iter()
        .find(|axis| axis.kind() == RunSetDimensionKind::InstanceParameter)
        .expect("the range's axis")
        .clone();
    assert_eq!(
        axis.written(),
        &rspice_simulation_contract::run_set::WrittenValues::Range {
            start: "1k".to_owned(),
            stop: "1Meg".to_owned(),
            spacing: rspice_simulation_contract::run_set::RangeSpacing::PerDecade { points: 4 },
        }
    );
    assert_eq!(axis.values().len(), 13);
}

/// The most points a run set may make on `machine`.
fn capacity(machine: RunSetMachine) -> usize {
    let (mut fits, mut over) = (1_usize, 1_usize << 40);
    while over - fits > 1 {
        let middle = fits + (over - fits) / 2;
        if machine.refusal("", middle as f64, "").is_none() {
            fits = middle;
        } else {
            over = middle;
        }
    }
    fits
}

/// With R2 already swept over four values, the card on R1 counts the cross
/// product, "3 × 4 of R2 = 12 points". Values that make more
/// points with R2's than the machine holds are refused there, naming the
/// memory the machine has, and Enter does not run them.
#[test]
fn the_card_counts_every_axis_and_refuses_a_sweep_the_machine_cannot_hold() {
    let mut user = divider();
    let mut axis = rspice_simulation_contract::run_set::RunSetDimension::new(
        "r2-sweep",
        RunSetDimensionKind::InstanceParameter,
        &["5k", "10k", "15k", "20k"],
    );
    axis.target = AxisTarget::InstanceParameter {
        part: Some(InstancePath::parse("/R2").expect("a path")),
        parameter: "value".to_owned(),
    };
    axis.name = "R2 resistance".to_owned();
    user.app.state.model.sim_setup.run_set.dimensions = vec![axis];
    user.settle();

    sweep_value_on(&mut user, "R1");
    type_rows(&mut user, &["1k", "2k", "3k"]);
    user.expect("3 \u{d7} 4 of R2 = 12 points");

    // Escape leaves the card and the run set as they were.
    user.frame(vec![key(egui::Key::Escape)]);
    user.settle();
    assert!(!user.app.state.design.interaction.part_sweep_open());
    assert_eq!(part_axes(&user).len(), 1);

    let memory = MachineMemory {
        installed_bytes: 64 << 20,
        free_bytes: 64 << 20,
    };
    pretend_machine_memory_here(memory);
    let room = capacity(rspice_simulation::execution::run_set_machine(Some(memory)));
    // R1's values alone fit; with R2's four they do not.
    let over = room / 4 + 1;
    sweep_value_on(&mut user, "R1");
    user.click("Range");
    type_into(&mut user, "From", "1k");
    type_into(&mut user, "To", "2k");
    type_into(&mut user, "Points", &over.to_string());
    // The refusal stands under the fields, and is what the range's first
    // field says of itself.
    let refusal = user
        .described
        .iter()
        .find(|(name, description)| name == "From" && description.contains("this computer has"))
        .map(|(_, description)| description.clone())
        .unwrap_or_else(|| panic!("the card refuses the sweep: {:?}", user.described));
    assert!(
        refusal.contains(&format!("{} points", grouped(over * 4))),
        "{refusal}"
    );
    let runs = user.app.state.model.simulation.retained.runs.len();
    user.frame(vec![key(egui::Key::Enter)]);
    user.settle();
    forget_machine_memory_here();
    assert!(
        user.app.state.design.interaction.part_sweep_open(),
        "Enter keeps a refused sweep's card open"
    );
    assert_eq!(
        part_axes(&user).len(),
        1,
        "the run set holds R2's axis alone"
    );
    assert_eq!(user.app.state.model.simulation.retained.runs.len(), runs);
}

/// `count` with its thousands grouped, as the refusal writes it.
fn grouped(count: usize) -> String {
    let digits = count.to_string();
    let mut out = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}
