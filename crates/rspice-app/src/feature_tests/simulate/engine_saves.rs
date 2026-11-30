//! What a plan saves is what its engine keeps, through the real store and the
//! real run path.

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

/// Outputs > Add output: `name` evaluating `expression`, saved at every
/// point.
fn add_output(e: &mut Engineer, name: &str, expression: &str) {
    super::saved_outputs::add_output(e, name, expression, true);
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
/// 20·log10(1/2) at every point. The AC keeps the same two while it solves,
/// and the run keeps of each analysis the output alone.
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

/// A 1 V source, 1 V AC, driving `in`, and resistors of 1 kΩ, 3 kΩ and 7 kΩ
/// in series to ground through `mid` and `out`: `out` is 7/11 V, which no
/// single precision float holds exactly; a 10 µs transient over them.
fn odd_divider(e: &mut Engineer) {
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
        ("r2", (400, 100), "3k", ["mid", "out"]),
        ("r3", (550, 100), "7k", ["out", "0"]),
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

/// The samples of `name` in the transient `run` holds, and its time axis.
fn transient_samples(run: &SimulationRun, name: &str) -> (Vec<f64>, Vec<f64>) {
    run.analyses
        .iter()
        .filter(|analysis| {
            analysis.analysis_type == rspice_results::analysis_type::AnalysisType::Transient
        })
        .flat_map(|analysis| &analysis.waveforms)
        .find(|wave| wave.name.eq_ignore_ascii_case(name))
        .map(|wave| (wave.y.samples(..).collect(), wave.x.samples(..).collect()))
        .unwrap_or_else(|| panic!("{name} in the transient"))
}

/// Single precision reaches the deck, and the transient keeps `out` as the
/// single-precision float nearest 7/11 V at every point, on the double run's
/// own time axis; the saved and reopened project reads the same samples, and
/// so does a rawfile of the run.
#[test]
fn single_precision_keeps_each_value_rounded_and_reads_back_reopened_and_exported() {
    use rspice_simulation_contract::output_policy::SavedPrecision;

    let mut engineer = Engineer::new_project("single");
    let e = &mut engineer;
    odd_divider(e);
    let double = e.run();
    save_policy(e, |policy| policy.precision = SavedPrecision::Single);
    let single = e.run();
    let deck = executed_deck(e, &single);
    assert!(
        deck.lines()
            .any(|line| line == ".OPTIONS SAVEPRECISION=SINGLE"),
        "the deck keeps single precision:\n{deck}"
    );

    let seven_elevenths = 7.0 / 11.0;
    let (doubled, double_time) = transient_samples(&double, "V(out)");
    assert!(
        doubled
            .iter()
            .all(|value| (value - seven_elevenths).abs() < 1e-12)
    );
    let (kept, single_time) = transient_samples(&single, "V(out)");
    assert_eq!(kept.len(), doubled.len());
    for value in &kept {
        assert_eq!(*value, f64::from(seven_elevenths as f32), "out is rounded");
    }
    let bits = |values: Vec<f64>| {
        values
            .iter()
            .map(|value| value.to_bits())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        bits(single_time.clone()),
        bits(double_time),
        "the time axis stays double"
    );

    let reopened = e.reopened();
    let run = reopened
        .state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .find(|run| run.run_id == single.run_id)
        .expect("the single-precision run reopens");
    assert_eq!(transient_samples(run, "V(out)").0, kept, "the reopened run");

    let analysis = single
        .analyses
        .iter()
        .find(|analysis| {
            analysis.analysis_type == rspice_results::analysis_type::AnalysisType::Transient
        })
        .expect("a transient");
    let waveforms = analysis.waveforms.iter().collect::<Vec<_>>();
    let raw = rspice_formats::spice_raw::result::encode_result_raw(
        analysis,
        &waveforms,
        &|_| false,
        rspice_core::io::RawFormat::Binary,
        rspice_results::result_import::waveforms::WaveformImportLimits {
            min_rows: 1,
            max_rows: usize::MAX,
            max_columns: usize::MAX,
            max_values: usize::MAX,
            max_signal_name_bytes: usize::MAX,
        },
    )
    .expect("the run writes a rawfile");
    let read = rspice_formats::spice_raw::decode_spice_raw(&raw.bytes, Default::default())
        .expect("the rawfile reads");
    let out = read
        .signals
        .iter()
        .find(|signal| signal.name.eq_ignore_ascii_case("V(out)"))
        .expect("out in the rawfile");
    assert_eq!(out.real, kept, "the rawfile");
    assert_eq!(
        bits(read.coordinate.clone()),
        bits(single_time),
        "its time axis"
    );
}

/// Single precision reaches the AC too: `out`'s magnitude and its complex
/// real part are the single-precision float nearest 7/11 V at every
/// frequency, on the double run's own frequency axis, and the reopened
/// project and a rawfile of the AC read the same values.
#[test]
fn single_precision_keeps_an_acs_values_rounded_reopened_and_exported() {
    use rspice_results::analysis_type::AnalysisType;
    use rspice_simulation_contract::output_policy::SavedPrecision;

    let mut engineer = Engineer::new_project("single ac");
    let e = &mut engineer;
    odd_divider(e);
    add_ac(e);
    let double = e.run();
    save_policy(e, |policy| policy.precision = SavedPrecision::Single);
    let single = e.run();
    let ac = |run: &SimulationRun| {
        run.analyses
            .iter()
            .find(|analysis| analysis.analysis_type == AnalysisType::Ac)
            .expect("an AC")
            .clone()
    };
    let magnitude = |run: &SimulationRun| {
        let analysis = ac(run);
        let wave = analysis
            .waveforms
            .iter()
            .find(|wave| wave.name.eq_ignore_ascii_case("|V(out)|"))
            .expect("out's magnitude")
            .clone();
        let parts = wave.complex.clone().expect("out's complex parts");
        (
            wave.y.samples(..).collect::<Vec<f64>>(),
            parts.real.samples(..).collect::<Vec<f64>>(),
            wave.x.samples(..).collect::<Vec<f64>>(),
        )
    };
    let seven_elevenths = 7.0 / 11.0;
    let (solved, _, double_axis) = magnitude(&double);
    assert!(
        solved
            .iter()
            .all(|value| (value - seven_elevenths).abs() < 1e-12)
    );
    let (kept, real, axis) = magnitude(&single);
    assert_eq!(kept.len(), solved.len());
    for value in kept.iter().chain(&real) {
        assert_eq!(*value, f64::from(seven_elevenths as f32), "out is rounded");
    }
    let bits = |values: &[f64]| {
        values
            .iter()
            .map(|value| value.to_bits())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        bits(&axis),
        bits(&double_axis),
        "the frequency axis stays double"
    );

    let reopened = e.reopened();
    let run = reopened
        .state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .find(|run| run.run_id == single.run_id)
        .expect("the single-precision run reopens");
    assert_eq!(magnitude(run).0, kept, "the reopened run");

    let analysis = ac(&single);
    let waveforms = analysis.waveforms.iter().collect::<Vec<_>>();
    let raw = rspice_formats::spice_raw::result::encode_result_raw(
        &analysis,
        &waveforms,
        &|_| false,
        rspice_core::io::RawFormat::Binary,
        rspice_results::result_import::waveforms::WaveformImportLimits {
            min_rows: 1,
            max_rows: usize::MAX,
            max_columns: usize::MAX,
            max_values: usize::MAX,
            max_signal_name_bytes: usize::MAX,
        },
    )
    .expect("the AC writes a rawfile");
    let read = rspice_formats::spice_raw::decode_spice_raw(&raw.bytes, Default::default())
        .expect("the rawfile reads");
    let out = read
        .signals
        .iter()
        .find(|signal| signal.name.eq_ignore_ascii_case("V(out)"))
        .expect("out in the rawfile");
    assert_eq!(out.real, real, "the rawfile's real part");
    assert_eq!(bits(&read.coordinate), bits(&axis), "its frequency axis");
}

/// The plan's save choices, as the plan holds them.
fn policy(e: &Engineer) -> SimulationSavePolicy {
    e.replay.app.state.model.sim_setup.save_policy
}

/// One step of Undo leaves the plan's save choices as `before`.
fn undo_restores(e: &mut Engineer, before: SimulationSavePolicy, what: &str) {
    assert!(
        matches!(
            e.replay.app.state.model.undo_simulation_setup(),
            Some(Ok(_))
        ),
        "{what} is a step of Undo"
    );
    assert_eq!(policy(e), before, "one step of Undo takes {what} back");
}

/// Each row of the Save menu on the Outputs page sets its choice in the
/// plan, and one step of Undo takes it back: the levels, the currents,
/// power, device quantities and single precision. The count of levels below
/// the top is typed into its field. Under "Selected only" the rows that
/// shape "Save all" are greyed and take no press, and single precision still
/// applies.
#[test]
fn each_save_menu_row_sets_the_plans_choice_and_one_undo_takes_it_back() {
    use egui::accesskit::Role;
    use rspice_simulation_contract::output_policy::SavedPrecision;

    let mut engineer = Engineer::new_project("menu");
    let e = &mut engineer;
    divider(e);
    e.setup_page("Outputs");
    /// A row's label and role, and the choice pressing it makes.
    type MenuPress = (&'static str, Role, fn(&mut SimulationSavePolicy));

    let rows: [MenuPress; 7] = [
        ("Top level only", Role::MenuItemRadio, |policy| {
            policy.levels = Some(0);
        }),
        ("Levels below the top", Role::MenuItemRadio, |policy| {
            policy.levels = Some(1);
        }),
        ("Source currents only", Role::MenuItemRadio, |policy| {
            policy.currents = SavedCurrents::Sources;
        }),
        ("Every terminal current", Role::MenuItemRadio, |policy| {
            policy.currents = SavedCurrents::AllTerminals;
        }),
        ("Device power", Role::MenuItemCheckBox, |policy| {
            policy.power = true;
        }),
        (
            "Device operating-point quantities",
            Role::MenuItemCheckBox,
            |policy| policy.device_quantities = true,
        ),
        (
            "Keep waveforms in single precision",
            Role::MenuItemCheckBox,
            |policy| policy.precision = SavedPrecision::Single,
        ),
    ];
    for (row, role, set) in rows {
        let before = policy(e);
        let mut expected = before;
        set(&mut expected);
        e.open_save_menu();
        e.press(row, role);
        assert_eq!(policy(e), expected, "{row} sets its choice");
        e.escape();
        undo_restores(e, before, row);
    }

    // The count typed, then Every level over it.
    let before = policy(e);
    e.open_save_menu();
    e.press("Number of levels below the top", Role::TextInput);
    // The click selects the count shown, so the digit typed replaces it.
    e.type_text("3");
    e.key(egui::Key::Enter, egui::Modifiers::NONE);
    assert_eq!(policy(e).levels, Some(3), "the typed count is kept");
    e.escape();
    undo_restores(e, before, "the typed count");
    e.open_save_menu();
    e.press("Number of levels below the top", Role::TextInput);
    e.type_text("3");
    e.key(egui::Key::Enter, egui::Modifiers::NONE);
    let three = policy(e);
    e.press("Every level", Role::MenuItemRadio);
    assert_eq!(policy(e).levels, None, "every level");
    e.escape();
    undo_restores(e, three, "Every level");

    // Selected only greys the rows that shape "Save all".
    save_policy(e, |policy| {
        policy.output_selection_mode = OutputSelectionMode::ExplicitOnly;
    });
    let before = policy(e);
    e.open_save_menu();
    e.press("Top level only", Role::MenuItemRadio);
    e.press("Device power", Role::MenuItemCheckBox);
    assert_eq!(policy(e), before, "a greyed row takes no press");
    e.press("Keep waveforms in single precision", Role::MenuItemCheckBox);
    assert_eq!(policy(e).precision, SavedPrecision::Single);
    e.escape();
    undo_restores(e, before, "single precision under Selected only");
}

/// Top level only, chosen from the Save menu, keeps the top level's signals
/// and none inside a subcircuit: a 1 V source across one instance of a
/// two-resistor ladder, whose own nets and 0 V source the default run keeps
/// and the narrowed run does not. The menu's button says a choice under
/// "Save all" is changed, and its hover names it; with every choice changed
/// the label is the same and the hover names each.
#[test]
fn top_level_only_from_the_save_menu_keeps_no_signal_inside_a_subcircuit() {
    use egui::accesskit::Role;
    use rspice_app_simulate::workbench::surfaces::simulate::page_outputs::{
        save_hover, save_label,
    };
    use rspice_results::analysis_type::AnalysisType;

    let mut engineer = Engineer::new_project("levels");
    let e = &mut engineer;
    e.schematic_cell("ladder");
    super::saved_outputs::ladder(e, 2);
    e.pins("a", "Input", &[(100, 400)]);
    e.pins("b", "Output", &[(250, 400)]);
    e.symbol_from_schematic("ladder");
    e.top_sheet();
    let pins = e.place(
        "voltage source",
        "Voltage Source",
        (100, 100),
        &[("Instance", "vin"), ("DC voltage, V", "1")],
    );
    e.connect(&pins, &["in", "0"]);
    let pins = e.place("ladder", "ladder", (500, 100), &[("Instance", "x1")]);
    for (port, at) in &pins {
        if port.eq_ignore_ascii_case("a") {
            e.label(*at, "in");
        } else {
            e.ground(*at);
        }
    }
    e.transient("1u", "2u");

    let every = e.run();
    let names = held(&every, AnalysisType::Transient);
    for name in ["v(in)", "i(vin)", "v(x1.n1)", "i(x1.vm)"] {
        assert!(names.iter().any(|held| held == name), "{name} in {names:?}");
    }

    e.setup_page("Outputs");
    e.open_save_menu();
    e.press("Top level only", Role::MenuItemRadio);
    e.escape();
    assert_eq!(policy(e).levels, Some(0));
    let label = save_label(&policy(e));
    assert_eq!(label, "Save: all signals, custom");
    assert_eq!(
        save_hover(&policy(e)),
        "Keeps node voltages at the top level only, with source and two-terminal currents."
    );
    assert!(
        e.step(Vec::new())
            .iter()
            .any(|control| control.role == Role::Button && control.label == label),
        "the button says a choice is changed"
    );
    let everything = SimulationSavePolicy {
        levels: Some(12),
        currents: SavedCurrents::AllTerminals,
        power: true,
        device_quantities: true,
        ..policy(e)
    };
    assert_eq!(save_label(&everything), label, "the label keeps its width");
    assert_eq!(
        save_hover(&everything),
        "Keeps node voltages down to 12 levels below the top, with every terminal current, \
         each device's power and each device's operating-point quantities."
    );
    let power = SimulationSavePolicy {
        power: true,
        ..SimulationSavePolicy::default()
    };
    assert_eq!(
        save_hover(&power),
        "Keeps node voltages at every level, with source and two-terminal currents and each \
         device's power."
    );

    let top = e.run();
    let names = held(&top, AnalysisType::Transient);
    for name in ["v(in)", "i(vin)"] {
        assert!(names.iter().any(|held| held == name), "{name} in {names:?}");
    }
    assert!(
        names.iter().all(|held| !held.contains("x1.")),
        "nothing inside x1: {names:?}"
    );
}
