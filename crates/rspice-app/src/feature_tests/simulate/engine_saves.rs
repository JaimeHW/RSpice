//! What a plan saves is what its engine keeps, through the real store and the
//! real run path.

use egui::accesskit::Role;
use rspice_app_state::state::SimulationRun;
use rspice_simulation_contract::output_policy::{
    OutputSelectionMode, SavedCurrents, SimulationSavePolicy,
};

use crate::feature_tests::engineer::Engineer;

/// `20·log10(1/2)`.
const HALF_IN_DB: f64 = -6.020_599_913_279_624;

/// A 1 V source with a 1 V AC magnitude driving `in`, and three resistors in
/// series to ground, `in` to `mid` to `out`, 1 kΩ, 1 kΩ and 2 kΩ, so `out`
/// is half of `in`; a 10 µs transient over them.
fn divider(e: &mut Engineer) {
    e.top_sheet();
    let pins = e.place(
        "voltage source",
        "Voltage Source",
        (100, 100),
        &[
            ("Instance", "vin"),
            ("DC voltage, V", "1"),
            ("AC magnitude, V", "1"),
        ],
    );
    e.connect(&pins, &["in", "0"]);
    for (instance, at, value, nets) in [
        ("r1", (250, 100), "1k", ["in", "mid"]),
        ("r2", (400, 100), "1k", ["mid", "out"]),
        ("r3", (550, 100), "2k", ["out", "0"]),
    ] {
        let pins = e.place(
            "resistor",
            "Resistor",
            at,
            &[("Instance", instance), ("Resistance, \u{3a9}", value)],
        );
        e.connect(&pins, &nets);
    }
    e.transient("1u", "10u");
}

/// Outputs > Add output…: `name` evaluating `expression`, saved at every
/// point.
fn add_output(e: &mut Engineer, name: &str, expression: &str) {
    e.setup_page("Outputs");
    e.press("Add output\u{2026}", Role::Button);
    e.press("Name", Role::TextInput);
    e.type_text(name);
    e.press("Source or expression", Role::MultilineTextInput);
    e.type_text(expression);
    e.press("Add output", Role::Button);
}

/// An enabled AC analysis, its defaults, added to the plan.
fn add_ac(e: &mut Engineer) {
    use rspice_app_state::product::AnalysisInstanceId;
    use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisKind};

    let plan = e
        .replay
        .app
        .state
        .model
        .sim_setup
        .stable_analysis_plan_mut()
        .expect("a new project owns a stable plan");
    let position = plan.instances().len();
    plan.insert_draft_with_id(
        AnalysisInstanceId::new(),
        AnalysisDraft::for_kind(AnalysisKind::Ac),
        true,
        position,
    )
    .expect("an AC analysis has no prerequisites");
}

/// The plan's save choices changed by `change` and committed to the plan.
pub(super) fn save_policy(e: &mut Engineer, change: impl FnOnce(&mut SimulationSavePolicy)) {
    let setup = &mut e.replay.app.state.model.sim_setup;
    change(&mut setup.save_policy);
    setup
        .commit_active_plan_configuration_change("Save")
        .expect("the plan takes its save choices");
}

/// The deck the first task of `run` handed the engine.
pub(super) fn executed_deck(e: &Engineer, run: &SimulationRun) -> String {
    e.replay
        .app
        .state
        .model
        .simulation
        .retained
        .executed_decks
        .get(run.id)
        .and_then(|deck| deck.point(0))
        .map(|point| point.deck.to_string())
        .expect("the run keeps its deck")
}

/// The names of the waveforms the run's analysis of `kind` holds, in lower
/// case and sorted.
pub(super) fn held(
    run: &SimulationRun,
    kind: rspice_results::analysis_type::AnalysisType,
) -> Vec<String> {
    let mut names = run
        .analyses
        .iter()
        .filter(|analysis| analysis.analysis_type == kind)
        .flat_map(|analysis| &analysis.waveforms)
        .map(|wave| wave.name.to_ascii_lowercase())
        .collect::<Vec<_>>();
    names.sort();
    names.dedup();
    names
}

/// Selected only, with one expression output and nothing else: the deck asks
/// the engine to keep the two voltages the expression reads, so the transient
/// stores those two and not `mid`, and the expression still evaluates to
/// 20·log10(1/2) at every point. The AC analysis stores every signal whatever
/// the deck says, and the run keeps of it the output alone, as it keeps of
/// the transient.
#[test]
fn selected_only_keeps_what_its_outputs_read_and_an_expression_still_evaluates() {
    use rspice_results::analysis_type::AnalysisType;

    let mut engineer = Engineer::new_project("kept");
    let e = &mut engineer;
    divider(e);
    add_ac(e);
    add_output(e, "gain", "db(V(out)/V(in))");
    save_policy(e, |policy| {
        policy.output_selection_mode = OutputSelectionMode::ExplicitOnly;
    });

    let run = e.run();
    let deck = executed_deck(e, &run);
    assert!(
        deck.lines().any(|line| line == ".SAVE V(out) V(in)"),
        "the deck's save list is what the output reads:\n{deck}"
    );
    for kind in [AnalysisType::Transient, AnalysisType::Ac] {
        assert_eq!(
            held(&run, kind),
            ["gain"],
            "{kind:?} keeps the output alone"
        );
        let wave = run
            .analyses
            .iter()
            .filter(|analysis| analysis.analysis_type == kind)
            .flat_map(|analysis| &analysis.waveforms)
            .find(|wave| wave.name == "gain")
            .expect("the output");
        let values = wave.y.samples(..).collect::<Vec<f64>>();
        assert!(
            values.len() > 2,
            "{kind:?} gain holds {} points",
            values.len()
        );
        for value in values {
            assert!(
                (value - HALF_IN_DB).abs() < 1e-6,
                "{kind:?} gain reads {value} dB, not {HALF_IN_DB}"
            );
        }
    }
}

/// The plan's default saves everything and writes no save list into the
/// deck: the engine keeps every node voltage, `mid` among them.
#[test]
fn saving_everything_writes_no_save_list() {
    use rspice_results::analysis_type::AnalysisType;

    let mut engineer = Engineer::new_project("everything");
    let e = &mut engineer;
    divider(e);
    add_output(e, "gain", "db(V(out)/V(in))");
    assert_eq!(
        e.replay.app.state.model.sim_setup.save_policy,
        SimulationSavePolicy::default()
    );

    let run = e.run();
    let deck = executed_deck(e, &run);
    assert!(
        !deck.to_ascii_uppercase().contains(".SAVE"),
        "no save list:\n{deck}"
    );
    let names = held(&run, AnalysisType::Transient);
    for name in ["gain", "v(in)", "v(mid)", "v(out)", "i(vin)"] {
        assert!(names.iter().any(|held| held == name), "{name} in {names:?}");
    }
}

/// Sources-only currents and power reach the deck's save list and change what
/// the transient stores: sources only keeps the source's current and no
/// resistor's, and power adds each device's.
#[test]
fn a_narrowing_choice_reaches_the_deck_and_changes_what_is_stored() {
    use rspice_results::analysis_type::AnalysisType;

    let mut engineer = Engineer::new_project("narrowed");
    let e = &mut engineer;
    divider(e);
    let every = e.run();
    let names = held(&every, AnalysisType::Transient);
    for name in ["v(mid)", "i(vin)", "i(r1)"] {
        assert!(names.iter().any(|held| held == name), "{name} in {names:?}");
    }

    save_policy(e, |policy| policy.currents = SavedCurrents::Sources);
    let sources = e.run();
    let deck = executed_deck(e, &sources);
    assert!(
        deck.lines()
            .any(|line| line.starts_with(".SAVE V(**) I(v*) I(i*)")),
        "the deck's save list keeps the sources' currents:\n{deck}"
    );
    let names = held(&sources, AnalysisType::Transient);
    assert!(
        names.iter().any(|held| held == "v(mid)") && names.iter().any(|held| held == "i(vin)"),
        "{names:?}"
    );
    assert!(!names.iter().any(|held| held == "i(r1)"), "{names:?}");

    save_policy(e, |policy| {
        policy.currents = SavedCurrents::Selected;
        policy.power = true;
    });
    let power = e.run();
    let deck = executed_deck(e, &power);
    assert!(
        deck.lines().any(|line| line == ".SAVE ALL P(**)"),
        "the deck's save list adds each device's power:\n{deck}"
    );
    let names = held(&power, AnalysisType::Transient);
    for name in ["p(r1)", "p(r3)", "v(mid)"] {
        assert!(names.iter().any(|held| held == name), "{name} in {names:?}");
    }
}
