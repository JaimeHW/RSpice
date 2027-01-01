//! Models > Add file…, worked from the window: a model file the project has
//! never held joins the project in one gesture, every test reads it, its row
//! names the file and the section it runs, and the run reads the card of the
//! section the row picks. A model file that cannot be read is refused by
//! name. A library the project holds with no file on disk is listed as well,
//! and its row names it and where it came from.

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
    // Halved until the resistor's current and the diode's agree: the
    // current through 1 k falls and the diode's rises as the anode rises.
    let (mut low, mut high): (f64, f64) = (0.0, 5.0);
    for _ in 0..200 {
        let v = 0.5 * (low + high);
        if (5.0 - v) / 1e3 > is * ((v / vt).exp() - 1.0) {
            low = v;
        } else {
            high = v;
        }
    }
    0.5 * (low + high)
}

pub(in crate::feature_tests) fn place_test_diode(e: &mut Engineer) {
    e.top_sheet();
    let source = e.place(
        "voltage source",
        "Voltage Source",
        (100, 100),
        &[("Name", "v1"), ("DC voltage, V", "5")],
    );
    e.connect(&source, &["in", "0"]);
    let resistor = e.place(
        "resistor",
        "Resistor",
        (250, 100),
        &[("Name", "r1"), ("Resistance, Ω", "1k")],
    );
    e.connect(&resistor, &["in", "a"]);
    let diode = e.place(
        "diode",
        "Diode",
        (400, 100),
        &[("Name", "d1"), ("Model", "dx")],
    );
    e.connect(&diode, &["a", "0"]);
    e.transient("10n", "100n");
}

pub(in crate::feature_tests) fn check_saved_diode(e: &mut Engineer, is: f64) {
    let observed = held_at(&e.run(), "a", 50e-9);
    let expected = anode(is);
    assert!(
        (observed - expected).abs() <= 1e-3,
        "V(a) {observed} against {expected}"
    );
}

/// A diode on its anode's net, its card in a file the project has never
/// held: Add file… adds the file to the project in its `tt` section, the row
/// names the file and the section, and the run reads `tt`'s card with no
/// other step; `ff` picked on the row, the next run reads `ff`'s.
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

    place_test_diode(&mut e);
    let typical = held_at(&e.run(), "a", 50e-9);
    assert!(
        (typical - anode(1e-14)).abs() <= 1e-3,
        "tt: V(a) {typical} against {}",
        anode(1e-14)
    );

    e.setup_page("Models");
    e.model_section("tt", "ff");
    let choices = &e.replay.app.state.model.sim_setup.model_file_choices;
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].file, "diodes");
    assert_eq!(choices[0].sections, ["ff"]);
    let catalog = e.replay.app.state.model.parts_index();
    let dx = catalog.part_named("diodes", "dx").unwrap();
    assert_eq!(dx.text.as_deref(), Some(".model dx d(is=1e-12)"));
    assert_eq!(dx.line, Some(5));
    let fast = held_at(&e.run(), "a", 50e-9);
    assert!(
        (fast - anode(1e-12)).abs() <= 1e-3,
        "ff: V(a) {fast} against {}",
        anode(1e-12)
    );
}

/// Two sections that each define the diode its own way, both chosen: the
/// row says which two and what they define, as the run that refuses them
/// does, until one of them is chosen.
#[test]
fn a_row_says_which_two_sections_define_one_card_two_ways() {
    use rspice_app_simulate::workbench::surfaces::simulate::page_models::{
        ModelFileAction, apply_model_file_action,
    };

    let file = Scratch::new("diodes.lib", SECTIONED);
    let mut e = Engineer::new_project("diodes");
    e.add_model_file(&file.0).expect("the file is listed");
    for (sections, says_so) in [(&["tt", "ff"][..], true), (&["ff"][..], false)] {
        apply_model_file_action(
            &mut crate::workbench::features::cx(&mut e.replay.app),
            ModelFileAction::SetSections {
                index: 0,
                sections: sections.iter().map(|name| (*name).to_owned()).collect(),
            },
        );
        let shown = e.step(Vec::new()).to_vec();
        let row = shown
            .iter()
            .find(|control| control.role == Role::Row && control.label.contains("diodes.lib"))
            .expect("the file's row");
        assert_eq!(
            row.label.contains("tt and ff both define dx"),
            says_so,
            "{}",
            row.label
        );
    }
}

/// A foundry file's own section names: `typical`, `ff` and `ss`, and none
/// named `tt`.
const FOUNDRY: &str = "* One diode in a foundry's sections.\n\
                       .lib typical\n.model dx d(is=1e-14)\n.endl typical\n\
                       .lib ff\n.model dx d(is=1e-12)\n.endl ff\n\
                       .lib ss\n.model dx d(is=1e-16)\n.endl ss\n";

/// A file whose sections are named as a foundry names them, with no `tt`:
/// `typical` chosen on its row is what one run reads, and nothing asks the
/// file for a section named after a process.
#[test]
fn a_file_with_no_tt_section_runs_the_section_its_row_picks() {
    let file = Scratch::new("foundry.lib", FOUNDRY);
    let mut e = Engineer::new_project("foundry");
    e.add_model_file(&file.0).expect("the file is listed");
    diode_on_its_anode(&mut e);

    e.setup_page("Models");
    e.model_section("typical", "typical");
    let typical = held_at(&e.run(), "a", 50e-9);
    assert!(
        (typical - anode(1e-14)).abs() <= 1e-3,
        "typical: V(a) {typical} against {}",
        anode(1e-14)
    );
}

/// A foundry file's five sections, none named `tt`, the diode's saturation
/// current different in each.
const FIVE: &str = "* One diode in five foundry sections.\n\
                    .lib typical\n.model dx d(is=1e-14)\n.endl typical\n\
                    .lib ff\n.model dx d(is=1e-12)\n.endl ff\n\
                    .lib ss\n.model dx d(is=1e-16)\n.endl ss\n\
                    .lib fs\n.model dx d(is=1e-13)\n.endl fs\n\
                    .lib sf\n.model dx d(is=1e-15)\n.endl sf\n";

/// Five corners, each naming one section of a foundry's file by the file's
/// own name, run as one set from the project's test: each corner's point
/// reads its own section's card, and Verify's Corners view names every
/// corner.
#[test]
fn five_corners_naming_sections_of_one_file_run_as_one_set() {
    use rspice_app_state::state::VerificationPage;
    use rspice_app_state::workbench::workspace::Workspace;
    use rspice_simulation_contract::run_set::{
        RunSetAction, RunSetDimensionKind, RunSetState, dispatch,
    };

    let file = Scratch::new("foundry.lib", FIVE);
    let mut e = Engineer::new_project("corners");
    let name = e.add_model_file(&file.0).expect("the file is listed");
    diode_on_its_anode(&mut e);
    e.plan_measurement("va", ".MEAS TRAN va FIND V(a) AT=50n");

    // One row for the file, run at `typical`, and five corners on it.
    let corners = [
        ("nominal", "typical", 1e-14),
        ("fast", "ff", 1e-12),
        ("slow", "ss", 1e-16),
        ("fast_slow", "fs", 1e-13),
        ("slow_fast", "sf", 1e-15),
    ];
    let run_set = &mut e.replay.app.state.model.sim_setup.run_set;
    let apply = |run_set: &mut RunSetState, action: RunSetAction| {
        let transaction = dispatch(run_set, action);
        assert!(transaction.was_adopted(), "{:?}", transaction.refusal);
    };
    apply(
        run_set,
        RunSetAction::AddDimension(RunSetDimensionKind::ModelSection),
    );
    let row = run_set
        .dimensions
        .last()
        .expect("the file's row")
        .id
        .clone();
    for action in [
        RunSetAction::SetTarget {
            id: row.clone(),
            text: name.clone(),
        },
        RunSetAction::Rename {
            id: row.clone(),
            name: name.clone(),
        },
        RunSetAction::SetValues {
            id: row.clone(),
            text: "typical".to_owned(),
        },
    ] {
        apply(run_set, action);
    }
    for (corner, section, _) in corners {
        apply(
            run_set,
            RunSetAction::AddCorner {
                name: corner.to_owned(),
            },
        );
        let id = run_set.corners.last().expect("the corner").id.clone();
        apply(
            run_set,
            RunSetAction::SetCornerValue {
                id,
                dimension_id: row.clone(),
                text: section.to_owned(),
            },
        );
    }

    let run = e.run();
    for (corner, section, is) in corners {
        let analysis = run
            .analyses
            .iter()
            .find(|analysis| {
                analysis
                    .provenance
                    .as_ref()
                    .and_then(|provenance| provenance.pvt_point())
                    .is_some_and(|point| point.corner() == Some(corner))
            })
            .unwrap_or_else(|| panic!("{corner} ran"));
        let point = analysis
            .provenance
            .as_ref()
            .and_then(|provenance| provenance.pvt_point())
            .expect("attributed");
        assert_eq!(point.sections(), section, "{corner} names its section");
        let va = analysis
            .measurements
            .iter()
            .find(|measurement| measurement.name.eq_ignore_ascii_case("va"))
            .and_then(|measurement| measurement.value)
            .unwrap_or_else(|| panic!("{corner} measured V(a)"));
        assert!(
            (va - anode(is)).abs() <= 1e-3,
            "{corner} ({section}): V(a) {va} against {}",
            anode(is)
        );
    }

    e.replay.app.state.workbench.activate(Workspace::Verify);
    e.replay.app.state.simulate.verification_page = VerificationPage::Corners;
    let painted = e.painted();
    for (corner, _, _) in corners {
        assert!(
            painted.lines().any(|line| line.trim() == corner),
            "Verify's Corners view names {corner}:\n{painted}"
        );
    }
}

/// A file whose `zener` section alone defines `dz`, after a `typical` that
/// does not.
const ZENER: &str = "* A diode only the zener section defines.\n\
                     .lib typical\n.model dx d(is=1e-14)\n.endl typical\n\
                     .lib zener\n.model dz d(is=1e-12)\n.endl zener\n";

/// A part whose model only one section of a file defines, a section the
/// test chooses nothing of but its run set's row names: Check finds the
/// model where the run does, and the run reads that section's card at its
/// nominal point.
#[test]
fn a_model_only_a_rows_section_defines_passes_check_and_runs() {
    use rspice_simulation_contract::run_set::{
        RunSetAction, RunSetDimensionKind, RunSetState, dispatch,
    };

    let file = Scratch::new("zener.lib", ZENER);
    let mut e = Engineer::new_project("zener");
    let name = e.add_model_file(&file.0).expect("the file is listed");

    let run_set = &mut e.replay.app.state.model.sim_setup.run_set;
    let apply = |run_set: &mut RunSetState, action: RunSetAction| {
        let transaction = dispatch(run_set, action);
        assert!(transaction.was_adopted(), "{:?}", transaction.refusal);
    };
    apply(
        run_set,
        RunSetAction::AddDimension(RunSetDimensionKind::ModelSection),
    );
    let row = run_set
        .dimensions
        .last()
        .expect("the file's row")
        .id
        .clone();
    for action in [
        RunSetAction::SetTarget {
            id: row.clone(),
            text: name.clone(),
        },
        RunSetAction::SetValues {
            id: row.clone(),
            text: "zener".to_owned(),
        },
    ] {
        apply(run_set, action);
    }
    diode_of_on_its_anode(&mut e, "dz");

    let held = held_at(&e.run(), "a", 50e-9);
    assert!(
        (held - anode(1e-12)).abs() <= 1e-3,
        "zener: V(a) {held} against {}",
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
        refusal.contains("notes.lib was not added. ") && refusal.contains("absent.lib"),
        "{refusal}"
    );
    assert!(listed(&e).is_empty(), "nothing is listed");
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
/// is already in the project is refused, saying so.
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
        refusal.contains("diodes.lib was not added. It is already in the project."),
        "{refusal}"
    );
    assert_eq!(listed(&e).len(), 2);
}

/// A listed file moved elsewhere is not found, as every place that lists it
/// says, once the page opens again. Locate… on the bar, with its row
/// selected, is the Models page's Locate…: it points the row at the file
/// where it now is, whatever the file is called, and the row reads it from
/// there under the name it had.
#[test]
fn locate_file_repoints_a_row_at_the_file_where_it_now_is() {
    use rspice_app_services::io::file_exchange::{ScriptedChoice, script_next_choice};

    let before = Scratch::new("diodes.lib", SECTIONED);
    let mut e = Engineer::new_project("locate");
    let library = e.add_model_file(&before.0).expect("the file is listed");
    let moved = Scratch::new("moved-diodes.lib", SECTIONED);
    drop(before);
    e.setup_page("Analyses");
    e.setup_page("Models");
    crate::feature_tests::settle_model_files(&mut e.replay.app);
    let row = row_of(&mut e, "diodes.lib");
    assert!(
        row.label.contains("Not found"),
        "the row says the file is not found: {}",
        row.label
    );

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
    // before the table, offers Locate… for it the frame after.
    e.replay.app.state.simulate.models.show_library(&library);
    e.step(Vec::new());
    e.step(Vec::new());
    script_next_choice(ScriptedChoice::Chose(moved.0.clone()));
    e.press("Locate\u{2026}", Role::Button);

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
    assert_eq!(
        listed(&e),
        [library.clone()],
        "the row is repointed, not added"
    );
    assert!(
        rspice_app_state::state::model_library::reads_model_file(
            &e.replay.app.state.model.sim_setup.model_file_choices,
            &library
        ),
        "the test still reads it"
    );
    let row = row_of(&mut e, "moved-diodes.lib");
    assert!(
        !row.label.contains("Not found"),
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
    diode_of_on_its_anode(e, "dx");
}

/// The diode of `model` on its anode's net, fed from 5 V through 1 kΩ, and
/// a transient over it.
fn diode_of_on_its_anode(e: &mut Engineer, model: &str) {
    e.top_sheet();
    let source = e.place(
        "voltage source",
        "Voltage Source",
        (100, 100),
        &[("Name", "v1"), ("DC voltage, V", "5")],
    );
    e.connect(&source, &["in", "0"]);
    let resistor = e.place(
        "resistor",
        "Resistor",
        (250, 100),
        &[("Name", "r1"), ("Resistance, Ω", "1k")],
    );
    e.connect(&resistor, &["in", "a"]);
    let diode = e.place(
        "diode",
        "Diode",
        (400, 100),
        &[("Name", "d1"), ("Model", model)],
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

/// The project's model files, in the order a run reads them.
fn listed(e: &Engineer) -> Vec<String> {
    e.replay
        .app
        .state
        .model
        .model_library_manager
        .lookup_order()
        .into_iter()
        .map(|library| library.name.clone())
        .collect()
}

/// A library imported from bytes, with no file on disk, is listed with no
/// other step: its row says it is in the project, as Dependencies says it,
/// and never names the place the project keeps its bytes. The run reads its
/// card. There is nothing to add from the project, so no button offers it.
#[test]
fn an_imported_library_is_listed_and_runs() {
    let mut e = Engineer::new_project("copied");
    e.setup_page("Models");
    let library = e
        .replay
        .app
        .state
        .model
        .model_library_manager
        .load_library_bytes("diodes.lib", BARE.as_bytes().to_vec(), None)
        .expect("the bytes are imported");

    assert_eq!(listed(&e), [library.clone()]);
    let row = row_of(&mut e, &library);
    assert!(
        row.label.contains("In project")
            && !row.label.contains("imported")
            && !row.label.contains("rspice-browser"),
        "the row says the library is in the project: {}",
        row.label
    );
    assert!(
        !draws_button(&mut e, "Add from project\u{2026}"),
        "no button adds from the project"
    );

    diode_on_its_anode(&mut e);
    let held = held_at(&e.run(), "a", 50e-9);
    assert!(
        (held - anode(1e-14)).abs() <= 1e-3,
        "V(a) {held} against {}",
        anode(1e-14)
    );
}

/// A model definition written in the Models workspace is listed with no
/// other step: its row names it as written in Models and never by the place
/// the project keeps it, its row menu offers no Locate…, the bar's
/// greyed one says why when pressed, and the run reads its card.
#[test]
fn a_definition_written_in_models_is_listed_and_runs() {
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
                source_text: None,
            },
        )
        .expect("the definition is written")
        .library_name;

    e.setup_page("Models");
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
            .filter(|control| control.label == "Locate\u{2026}")
            .count(),
        1,
        "a library with no file offers no Locate\u{2026} in its menu, only the bar's"
    );
    e.escape();

    // The bar's Locate…, greyed for it, says why when pressed.
    e.replay.app.state.simulate.models.show_library(&library);
    e.step(Vec::new());
    e.step(Vec::new());
    e.press("Locate\u{2026}", Role::Button);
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
