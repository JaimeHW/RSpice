//! What a plan saves is what its engine keeps, through the real store and the
//! real run path.

use rspice_app_state::state::SimulationRun;
use rspice_simulation_contract::output_policy::{
    OutputSelectionMode, SavedCurrents, SimulationSavePolicy,
};

use crate::feature_tests::engineer::Engineer;

/// `20·log10(1/2)`.
const HALF_IN_DB: f64 = -6.020_599_913_279_624;

/// `vin`, 1 V with a 1 V AC magnitude, driving `in` on the top sheet.
fn steady_source(e: &mut Engineer) {
    let pins = e.place(
        "voltage source",
        "Voltage Source",
        (100, 100),
        &[
            ("Name", "vin"),
            ("DC voltage, V", "1"),
            ("AC magnitude, V", "1"),
        ],
    );
    e.connect(&pins, &["in", "0"]);
}

/// `vin`, a 1 V sine at 300 kHz, driving `in` on the top sheet: three
/// periods over a 10 µs transient, so each node's value changes at every
/// point as a working design's do.
fn sine_source(e: &mut Engineer) {
    let pins = e.place(
        "sine",
        "Sinusoidal Voltage Source",
        (100, 100),
        &[
            ("Name", "vin"),
            ("DC offset (VO), V", "0"),
            ("Amplitude (VA), V", "1"),
            ("Frequency (FREQ), Hz", "300k"),
        ],
    );
    e.connect(&pins, &["in", "0"]);
}

/// A 1 V source with a 1 V AC magnitude driving `in`, and three resistors in
/// series to ground, `in` to `mid` to `out`, 1 kΩ, 1 kΩ and 2 kΩ, so `out`
/// is half of `in`; a 10 µs transient over them.
fn divider(e: &mut Engineer) {
    divider_from(e, steady_source);
}

/// The divider, `source` driving it.
fn divider_from(e: &mut Engineer, source: fn(&mut Engineer)) {
    e.top_sheet();
    source(e);
    for (instance, at, value, nets) in [
        ("r1", (250, 100), "1k", ["in", "mid"]),
        ("r2", (400, 100), "1k", ["mid", "out"]),
        ("r3", (550, 100), "2k", ["out", "0"]),
    ] {
        let pins = e.place(
            "resistor",
            "Resistor",
            at,
            &[("Name", instance), ("Resistance, \u{3a9}", value)],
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

/// A 1 V source driving `in`, and a two-rung ladder drawn as its own cell,
/// placed as `x1` from `in` to ground; a 2 µs transient over them.
fn ladder_block(e: &mut Engineer) {
    ladder_block_from(e, steady_source);
}

/// The ladder drawn as a block, `source` driving it.
fn ladder_block_from(e: &mut Engineer, source: fn(&mut Engineer)) {
    e.schematic_cell("ladder");
    super::saved_outputs::ladder(e, 2);
    e.pins("a", "Input", &[(100, 400)]);
    e.pins("b", "Output", &[(250, 400)]);
    e.symbol_from_schematic("ladder");
    e.top_sheet();
    source(e);
    let pins = e.place("ladder", "ladder", (500, 100), &[("Name", "x1")]);
    for (port, at) in &pins {
        if port.eq_ignore_ascii_case("a") {
            e.label(*at, "in");
        } else {
            e.ground(*at);
        }
    }
    e.transient("1u", "2u");
}

/// Right-clicking a drawn block's instance offers its save rows, each the
/// plan's rule for that block. Under the default Save all, which keeps every
/// level, only Skip when saving is offered; once the save depth stops above
/// the block, Save every level inside is offered too. A press sets the rule
/// as one step of the setup's history, and one Undo takes it back. A
/// source's menu has neither row. The instance's menu is taller than the
/// surface egui first lays it out in, so the rows below the fold are
/// scrolled to, as a reader does.
#[test]
fn a_blocks_menu_keeps_it_at_every_level_and_one_undo_takes_it_back() {
    use egui::accesskit::Role;
    use rspice_simulation_contract::save_blocks::{SaveBlockKeep, SaveBlockRule, SaveBlockTarget};

    let mut engineer = Engineer::new_project("block menu");
    let e = &mut engineer;
    ladder_block(e);
    e.top_sheet();
    let rules = |e: &Engineer| -> Vec<SaveBlockRule> {
        let model = &e.replay.app.state.model;
        let plan = model.sim_setup.stable_analysis_plan().expect("a plan").id();
        model
            .workspace
            .content
            .plan_data(plan)
            .map(|payload| payload.save_blocks.clone())
            .unwrap_or_default()
    };
    let centre = |e: &Engineer, name: &str| {
        let part = e
            .replay
            .app
            .state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.name.eq_ignore_ascii_case(name))
            .cloned()
            .expect("the part is on the sheet");
        let pins = e.pins_of(&part);
        let [(_, first), (_, second), ..] = pins.as_slice() else {
            panic!("{name} has two pins: {pins:?}");
        };
        rspice_app_state::state::Point::new((first.x + second.x) / 2, (first.y + second.y) / 2)
    };
    let menu = |e: &mut Engineer, at| {
        e.tap(at);
        let pos = e.screen(at);
        let secondary = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Secondary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        e.step(vec![egui::Event::PointerMoved(pos), secondary(true)]);
        e.step(vec![secondary(false)]);
        e.step(Vec::new()).to_vec()
    };
    let row = |shown: &[crate::feature_tests::replay::Control], label: &str| {
        shown
            .iter()
            .find(|control| control.label == label)
            .map(|control| control.role)
    };

    let x1 = centre(e, "x1");
    let shown = menu(e, x1);
    assert!(
        row(&shown, "Skip when saving").is_some(),
        "a drawn block's menu offers to skip it"
    );
    assert_eq!(
        row(&shown, "Save every level inside"),
        None,
        "Save all keeps every level already, so the row would change nothing"
    );
    e.escape();

    save_policy(e, |policy| policy.levels = Some(0));
    let shown = menu(e, x1);
    assert!(
        row(&shown, "Save every level inside").is_some()
            && row(&shown, "Skip when saving").is_some(),
        "with only the top level saved, the block's menu offers both rows"
    );
    let over_the_menu = shown
        .iter()
        .find(|control| control.role == Role::Menu)
        .expect("the menu is open")
        .center;
    e.step(vec![
        egui::Event::PointerMoved(over_the_menu),
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -1000.0),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        },
    ]);
    e.press("Save every level inside", Role::MenuItemCheckBox);
    let held = rules(e);
    assert_eq!(held.len(), 1, "{held:?}");
    assert_eq!(held[0].keep, SaveBlockKeep::EveryLevel);
    let SaveBlockTarget::Instance(path) = &held[0].target else {
        panic!("an instance rule: {held:?}");
    };
    assert!(path.to_string().eq_ignore_ascii_case("/x1"), "{path}");
    assert!(
        matches!(
            e.replay.app.state.model.undo_simulation_setup(),
            Some(Ok(_))
        ),
        "the rule is a step of Undo"
    );
    assert!(rules(e).is_empty(), "one step of Undo takes the rule back");

    let vin = centre(e, "vin");
    let shown = menu(e, vin);
    assert_eq!(
        row(&shown, "Save every level inside"),
        None,
        "a source has no block"
    );
    e.escape();
}

/// The bytes the Save panel says a run of the open test keeps, then the
/// bytes of the store files a run of it writes, what the per-run limit
/// counts.
fn estimated_and_kept(e: &mut Engineer) -> (u64, u64) {
    use rspice_app_simulate::workbench::surfaces::simulate::page_outputs::save_estimate;

    let estimated = {
        let app = &e.replay.app;
        save_estimate(&app.state.model, &app.simulation_controller)
            .expect("the test and its design resolve")
            .bytes
    };
    let run = e.run();
    let segments: std::collections::BTreeSet<String> = run
        .analyses
        .iter()
        .flat_map(|analysis| &analysis.waveforms)
        .flat_map(|wave| [&wave.x, &wave.y])
        .filter_map(|values| values.stored_window().map(|(source, _)| source.store()))
        .collect();
    assert!(!segments.is_empty(), "the run keeps its samples in a store");
    let kept = segments
        .iter()
        .map(|segment| {
            std::fs::metadata(segment)
                .unwrap_or_else(|error| panic!("{segment}: {error}"))
                .len()
        })
        .sum();
    (estimated, kept)
}

/// The Save panel's size strip, as a reader of the screen hears it, the
/// panel opened from the Outputs page and closed again.
fn size_strip(e: &mut Engineer) -> String {
    e.setup_page("Outputs");
    e.open_save_menu();
    // A label's text is its node's value.
    let strip = e
        .step(Vec::new())
        .iter()
        .find(|control| control.value.starts_with("Each run keeps"))
        .map(|control| control.value.clone())
        .expect("the Save panel opens on its size strip");
    e.escape();
    strip
}

/// Before the test has run, the Save panel's size is the most a run writes,
/// and it says "up to" it; once the test has run on the design, the size is
/// weighed by what that run's store holds and is about what the next run
/// writes. On a divider whose values never change, which the store packs
/// to a fraction of their full width.
#[test]
fn the_save_panels_size_is_an_upper_bound_until_a_run_measures_it() {
    use rspice_app_simulate::workbench::surfaces::simulate::page_outputs::{
        SizeBasis, save_estimate,
    };

    let basis = |e: &Engineer| {
        let app = &e.replay.app;
        save_estimate(&app.state.model, &app.simulation_controller)
            .expect("the test and its design resolve")
            .basis
    };
    let mut e = Engineer::new_project("measured");
    divider_from(&mut e, steady_source);
    assert_eq!(basis(&e), SizeBasis::UpperBound, "no run has measured it");
    let strip = size_strip(&mut e);
    assert!(strip.contains(" signals, up to "), "{strip}");
    let (bound, kept) = estimated_and_kept(&mut e);
    assert!(
        bound >= kept,
        "up to {bound} bytes holds the {kept} a run wrote"
    );

    assert_eq!(basis(&e), SizeBasis::Measured, "the run measured it");
    let strip = size_strip(&mut e);
    assert!(strip.contains(" signals, about "), "{strip}");
    let (measured, kept) = estimated_and_kept(&mut e);
    let ratio = measured as f64 / kept as f64;
    assert!(
        (0.8..=1.25).contains(&ratio),
        "about {measured} bytes against the {kept} the next run wrote"
    );
}

/// What the Save panel says a run keeps against what a run keeps: within a
/// factor of two, on a flat divider and on a ladder drawn as a block, each
/// driven by a sine and each saving everything and saving its top level
/// only.
#[test]
fn the_save_panels_size_is_within_a_factor_of_two_of_what_a_run_keeps() {
    let mut flat = Engineer::new_project("flat");
    divider_from(&mut flat, sine_source);
    let mut nested = Engineer::new_project("nested");
    ladder_block_from(&mut nested, sine_source);
    let mut missed = Vec::new();
    for (design, e) in [
        ("the divider", &mut flat),
        ("the ladder block", &mut nested),
    ] {
        for levels in [None, Some(0)] {
            save_policy(e, |policy| policy.levels = levels);
            let (estimated, kept) = estimated_and_kept(e);
            let ratio = estimated as f64 / kept as f64;
            if !(0.5..=2.0).contains(&ratio) {
                missed.push(format!(
                    "{design} at levels {levels:?}: the panel says {estimated} bytes, a run wrote {kept}"
                ));
            }
        }
    }
    assert!(missed.is_empty(), "{missed:#?}");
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
            ("Name", "vin"),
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
            &[("Name", instance), ("Resistance, \u{3a9}", value)],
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

/// Each choice of the Save panel on the Outputs page sets its choice in the
/// plan, and one step of Undo takes it back: the levels, the currents,
/// power, operating points, digital events, single precision and the points
/// kept. The count of levels below the top is typed into its field. Under
/// "Selected only" the rows that shape "All signals" are greyed and take no
/// press, and single precision still applies.
#[test]
fn each_save_panel_choice_sets_the_plans_choice_and_one_undo_takes_it_back() {
    use egui::accesskit::Role;
    use rspice_simulation_contract::output_policy::{KeptPoints, SavedPrecision};

    let mut engineer = Engineer::new_project("menu");
    let e = &mut engineer;
    divider(e);
    e.setup_page("Outputs");
    /// A row's label and role, and the choice pressing it makes.
    type MenuPress = (&'static str, Role, fn(&mut SimulationSavePolicy));

    let rows: [MenuPress; 9] = [
        ("Top level only", Role::RadioButton, |policy| {
            policy.levels = Some(0);
        }),
        ("Levels below the top", Role::RadioButton, |policy| {
            policy.levels = Some(1);
        }),
        ("Sources only", Role::RadioButton, |policy| {
            policy.currents = SavedCurrents::Sources;
        }),
        ("Every terminal", Role::RadioButton, |policy| {
            policy.currents = SavedCurrents::AllTerminals;
        }),
        ("Device power", Role::CheckBox, |policy| {
            policy.power = true;
        }),
        ("Operating points", Role::CheckBox, |policy| {
            policy.device_quantities = true;
        }),
        ("Digital events", Role::CheckBox, |policy| {
            policy.digital_events = false;
        }),
        ("Single", Role::RadioButton, |policy| {
            policy.precision = SavedPrecision::Single;
        }),
        ("Within a tolerance", Role::RadioButton, |policy| {
            policy.kept_points = KeptPoints::WithinTolerance;
        }),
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

    // The count, greyed until "Levels below the top" is chosen, typed;
    // then Every level over it.
    e.open_save_menu();
    e.press("Levels below the top", Role::RadioButton);
    let before = policy(e);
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
    e.press("Every level", Role::RadioButton);
    assert_eq!(policy(e).levels, None, "every level");
    e.escape();
    undo_restores(e, three, "Every level");

    // Selected only greys the rows that shape "Save all".
    save_policy(e, |policy| {
        policy.output_selection_mode = OutputSelectionMode::ExplicitOnly;
    });
    let before = policy(e);
    e.open_save_menu();
    e.press("Top level only", Role::RadioButton);
    e.press("Device power", Role::CheckBox);
    assert_eq!(policy(e), before, "a greyed row takes no press");
    e.press("Single", Role::RadioButton);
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
        OverLimit, save_hover, save_label,
    };
    use rspice_results::analysis_type::AnalysisType;

    let mut engineer = Engineer::new_project("levels");
    let e = &mut engineer;
    ladder_block(e);

    let every = e.run();
    let names = held(&every, AnalysisType::Transient);
    for name in ["v(in)", "i(vin)", "v(x1.n1)", "i(x1.vm)"] {
        assert!(names.iter().any(|held| held == name), "{name} in {names:?}");
    }

    e.setup_page("Outputs");
    e.open_save_menu();
    e.press("Top level only", Role::RadioButton);
    e.escape();
    assert_eq!(policy(e).levels, Some(0));
    let label = save_label(&policy(e), &[], OverLimit::No);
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
    assert_eq!(
        save_label(&everything, &[], OverLimit::No),
        label,
        "the label keeps its width"
    );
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
