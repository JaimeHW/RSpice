//! Models > Add file…, worked from the window: a model file the project has
//! never held is imported and listed on the test in one gesture, its row
//! names the file and the section it runs, and the run reads the card of the
//! section the row picks. A model file that cannot be read is refused by
//! name. Models > Add from project… lists a library the project holds with
//! no file on disk, and its row names it and where it came from.

use egui::accesskit::Role;
use rspice_app_state::state::SimulationRun;

use crate::feature_tests::engineer::{Engineer, Scratch};

/// One diode card in two process sections, its saturation current a hundred
/// times larger in `ff`.
const SECTIONED: &str = "* One diode in two process sections.\n\
                         .lib tt\n.model dx d(is=1e-14)\n.endl tt\n\
                         .lib ff\n.model dx d(is=1e-12)\n.endl ff\n";

/// V(`node`) held at `time`.
fn held_at(run: &SimulationRun, node: &str, time: f64) -> f64 {
    let wave = run
        .analyses
        .iter()
        .flat_map(|analysis| &analysis.waveforms)
        .find(|wave| wave.name.eq_ignore_ascii_case(&format!("V({node})")))
        .unwrap_or_else(|| panic!("no V({node}) in the run"));
    let index = wave
        .x
        .read_whole()
        .unwrap()
        .iter()
        .rposition(|t| *t <= time)
        .expect("a sample at or before the time");
    wave.y.sample(index).expect("a sample at the index")
}

/// The diode's anode, fed from 5 V through 1 kΩ, where the diode's current
/// `is (exp(v/vt) - 1)` meets the resistor's at 27 °C.
fn anode(is: f64) -> f64 {
    let vt = 1.380_649e-23 * 300.15 / 1.602_176_634e-19;
    let mut v: f64 = 0.6;
    for _ in 0..100 {
        let diode = is * ((v / vt).exp() - 1.0);
        let residual = (5.0 - v) / 1e3 - diode;
        let slope = -1e-3 - is * (v / vt).exp() / vt;
        v -= residual / slope;
    }
    v
}

/// A diode on its anode's net, its card in a file the project has never
/// held: Add file… imports and lists the file in its `tt` section, the row
/// names the file and the section, and the run reads `tt`'s card; `ff` picked
/// on the row, the next run reads `ff`'s.
#[test]
fn a_model_file_from_the_page_is_listed_and_runs_the_section_its_row_picks() {
    let file = Scratch::new("diodes.lib", SECTIONED);
    let mut e = Engineer::new_project("diodes");
    assert_eq!(
        e.add_model_file(&file.0),
        Ok("diodes".to_owned()),
        "the file is listed"
    );
    let shown = e.step(Vec::new()).to_vec();
    assert!(
        shown.iter().any(|control| control.role == Role::Row
            && control.label.contains("diodes.lib")
            && control.label.contains("Section: tt")),
        "the row names diodes.lib and runs tt: {:?}",
        shown
            .iter()
            .filter(|control| control.role == Role::Row)
            .map(|control| control.label.as_str())
            .collect::<Vec<_>>()
    );

    e.top_sheet();
    let source = e.place(
        "voltage source",
        "Voltage Source",
        (100, 100),
        &[("Instance", "v1"), ("DC voltage, V", "5")],
    );
    e.connect(&source, &["in", "0"]);
    let resistor = e.place(
        "resistor",
        "Resistor",
        (250, 100),
        &[("Instance", "r1"), ("Resistance, Ω", "1k")],
    );
    e.connect(&resistor, &["in", "a"]);
    let diode = e.place(
        "diode",
        "Diode",
        (400, 100),
        &[("Instance", "d1"), ("Model", "dx")],
    );
    e.connect(&diode, &["a", "0"]);
    e.transient("10n", "100n");

    let typical = held_at(&e.run(), "a", 50e-9);
    assert!(
        (typical - anode(1e-14)).abs() <= 1e-3,
        "tt: V(a) {typical} against {}",
        anode(1e-14)
    );

    e.setup_page("Models");
    e.model_section("tt", "ff");
    let binding = &e.replay.app.state.model.sim_setup.model_bindings[0];
    assert_eq!(binding.selected_corner.as_deref(), Some("ff"));
    let fast = held_at(&e.run(), "a", 50e-9);
    assert!(
        (fast - anode(1e-12)).abs() <= 1e-3,
        "ff: V(a) {fast} against {}",
        anode(1e-12)
    );
}

/// A model file whose include is not there is refused by its name and why,
/// and the project neither holds nor lists it.
#[test]
fn a_model_file_that_cannot_be_read_is_refused_by_name() {
    let file = Scratch::new(
        "notes.lib",
        "* Includes a file that is not there.\n.include absent.lib\n",
    );
    let mut e = Engineer::new_project("refused");
    let refusal = e.add_model_file(&file.0).expect_err("the file is refused");
    assert!(
        refusal.contains("notes.lib was not added: ") && refusal.contains("absent.lib"),
        "{refusal}"
    );
    assert!(
        e.replay.app.state.model.sim_setup.model_bindings.is_empty(),
        "nothing is listed"
    );
    assert!(
        e.replay
            .app
            .state
            .model
            .model_library_manager
            .get_library("notes")
            .is_none(),
        "nothing is imported"
    );
}

/// The one diode card of another file, so two files listed together define
/// different models.
const OTHER: &str = "* Another diode.\n.lib tt\n.model dy d(is=1e-14)\n.endl tt\n";

/// The row of Models whose words name `file`.
fn row_of(e: &mut Engineer, file: &str) -> crate::feature_tests::replay::Control {
    let shown = e.step(Vec::new()).to_vec();
    shown
        .iter()
        .find(|control| control.role == Role::Row && control.label.contains(file))
        .cloned()
        .unwrap_or_else(|| {
            panic!(
                "a row names {file}: {:?}",
                shown
                    .iter()
                    .filter(|control| control.role == Role::Row)
                    .map(|control| control.label.as_str())
                    .collect::<Vec<_>>()
            )
        })
}

/// Add file… takes several files at once, in the order picked; a file that
/// is already on the list is refused, saying so.
#[test]
fn several_files_are_added_at_once_and_one_already_listed_is_refused() {
    let first = Scratch::new("diodes.lib", SECTIONED);
    let second = Scratch::new("others.lib", OTHER);
    let mut e = Engineer::new_project("several");
    assert_eq!(
        e.add_model_files(&[first.0.clone(), second.0.clone()]),
        Ok(vec!["diodes".to_owned(), "others".to_owned()]),
        "both files are listed, in the order picked"
    );
    let refusal = e
        .add_model_file(&first.0)
        .expect_err("a file already listed is refused");
    assert!(
        refusal.contains("diodes.lib was not added: it is already on the list"),
        "{refusal}"
    );
    assert_eq!(e.replay.app.state.model.sim_setup.model_bindings.len(), 2);
}

/// A listed file moved elsewhere: Locate file… on the bar, with its row
/// selected, points the row at the file where it now is, and the row reads it
/// from there.
#[test]
fn locate_file_repoints_a_row_at_the_file_where_it_now_is() {
    use rspice_app_services::io::file_exchange::{ScriptedChoice, script_next_choice};

    let before = Scratch::new("diodes.lib", SECTIONED);
    let mut e = Engineer::new_project("locate");
    let library = e.add_model_file(&before.0).expect("the file is listed");
    let moved = Scratch::new("diodes.lib", SECTIONED);
    drop(before);

    let read_from = |e: &Engineer| {
        e.replay
            .app
            .state
            .model
            .model_library_manager
            .get_library(&library)
            .and_then(|held| held.root_path.clone())
    };
    let was = read_from(&e);

    // The row is selected when the page next draws, and the bar, drawn
    // before the table, offers Locate file… for it the frame after.
    e.replay.app.state.simulate.models.show_library(&library);
    e.step(Vec::new());
    e.step(Vec::new());
    script_next_choice(ScriptedChoice::Chose(moved.0.clone()));
    e.press("Locate file\u{2026}", Role::Button);

    let started = std::time::Instant::now();
    while read_from(&e) == was {
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "the row was not repointed: {}",
            e.replay.app.state.model.analysis_lifecycle_status.message()
        );
        e.step(Vec::new());
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let now = read_from(&e).expect("the library reads from a file");
    let canonical =
        |path: &std::path::Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    assert_eq!(
        canonical(&now),
        canonical(&moved.0),
        "the row reads the moved file"
    );
    let bindings = &e.replay.app.state.model.sim_setup.model_bindings;
    assert_eq!(bindings.len(), 1, "the row is repointed, not added");
    assert_eq!(bindings[0].library_name, library);
    assert!(bindings[0].enabled);
    let row = row_of(&mut e, "diodes.lib");
    assert!(
        !row.label.contains("File not found"),
        "the row reads the file where it now is: {}",
        row.label
    );
}

/// A finding about a listed file opens Models with that file's row selected,
/// whatever page was open.
#[test]
fn a_model_file_finding_opens_models_with_its_row_selected() {
    use rspice_app_state::state::{PreflightRemediation, SimulationPage};

    let first = Scratch::new("diodes.lib", SECTIONED);
    let second = Scratch::new("others.lib", OTHER);
    let mut e = Engineer::new_project("route");
    let listed = e
        .add_model_files(&[first.0.clone(), second.0.clone()])
        .expect("both files are listed");
    e.setup_page("Analyses");
    crate::workbench::diagnostic_routes::apply_remediation(
        &mut e.replay.app,
        PreflightRemediation::PlanModels {
            library: Some(listed[1].clone()),
        },
    );
    e.step(Vec::new());
    e.step(Vec::new());
    assert_eq!(
        e.replay.app.state.simulate.simulation_page,
        SimulationPage::Models
    );
    assert_eq!(
        e.replay.app.state.simulate.models.selected(),
        [listed[1].clone()]
    );
}

/// Models is one table of files: the cards that restated it are gone, and
/// none of their words is drawn.
#[test]
fn models_draws_one_table_and_none_of_the_cards_that_restated_it() {
    let file = Scratch::new("diodes.lib", SECTIONED);
    let mut e = Engineer::new_project("cards");
    e.add_model_file(&file.0).expect("the file is listed");
    let painted = e.painted();
    for head in ["Order", "File", "Section", "Status"] {
        assert!(
            painted.lines().any(|line| line == head),
            "the table heads {head}"
        );
    }
    for gone in [
        "Binding policy",
        "Reproducibility",
        "Qualification gate",
        "Model closure",
        "Digest",
        "Corner section",
    ] {
        assert!(!painted.contains(gone), "{gone} is not drawn:\n{painted}");
    }
}

/// One diode card with no sections.
const BARE: &str = "* One diode.\n.model dx d(is=1e-14)\n";

/// The diode of `dx` on its anode's net, fed from 5 V through 1 kΩ, and a
/// transient over it.
fn diode_on_its_anode(e: &mut Engineer) {
    e.top_sheet();
    let source = e.place(
        "voltage source",
        "Voltage Source",
        (100, 100),
        &[("Instance", "v1"), ("DC voltage, V", "5")],
    );
    e.connect(&source, &["in", "0"]);
    let resistor = e.place(
        "resistor",
        "Resistor",
        (250, 100),
        &[("Instance", "r1"), ("Resistance, Ω", "1k")],
    );
    e.connect(&resistor, &["in", "a"]);
    let diode = e.place(
        "diode",
        "Diode",
        (400, 100),
        &[("Instance", "d1"), ("Model", "dx")],
    );
    e.connect(&diode, &["a", "0"]);
    e.transient("10n", "100n");
}

/// Whether Models draws a button named `label`.
fn draws_button(e: &mut Engineer, label: &str) -> bool {
    e.step(Vec::new())
        .iter()
        .any(|control| control.role == Role::Button && control.label == label)
}

/// Models > Add from project…, the list answered with `library`.
fn add_from_project(e: &mut Engineer, library: &str) {
    e.setup_page("Models");
    e.press("Add from project\u{2026}", Role::Button);
    e.press(library, Role::Button);
}

/// The libraries the test lists, in order.
fn listed(e: &Engineer) -> Vec<String> {
    e.replay
        .app
        .state
        .model
        .sim_setup
        .model_bindings
        .iter()
        .map(|binding| binding.library_name.clone())
        .collect()
}

/// A library imported from bytes, with no file on disk: Add from project…
/// offers it, taking it lists it as one undo step, its row names it as
/// imported and never by the place the project keeps its bytes, and the run
/// reads its card. With nothing left to add, the button is not drawn.
#[test]
fn an_imported_library_is_added_from_the_project_and_runs() {
    let mut e = Engineer::new_project("imported");
    e.setup_page("Models");
    assert!(
        !draws_button(&mut e, "Add from project\u{2026}"),
        "a project holding no such library draws no Add from project\u{2026}"
    );
    let library = e
        .replay
        .app
        .state
        .model
        .model_library_manager
        .load_library_bytes("diodes.lib", BARE.as_bytes().to_vec(), None)
        .expect("the bytes are imported");

    add_from_project(&mut e, &library);
    assert_eq!(listed(&e), [library.clone()]);
    let row = row_of(&mut e, &library);
    assert!(
        row.label.contains("imported") && !row.label.contains("rspice-browser"),
        "the row names the library as imported: {}",
        row.label
    );
    assert!(
        !draws_button(&mut e, "Add from project\u{2026}"),
        "nothing is left to add"
    );

    assert!(
        e.replay
            .app
            .state
            .model
            .undo_simulation_setup()
            .is_some_and(|undone| undone.is_ok()),
        "the addition is on the test's history"
    );
    assert!(listed(&e).is_empty(), "one undo takes it back");

    add_from_project(&mut e, &library);
    diode_on_its_anode(&mut e);
    let held = held_at(&e.run(), "a", 50e-9);
    assert!(
        (held - anode(1e-14)).abs() <= 1e-3,
        "V(a) {held} against {}",
        anode(1e-14)
    );
}

/// A model definition written in the Models workspace: Add from project…
/// offers it, its row names it as written in Models and never by the place
/// the project keeps it, its row menu offers no Locate file…, the bar's
/// greyed one says why when pressed, and the run reads its card.
#[test]
fn a_definition_written_in_models_is_added_from_the_project_and_runs() {
    use std::collections::BTreeMap;

    use rspice_app_state::state::model_library::ProjectModelDefinition;

    let mut e = Engineer::new_project("written");
    let library = e
        .replay
        .app
        .state
        .model
        .model_library_manager
        .create_project_model(
            "diode definitions",
            &ProjectModelDefinition {
                name: "dx".to_owned(),
                spice_type: "D".to_owned(),
                description: "One diode".to_owned(),
                numeric_parameters: BTreeMap::from([("is".to_owned(), 1e-14)]),
                string_parameters: BTreeMap::new(),
            },
        )
        .expect("the definition is written")
        .library_name;

    add_from_project(&mut e, &library);
    assert_eq!(listed(&e), [library.clone()]);
    let row = row_of(&mut e, &library);
    assert!(
        row.label.contains("written in Models") && !row.label.contains("__rspice_project__"),
        "the row names the library as written in Models: {}",
        row.label
    );

    let at = row.center;
    let secondary = |pressed| egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Secondary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    e.step(vec![egui::Event::PointerMoved(at), secondary(true)]);
    e.step(vec![secondary(false)]);
    let menu = e.step(Vec::new()).to_vec();
    assert!(
        menu.iter()
            .any(|control| control.role == Role::Button && control.label == "Copy path"),
        "the row menu is open"
    );
    assert_eq!(
        menu.iter()
            .filter(|control| control.label == "Locate file\u{2026}")
            .count(),
        1,
        "a library with no file offers no Locate file\u{2026} in its menu, only the bar's"
    );
    e.escape();

    // The bar's Locate file…, greyed for it, says why when pressed.
    e.replay.app.state.simulate.models.show_library(&library);
    e.step(Vec::new());
    e.step(Vec::new());
    e.press("Locate file\u{2026}", Role::Button);
    // The status bar, drawn before the page, takes the reason a frame on.
    e.step(Vec::new());
    assert_eq!(
        e.replay.app.state.prompt_text().map(str::trim),
        Some(format!("{library} is written in Models, not a file on disk.").as_str())
    );
    assert_eq!(listed(&e), [library.clone()], "nothing is repointed");

    diode_on_its_anode(&mut e);
    let held = held_at(&e.run(), "a", 50e-9);
    assert!(
        (held - anode(1e-14)).abs() <= 1e-3,
        "V(a) {held} against {}",
        anode(1e-14)
    );
}
