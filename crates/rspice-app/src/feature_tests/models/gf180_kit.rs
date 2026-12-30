//! The GF180MCU kit as its foundry ships it, added through the Add model
//! files sheet: `sm141064.ngspice`, whose corners read sections of the same
//! file, and `design.ngspice` beside it, whose switches the kit's cards
//! read. The project lists the kit's sections, Place puts down `nmos_3p3`,
//! a family of size bins, and its curves solve, reading what a run of the
//! project reads: the same model text, and the same currents as the bench
//! run as a deck.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use egui::accesskit::Role;
use rspice_app_runs::simulation::controller::test_execution::run_manual_batch_at_within;
use rspice_app_services::io::file_exchange::{ScriptedChoice, script_next_choice};
use rspice_app_state::workbench::workspace::Workspace;
use rspice_model_library::lookup::DefinitionKind;
use rspice_model_library::{NamedModelSources, model_bin_family};
use rspice_results::run::SimulationRunLifecycle;
use rspice_simulation::model_curves::{CurveModel, CurveRunError, CurveSet, Fixture};
use rspice_simulation::model_sources::PartNamedSources;

use crate::feature_tests::engineer::Scratch;
use crate::feature_tests::replay::{Control, Replay, only};

/// How long the curves of a kit part may take in an unoptimized build
/// before they are taken to have hung.
const CURVES_LIMIT: Duration = Duration::from_secs(10 * 60);

/// The folder the kit is vendored in, unmodified.
fn kit_folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the workspace root")
        .join("tests")
        .join("gf180mcu")
        .join("models")
}

/// A press and release at the centre of the first control `matches` finds
/// in a fresh frame.
fn press(replay: &mut Replay, what: &str, matches: impl Fn(&Control) -> bool) {
    let shown = replay.frames(Vec::new());
    let at = shown
        .iter()
        .find(|control| matches(control))
        .unwrap_or_else(|| {
            panic!(
                "nothing on show is {what}; the frame shows {:#?}",
                shown
                    .iter()
                    .map(|control| (control.role, control.label.as_str()))
                    .collect::<Vec<_>>()
            )
        })
        .center;
    replay.press_at(at);
}

/// The text one frame paints, a run of text a line.
fn painted(replay: &mut Replay) -> String {
    fn collect(shape: &egui::epaint::Shape, painted: &mut String) {
        match shape {
            egui::epaint::Shape::Text(text) => {
                painted.push_str(&text.galley.job.text);
                painted.push('\n');
            }
            egui::epaint::Shape::Vec(shapes) => {
                for shape in shapes {
                    collect(shape, painted);
                }
            }
            _ => {}
        }
    }
    let output = replay.frame(Vec::new());
    let mut text = String::new();
    for clipped in &output.shapes {
        collect(&clipped.shape, &mut text);
    }
    text
}

/// A session on the Models workspace with the kit and `design.ngspice`
/// added through the sheet Add model file opens, both picked at once and
/// added with its Add button.
fn kit_added() -> Replay {
    let folder = kit_folder();
    let mut replay = Replay::new().sized(egui::vec2(1800.0, 1100.0));
    replay.app.state.workbench.activate(Workspace::Models);
    script_next_choice(ScriptedChoice::ChoseSeveral(vec![
        folder.join("sm141064.ngspice"),
        folder.join("design.ngspice"),
    ]));
    press(&mut replay, "Add model file\u{2026}", |control| {
        control.role == Role::Button && control.label == "Add model file\u{2026}"
    });
    let started = Instant::now();
    while !replay.app.state.models.model_files.is_read() {
        assert!(
            started.elapsed() < Duration::from_secs(300),
            "the kit was never read"
        );
        replay.frame(Vec::new());
        std::thread::sleep(Duration::from_millis(20));
    }
    let shown = replay.frames(Vec::new());
    // The switches file holds nothing but parameters, and says how many:
    // its row is read as text, its words its value.
    let design = shown
        .iter()
        .filter(|control| control.value.starts_with("design.ngspice"))
        .map(|control| control.value.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        design,
        ["design.ngspice, 6 parameters"],
        "the sheet says what design.ngspice holds"
    );
    let add = only(&shown, "Add 2 files", Role::Button).center;
    replay.press_at(add);
    replay.frames(Vec::new());
    assert!(
        !replay.app.state.models.model_files.is_open(),
        "Add closed the sheet"
    );
    let manager = &replay.app.state.model.model_library_manager;
    let listed = manager
        .lookup_order()
        .into_iter()
        .map(|library| library.name.clone())
        .collect::<Vec<_>>();
    for library in ["sm141064", "design"] {
        assert!(
            manager.get_library(library).is_some(),
            "{library} joined the project, which lists {listed:?}; the status line says {:?}",
            replay
                .app
                .state
                .workbench
                .prompt
                .as_ref()
                .map(|prompt| prompt.text.clone())
        );
    }
    replay
}

/// The answers the Curves view holds once nothing is solving, after
/// whatever the frames on show asked for.
fn curves_solved(replay: &mut Replay) -> Vec<Result<CurveSet, CurveRunError>> {
    let started = Instant::now();
    loop {
        replay.frame(Vec::new());
        let state = &replay.app.state.models;
        if !state.curves_solving() && !state.curve_answers().is_empty() {
            return state.curve_answers();
        }
        assert!(
            started.elapsed() < CURVES_LIMIT,
            "the curves never finished solving"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The kit added unmodified lists its sections; its family `nmos_3p3` is
/// one part, whose curves solve and which Place puts down.
#[test]
fn the_unmodified_gf180mcu_kit_lists_its_sections_places_nmos_3p3_and_draws_its_curves() {
    let mut replay = kit_added();
    let sections = replay.app.state.model.plan_model_sections("sm141064");
    for section in ["typical", "ff", "ss", "fs", "sf"] {
        assert!(
            sections
                .iter()
                .any(|listed| listed.eq_ignore_ascii_case(section)),
            "the project lists the kit's section {section}; it lists {sections:?}"
        );
    }

    press(&mut replay, "the part nmos_3p3", |control| {
        control.label.starts_with("Name: nmos_3p3,")
    });
    let answers = curves_solved(&mut replay);
    let text = painted(&mut replay);
    for refusal in [
        "No curves for this part",
        "could not be read",
        "not drawn",
        "Solving the curves.",
    ] {
        assert!(
            !text.contains(refusal),
            "the curves say {refusal:?}; the page painted:\n{text}"
        );
    }
    let shown = replay
        .app
        .state
        .models
        .curve_model_shown()
        .expect("the Curves view measured the part");
    let model: CurveModel = shown.unwrap_or_else(|why| panic!("no curves: {why}"));
    assert!(
        model.name.to_ascii_lowercase().starts_with("nmos_3p3"),
        "the curves are nmos_3p3's, not {}",
        model.name
    );
    for answer in &answers {
        let set = answer
            .as_ref()
            .unwrap_or_else(|error| panic!("the curves were refused: {error}"));
        let curves = set
            .panes
            .iter()
            .flat_map(|pane| &pane.curves)
            .collect::<Vec<_>>();
        assert!(!curves.is_empty(), "{:?} drew no curve", set.fixture);
        for curve in curves {
            let data = curve
                .outcome
                .as_ref()
                .unwrap_or_else(|message| panic!("a curve failed: {message}"));
            assert!(
                data.x.len() > 2 && data.x.len() == data.y.len(),
                "a curve has its points"
            );
            assert!(
                data.y.iter().all(|value| value.is_finite()),
                "every point is a number"
            );
        }
    }

    press(&mut replay, "Place", |control| {
        control.role == Role::Button && control.label == "Place"
    });
    let armed = replay
        .app
        .state
        .model
        .schematic
        .session
        .editor
        .pending_part_model
        .as_ref()
        .map(|pending| pending.model.clone());
    assert_eq!(
        armed.as_deref(),
        Some("nmos_3p3"),
        "Place puts down the family"
    );
}

/// The kit added and `nmos_3p3` chosen, its curves solved: the session,
/// the model the Curves view measured and its answers.
fn nmos_3p3_drawn() -> (Replay, CurveModel, Vec<Result<CurveSet, CurveRunError>>) {
    let mut replay = kit_added();
    press(&mut replay, "the part nmos_3p3", |control| {
        control.label.starts_with("Name: nmos_3p3,")
    });
    let answers = curves_solved(&mut replay);
    let model = replay
        .app
        .state
        .models
        .curve_model_shown()
        .expect("the Curves view measured the part")
        .unwrap_or_else(|why| panic!("no curves: {why}"));
    (replay, model, answers)
}

/// The model text `nmos_3p3`'s curves read is the text a nominal run of the
/// project reads, the part's own library first; and the transfer curve is
/// the bench the Curves view describes, written out as a deck and run the
/// way a deck the user writes is run, at every point.
#[test]
fn a_gf180mcu_parts_curves_read_what_a_run_reads_and_draw_what_the_run_draws() {
    let (replay, model, answers) = nmos_3p3_drawn();

    // The text, against what a run seals.
    let curves_read = rspice_simulation::model_curves::model_text(&model, &rspice_core::NoAbort)
        .expect("the curves' model text reads");
    let name = model.name.to_ascii_lowercase();
    let own = model.libraries[model.own].name.clone();
    let mut named = NamedModelSources::new();
    if let Some(family) = model_bin_family(&name) {
        named.insert((DefinitionKind::Model, family.to_owned()), own.clone());
    }
    named.insert((DefinitionKind::Model, name.clone()), own.clone());
    let state = &replay.app.state.model;
    let sealed = state
        .model_library_manager
        .seal_named_execution_sources_for_plan(
            &state.sim_setup.model_file_choices,
            &state.nominal_sections(),
            &PartNamedSources {
                sources: named,
                ..Default::default()
            },
        )
        .expect("the project's files seal for a run");
    let plan = sealed
        .reference_model_execution_plan()
        .expect("the nominal run's model text");
    let (own_reads, others): (Vec<_>, Vec<_>) = plan
        .bindings()
        .iter()
        .partition(|binding| binding.source_label.contains(own.as_str()));
    assert!(
        !own_reads.is_empty(),
        "the run reads {own}: {:?}",
        plan.bindings()
            .iter()
            .map(|binding| &binding.source_label)
            .collect::<Vec<_>>()
    );
    let run_reads = own_reads
        .iter()
        .chain(&others)
        .map(|binding| binding.materialized_model_cards.as_str())
        .collect::<String>();
    assert!(
        curves_read == run_reads,
        "the curves read {} bytes where a run reads {}; they part at byte {}",
        curves_read.len(),
        run_reads.len(),
        curves_read
            .bytes()
            .zip(run_reads.bytes())
            .position(|(curve, run)| curve != run)
            .unwrap_or(curves_read.len().min(run_reads.len()))
    );

    // The transfer curve, against its bench run as a deck.
    let set = answers
        .iter()
        .filter_map(|answer| answer.as_ref().ok())
        .find(|set| set.fixture == Fixture::MosTransfer)
        .expect("the first bench drawn is the transfer curve");
    let curve = set.panes[0].curves[0]
        .outcome
        .as_ref()
        .unwrap_or_else(|message| panic!("the transfer curve failed: {message}"));
    let (from, to, drain) = match set.biases.values.as_slice() {
        [
            rspice_simulation::model_curves::BiasValue::Range { from, to },
            rspice_simulation::model_curves::BiasValue::Value(drain),
        ] => (*from, *to, *drain),
        other => panic!("the transfer bench sweeps VGS at one VDS, not {other:?}"),
    };
    let temperature = set.biases.temperatures.first().copied().unwrap_or(25.0);
    let points = curve.x.len();
    let kit = kit_folder().to_string_lossy().replace('\\', "/");
    let deck = format!(
        "nmos_3p3 transfer bench, run as a deck\n\
         .options temp={temperature}\n\
         .include \"{kit}/design.ngspice\"\n\
         .lib \"{kit}/sm141064.ngspice\" typical\n\
         VG g 0 DC 0\n\
         VD d 0 DC {drain}\n\
         M1 d g 0 0 {} {}\n\
         .dc VG {from} {to} {}\n\
         .end\n",
        model.name,
        model.instance_parameters,
        (to - from) / (points - 1) as f64,
    );
    let scratch = Scratch::new("transfer.cir", &deck);
    let run = run_manual_batch_at_within(
        &deck,
        &scratch.0,
        SimulationRunLifecycle::Completed,
        CURVES_LIMIT,
    );
    let wave = |name: &str| -> Vec<f64> {
        let wave = run
            .analyses
            .iter()
            .flat_map(|analysis| &analysis.waveforms)
            .find(|wave| wave.name.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("no {name} in the run of\n{deck}"));
        wave.y.read_whole().expect("the run's samples").to_vec()
    };
    let drain_current = wave("I(VD)");
    assert_eq!(
        drain_current.len(),
        points,
        "the deck sweeps the curve's points"
    );
    let mut worst = (0.0_f64, 0);
    for (index, (curve_id, run_vd)) in curve.y.iter().zip(&drain_current).enumerate() {
        let run_id = -run_vd;
        let scale = curve_id.abs().max(run_id.abs()).max(1.0e-12);
        let error = (curve_id - run_id).abs() / scale;
        if error > worst.0 {
            worst = (error, index);
        }
    }
    let (error, index) = worst;
    assert!(
        error < 1.0e-6,
        "at VDS={drain} V and {temperature} \u{b0}C, VGS={} V, the curve's ID is {:e} A and the \
         deck's {:e} A",
        curve.x[index],
        curve.y[index],
        -drain_current[index]
    );
    assert!(
        curve.y[points - 1] > 1.0e-6,
        "nmos_3p3 conducts at VGS={} V",
        curve.x[points - 1]
    );
}
