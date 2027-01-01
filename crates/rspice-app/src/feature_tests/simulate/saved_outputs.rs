//! What a plan's outputs keep when the plan runs, through the real store and
//! the real run path.

use egui::accesskit::Role;
use egui::{Key, Modifiers};
use rspice_app_state::state::{Point, SavedOutputMaterializationStatus, SimulationRun};

use crate::feature_tests::engineer::Engineer;

/// `20·log10(1/2)`: the gain of two equal resistors in series.
const HALF_IN_DB: f64 = -6.020_599_913_279_624;

/// An expression output runs saved and unsaved, saved being a new output's
/// default, and keeps what Results plots: `db(V(out)/V(in))` across
/// a 1 kΩ/1 kΩ divider is 20·log10(1/2) at every point. An output not saved
/// is evaluated from the run when Results asks for it.
#[test]
fn an_expression_output_runs_saved_and_on_demand() {
    let mut engineer = Engineer::new_project("gain");
    let e = &mut engineer;
    divider(e);
    add_expression(e, "gain_every", "db(V(out)/V(in))", true);
    add_expression(e, "gain_demand", "db(V(out)/V(in))", false);

    let run = e.run();
    assert_half(&run, "gain_every");

    let (analysis, receipt) = receipt_of(&run, "gain_demand");
    assert_eq!(
        run.analyses[analysis].saved_output_receipts[receipt].status,
        SavedOutputMaterializationStatus::Deferred
    );
    let analysis_id = run.analyses[analysis].id;
    e.replay
        .app
        .state
        .model
        .simulation
        .materialize_deferred_saved_output(run.run_id, analysis_id, receipt)
        .expect("Results evaluates the output kept on demand");
    let kept = e
        .replay
        .app
        .state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .find(|kept| kept.run_id == run.run_id)
        .expect("the run is kept")
        .clone();
    assert_half(&kept, "gain_demand");
}

/// A run on the plan's default save keeps every node voltage of a design
/// with 200 nets, at every level of its hierarchy, and every source's
/// current: two instances of a 99-resistor ladder, each ending on a 0 V
/// source, in series across a 1 V supply.
#[test]
fn a_default_run_keeps_every_node_voltage_and_source_current_at_every_level() {
    let mut engineer = Engineer::new_project("ladders");
    let e = &mut engineer;
    e.schematic_cell("ladder");
    ladder(e, RUNG_NETS);
    e.pins("a", "Input", &[(100, 400)]);
    e.pins("b", "Output", &[(250, 400)]);
    e.symbol_from_schematic("ladder");

    e.top_sheet();
    let pins = e.place(
        "voltage source",
        "Voltage Source",
        (100, 100),
        &[("Name", "vin"), ("DC voltage, V", "1")],
    );
    e.connect(&pins, &["in", "0"]);
    for (instance, at, nets) in [
        ("x1", (500, 100), ["in", "mid"]),
        ("x2", (900, 100), ["mid", "0"]),
    ] {
        let pins = e.place("ladder", "ladder", at, &[("Name", instance)]);
        for (port, at) in &pins {
            let net = if port.eq_ignore_ascii_case("a") {
                nets[0]
            } else {
                nets[1]
            };
            if net == "0" {
                e.ground(*at);
            } else {
                e.label(*at, net);
            }
        }
    }
    e.transient("1u", "2u");

    let run = e.run();
    let names = run
        .analyses
        .iter()
        .flat_map(|analysis| &analysis.waveforms)
        .map(|wave| wave.name.to_ascii_lowercase())
        .collect::<std::collections::HashSet<_>>();
    let mut missing = Vec::new();
    let mut nodes = vec!["v(in)".to_owned(), "v(mid)".to_owned()];
    for instance in ["x1", "x2"] {
        nodes.extend((1..=RUNG_NETS).map(|net| format!("v({instance}.n{net})")));
    }
    assert_eq!(nodes.len(), 200);
    for node in &nodes {
        if !names.contains(node) {
            missing.push(node.clone());
        }
    }
    for current in ["i(vin)", "i(x1.vm)", "i(x2.vm)"] {
        if !names.contains(current) {
            missing.push(current.to_owned());
        }
    }
    assert!(
        missing.is_empty(),
        "the run lacks {} of the design's node voltages and source currents: {:?}; it holds {:?}",
        missing.len(),
        missing.iter().take(12).collect::<Vec<_>>(),
        {
            let mut held = names.iter().collect::<Vec<_>>();
            held.sort();
            held.into_iter().take(40).collect::<Vec<_>>()
        }
    );
}

/// Nets inside one ladder: `a`, then `n1` to `n99` joined by resistors, then
/// a 0 V source `vm` from `n99` to `b`.
const RUNG_NETS: usize = 99;

/// The sheet on show drawn as a ladder of `nets` internal nets: a resistor
/// between each pair of neighbouring nets from `a` to `n<nets>`, laid in
/// through the store's own editing calls, and a 0 V source `vm` on to `b`.
pub(super) fn ladder(e: &mut Engineer, nets: usize) {
    use rspice_app_state::state::ComponentType;
    let net = |index: usize| {
        if index == 0 {
            "a".to_owned()
        } else {
            format!("n{index}")
        }
    };
    for index in 0..nets {
        let at = Point::new(
            1000 + 200 * i32::try_from(index % 10).unwrap(),
            100 + 200 * i32::try_from(index / 10).unwrap(),
        );
        let id = e
            .replay
            .app
            .state
            .model
            .schematic
            .add_component(ComponentType::Resistor, at);
        let part = e
            .replay
            .app
            .state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|component| component.id == id)
            .cloned()
            .expect("the resistor");
        let pins = e.pins_of(&part);
        assert_eq!(pins.len(), 2, "a resistor has two pins");
        let schematic = &mut e.replay.app.state.model.schematic;
        schematic.add_net_label(pins[0].1, net(index));
        schematic.add_net_label(pins[1].1, net(index + 1));
    }
    let pins = e.place(
        "voltage source",
        "Voltage Source",
        (100, 100),
        &[("Name", "vm"), ("DC voltage, V", "0")],
    );
    e.connect(&pins, &[&net(nets), "b"]);
}

/// The analysis and receipt that hold the output `name` in `run`.
fn receipt_of(run: &SimulationRun, name: &str) -> (usize, usize) {
    run.analyses
        .iter()
        .enumerate()
        .find_map(|(analysis, data)| {
            data.saved_output_receipts
                .iter()
                .position(|receipt| receipt.name == name)
                .map(|receipt| (analysis, receipt))
        })
        .unwrap_or_else(|| panic!("the run holds no receipt for {name}"))
}

/// `name`'s waveform in `run` reads 20·log10(1/2) at every one of its points.
fn assert_half(run: &SimulationRun, name: &str) {
    let waves = || run.analyses.iter().flat_map(|analysis| &analysis.waveforms);
    let wave = waves().find(|wave| wave.name == name).unwrap_or_else(|| {
        panic!(
            "no {name} in the run: {:?}",
            waves().map(|wave| &wave.name).collect::<Vec<_>>()
        )
    });
    let values = wave.y.samples(..).collect::<Vec<f64>>();
    assert!(!values.is_empty(), "{name} holds no samples");
    for value in values {
        assert!(
            (value - HALF_IN_DB).abs() < 1e-6,
            "{name} reads {value} dB, not {HALF_IN_DB}"
        );
    }
}

/// A 1 V source across two 1 kΩ resistors, `in` to `out` to ground, and a
/// transient over it.
pub(in crate::feature_tests) fn divider(e: &mut Engineer) {
    e.top_sheet();
    let pins = e.place(
        "voltage source",
        "Voltage Source",
        (100, 100),
        &[("Name", "vin"), ("DC voltage, V", "1")],
    );
    e.connect(&pins, &["in", "0"]);
    divider_resistors(e);
}

/// Two 1 kΩ resistors, `in` to `out` to ground, and a 10 µs transient over
/// them.
fn divider_resistors(e: &mut Engineer) {
    let pins = e.place(
        "resistor",
        "Resistor",
        (250, 100),
        &[("Name", "r1"), ("Resistance, \u{3a9}", "1k")],
    );
    e.connect(&pins, &["in", "out"]);
    let pins = e.place(
        "resistor",
        "Resistor",
        (400, 100),
        &[("Name", "r2"), ("Resistance, \u{3a9}", "1k")],
    );
    e.connect(&pins, &["out", "0"]);
    e.transient("1u", "10u");
}

/// Outputs > Add output: an expression named `name` evaluating
/// `expression`, stored at every point or, unless `save`d, evaluated on
/// demand.
fn add_expression(e: &mut Engineer, name: &str, expression: &str, save: bool) {
    add_output(e, name, expression, save);
}

/// An output added on Outputs: Add output, its name and Enter, its
/// expression and Enter. The new row's name opens a frame after the press,
/// and its expression a frame after the Enter. Its kind is read from what
/// `expression` says. An output not `save`d has its Save tick taken off
/// through the store, the tick being one of several named Save.
pub(in crate::feature_tests) fn add_output(
    e: &mut Engineer,
    name: &str,
    expression: &str,
    save: bool,
) {
    e.setup_page("Outputs");
    e.press("Add output", Role::Button);
    e.step(Vec::new());
    e.type_text(name);
    e.key(Key::Enter, Modifiers::NONE);
    e.step(Vec::new());
    e.type_text(expression);
    e.key(Key::Enter, Modifiers::NONE);
    let model = &mut e.replay.app.state.model;
    let plan = model.sim_setup.analysis_plan.as_ref().expect("a plan").id();
    let added = model.workspace.content.plan_data(plan).and_then(|data| {
        data.saved_outputs
            .iter()
            .find(|output| output.name == name && output.source_expression == expression)
            .cloned()
    });
    let added =
        added.unwrap_or_else(|| panic!("{name} = {expression} is one of the plan's outputs"));
    if !save {
        let mut unsaved = added.clone();
        unsaved.save = false;
        model
            .workspace
            .content
            .replace_saved_output(plan, added.id, unsaved)
            .expect("the plan takes the Save tick off");
    }
}

/// An output naming a net the design lacks is said on its row and by Check
/// before any run, and pressing the finding selects that row. An output
/// naming a net the design holds is neither.
#[test]
fn a_name_the_design_lacks_is_flagged_on_its_row_and_by_check() {
    use crate::workbench::diagnostic_routes::apply_remediation;
    use rspice_app_state::state::{PreflightRemediation, SimulationPage};

    let mut engineer = Engineer::new_project("names");
    let e = &mut engineer;
    divider(e);
    add_output(e, "typo", "V(outt)", true);
    add_output(e, "vout", "V(out)", true);

    let painted = e.painted();
    assert!(
        painted.contains("No net outt in top"),
        "the row says what the design lacks:\n{painted}"
    );
    assert!(!painted.contains("No net out in"), "{painted}");

    let report = rspice_app_runs::workbench::preflight::collect_report(&e.replay.app.state);
    let findings = report
        .advisories
        .iter()
        .filter(|advisory| advisory.about.0 == "unknown-output-signal")
        .collect::<Vec<_>>();
    assert!(
        matches!(findings.as_slice(), [finding] if finding.message.contains("No net outt in top")),
        "Check names the one output the design cannot answer: {findings:?}"
    );
    assert!(
        report.blockers.is_empty(),
        "a warning, not a refusal: {:?}",
        report.blockers
    );
    let remediation = findings[0]
        .remediation
        .clone()
        .expect("the finding has a row");
    assert_eq!(
        remediation,
        PreflightRemediation::SavedOutput {
            name: Some("typo".to_owned())
        }
    );
    e.replay.app.state.simulate.selected_saved_output = None;
    e.replay.app.state.simulate.simulation_page = SimulationPage::Variables;
    apply_remediation(&mut e.replay.app, remediation);
    assert_eq!(
        e.replay.app.state.simulate.selected_saved_output.as_deref(),
        Some("typo")
    );
    assert_eq!(
        e.replay.app.state.simulate.simulation_page,
        SimulationPage::Outputs
    );
}

/// A saved voltage's row menu shows its net on the drawing. One the drawing
/// has no net for stays on the page with a notice that says why, and a
/// computed output, which no one net or part answers, is not offered it.
#[test]
fn an_outputs_row_menu_shows_its_signal_on_the_drawing() {
    use rspice_app_state::state::SimulationPage;
    use rspice_app_workbench::workbench::state::Workspace;

    const SHOW: &str = "Show on the drawing";
    let mut engineer = Engineer::new_project("probes");
    let e = &mut engineer;
    one_pole_amplifier(e, &["1000"]);
    add_output(e, "typo", "V(outt)", true);
    add_output(e, "vout", "V(out)", true);
    add_output(e, "gain", "db(V(out)/V(in))", true);

    let open_menu = |e: &mut Engineer, name: &str| {
        let words = format!("Name: {name},");
        e.setup_page("Outputs");
        let row = e
            .step(Vec::new())
            .iter()
            .find(|control| control.role == Role::Row && control.label.contains(&words))
            .map(|control| control.label.clone())
            .unwrap_or_else(|| panic!("the page lists {name}"));
        e.context_menu(&row);
        e.step(Vec::new())
            .iter()
            .any(|control| control.label == SHOW)
    };

    assert!(!open_menu(e, "gain"), "a computed output names no one net");
    e.key(Key::Escape, Modifiers::NONE);

    assert!(open_menu(e, "typo"));
    e.press(SHOW, Role::Button);
    let state = &e.replay.app.state;
    assert_eq!(state.workbench.workspace, Workspace::Simulate);
    assert_eq!(state.simulate.simulation_page, SimulationPage::Outputs);
    assert_eq!(
        state.prompt_text(),
        Some("typo cannot be shown on the drawing: top has no net outt.")
    );

    assert!(open_menu(e, "vout"));
    e.press(SHOW, Role::Button);
    let state = &e.replay.app.state;
    assert_eq!(state.workbench.workspace, Workspace::Design);
    let highlight = &state.model.schematic.session.editor.net_highlight;
    assert_eq!(highlight.selected_net_name.as_deref(), Some("out"));
}

/// A new analysis reads the output the design has, in the design's letters,
/// whatever the analysis itself calls it.
#[test]
fn a_new_analysis_names_the_output_as_the_design_does() {
    use rspice_app_simulate::workbench::surfaces::simulate::lifecycle::insert_analysis_instance;
    use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisKind};

    let mut engineer = Engineer::new_project("named");
    let e = &mut engineer;
    divider(e);
    let mut added = |kind| {
        let app = &mut e.replay.app;
        let id = insert_analysis_instance(&mut crate::workbench::features::cx(app), kind)
            .expect("the analysis is added");
        let plan = app.state.model.sim_setup.stable_analysis_plan();
        let plan = plan.expect("a plan");
        plan.instance(id).expect("the analysis").draft().clone()
    };

    let AnalysisDraft::Fourier(fourier) = added(AnalysisKind::Fourier) else {
        panic!("a Fourier analysis is added");
    };
    assert_eq!(fourier.output_node, "out");
    let AnalysisDraft::Sensitivity(sensitivity) = added(AnalysisKind::Sensitivity) else {
        panic!("a sensitivity analysis is added");
    };
    assert_eq!(sensitivity.output_expr, "V(out)");
}

/// Rows paste onto a page whose table has none: by the key right after the
/// page was chosen in the list beside it, and by the menu of the empty page.
/// A paste into the field of the bar stays that field's.
#[test]
fn rows_paste_onto_a_page_that_has_none() {
    let mut engineer = Engineer::new_project("empty");
    let e = &mut engineer;
    e.setup_page("Analyses");
    let listed = |e: &mut Engineer, name: &str| {
        let words = format!("Name: {name},");
        e.step(Vec::new())
            .iter()
            .any(|control| control.role == Role::Row && control.label.contains(&words))
    };

    for (page, filter, first, second) in [
        (
            "Outputs",
            "Filter outputs",
            ("vout", "Name\tExpression\nvout\tV(out)\n"),
            ("vin", "Name\tExpression\nvin\tV(in)\n"),
        ),
        (
            "Variables",
            "Filter variables",
            ("rload", "Name\tValue\nrload\t1k\n"),
            ("vdd", "Name\tValue\nvdd\t1.8\n"),
        ),
    ] {
        e.press(page, Role::Button);
        e.press(filter, Role::TextInput);
        e.step(vec![egui::Event::Paste(first.1.to_owned())]);
        assert!(!listed(e, first.0), "{page}: the field takes its own paste");
        e.key(Key::A, crate::feature_tests::replay::PRIMARY);
        e.key(Key::Delete, Modifiers::NONE);

        e.press(page, Role::Button);
        let below = egui::pos2(1400.0, 900.0);
        e.replay
            .press_with(below, egui::PointerButton::Secondary, Modifiers::NONE);
        e.press("Paste Ctrl+V", Role::Button);
        e.step(vec![egui::Event::Paste(first.1.to_owned())]);
        assert!(listed(e, first.0), "{page}: the menu of the empty page");

        e.press(page, Role::Button);
        e.step(vec![egui::Event::Paste(second.1.to_owned())]);
        assert!(listed(e, second.0), "{page}: the key");
    }
}

/// The plan's output check is built once for the plan as it stands: two frames
/// of Outputs build it once, and a choice in its Save menu builds it again.
#[test]
fn the_output_check_is_built_once_until_the_plan_changes() {
    use rspice_app_simulate::workbench::surfaces::simulate::page_outputs::{
        forget_output_check, take_output_checks_built,
    };

    let mut engineer = Engineer::new_project("checked");
    let e = &mut engineer;
    divider(e);
    add_output(e, "vout", "V(out)", true);
    e.setup_page("Outputs");
    forget_output_check();
    take_output_checks_built();
    e.painted();
    e.painted();
    assert_eq!(
        take_output_checks_built(),
        1,
        "two frames with no edit build the check once"
    );

    e.press("Save: all signals", Role::Button);
    e.press("Selected only", Role::RadioButton);
    assert_eq!(
        e.replay
            .app
            .state
            .model
            .sim_setup
            .save_policy
            .output_selection_mode,
        rspice_app_state::state::OutputSelectionMode::ExplicitOnly
    );
    e.escape();
    e.painted();
    assert!(take_output_checks_built() >= 1, "an edit builds it again");
    e.painted();
    e.painted();
    assert_eq!(
        take_output_checks_built(),
        0,
        "and the frames after read it"
    );
}

/// Lowering the runs a project keeps below the runs a plan holds deletes none
/// of them; the next run brings the plan to the new count, keeping the
/// newest.
#[test]
fn lowering_runs_kept_deletes_no_run_until_the_next_run() {
    let mut engineer = Engineer::new_project("kept");
    let e = &mut engineer;
    divider(e);
    for _ in 0..8 {
        e.run();
    }
    let state = |e: &Engineer| {
        let model = &e.replay.app.state.model;
        let plan = model.sim_setup.analysis_plan.as_ref().expect("a plan").id();
        let sequences: Vec<u64> = model
            .simulation
            .retained
            .runs
            .iter()
            .filter(|run| {
                run.prepared_receipt()
                    .and_then(rspice_app_state::state::PreparedRunReceipt::simulation_plan_id)
                    == Some(plan)
            })
            .map(|run| run.id)
            .collect();
        (sequences, model.run_retention().runs_kept)
    };
    let (held, limit) = state(e);
    assert_eq!((held.len(), limit), (8, 20));

    e.replay
        .app
        .state
        .model
        .simulation
        .retained
        .retained_dataset_limit = Some(5);
    e.painted();
    assert_eq!(
        state(e),
        (held.clone(), 5),
        "the limit is set and no run is deleted on the click"
    );

    e.run();
    let (after, limit) = state(e);
    assert_eq!(limit, 5);
    assert_eq!(after.len(), 5, "the next run brings the plan to its limit");
    let newest = *held.iter().max().expect("runs");
    assert!(
        after.iter().all(|sequence| *sequence + 3 >= newest),
        "the newest runs are the ones kept: {after:?} after {held:?}"
    );
}

/// An expression undefined at a point is a gap there, as Spectre's and ADS's
/// calculators leave one, and is drawn everywhere else: `db(V(out)/V(in))`
/// across the divider driven by a sine from 0 V is 0/0 at t = 0 and
/// 20·log10(1/2) at every later point, whether the run keeps it or Results
/// computes it on demand. The run plots it, and `avg()` over it reads the
/// part that is defined.
#[test]
fn an_expression_undefined_at_a_point_keeps_a_gap_there_and_plots() {
    let mut engineer = Engineer::new_project("gap");
    let e = &mut engineer;
    sine_divider(e);
    add_expression(e, "gain_db", "db(V(out)/V(in))", true);
    add_expression(e, "gain_later", "db(V(out)/V(in))", false);

    let run = e.run();
    let (analysis, receipt) = receipt_of(&run, "gain_db");
    assert!(
        matches!(
            run.analyses[analysis].saved_output_receipts[receipt].status,
            SavedOutputMaterializationStatus::Materialized { .. }
        ),
        "the run keeps gain_db: {:?}",
        run.analyses[analysis].saved_output_receipts[receipt].status
    );
    assert_gap_then_half(&run, "gain_db");
    let plotted = e
        .replay
        .app
        .state
        .model
        .workspace
        .content
        .visualization_documents
        .iter()
        .filter(|document| document.working_view().is_some())
        .flat_map(|document| document.traces())
        .any(|trace| trace.label == "gain_db" && trace.visible);
    assert!(plotted, "the run's view plots gain_db");

    let (analysis, receipt) = receipt_of(&run, "gain_later");
    let analysis_id = run.analyses[analysis].id;
    e.replay
        .app
        .state
        .model
        .simulation
        .materialize_deferred_saved_output(run.run_id, analysis_id, receipt)
        .expect("Results computes the output kept on demand, its undefined point a gap");
    let kept = e
        .replay
        .app
        .state
        .model
        .simulation
        .retained
        .runs
        .iter()
        .find(|kept| kept.run_id == run.run_id)
        .expect("the run is kept")
        .clone();
    assert_gap_then_half(&kept, "gain_later");

    let average = e.measure("avg(gain_db)");
    assert!(
        (average - HALF_IN_DB).abs() < 1e-6,
        "avg() over the defined part reads {average} dB, not {HALF_IN_DB}"
    );
}

/// `name`'s waveform in `run` is undefined at t = 0 and reads 20·log10(1/2)
/// at every later point.
fn assert_gap_then_half(run: &SimulationRun, name: &str) {
    let wave = run
        .analyses
        .iter()
        .flat_map(|analysis| &analysis.waveforms)
        .find(|wave| wave.name == name)
        .unwrap_or_else(|| panic!("no {name} in the run"));
    let times = wave.x.samples(..).collect::<Vec<f64>>();
    let values = wave.y.samples(..).collect::<Vec<f64>>();
    assert!(values.len() > 2, "{name} holds {} samples", values.len());
    assert_eq!(times[0], 0.0, "{name} starts at t = 0");
    assert!(
        values[0].is_nan(),
        "{name} at t = 0 is a gap, not {}",
        values[0]
    );
    for (time, value) in times.iter().zip(&values).skip(1) {
        assert!(
            (value - HALF_IN_DB).abs() < 1e-6,
            "{name} at {time} s reads {value} dB, not {HALF_IN_DB}"
        );
    }
}

/// The divider, driven by a 1 V, 10 kHz sine from 0 V, so `in` and `out` are
/// both 0 V at t = 0 and neither is again before the transient's 10 µs end.
fn sine_divider(e: &mut Engineer) {
    e.top_sheet();
    let pins = e.place(
        "sine",
        "Sinusoidal Voltage Source",
        (100, 100),
        &[
            ("Name", "vin"),
            ("DC offset (VO), V", "0"),
            ("Amplitude (VA), V", "1"),
            ("Frequency (FREQ), Hz", "10k"),
        ],
    );
    e.connect(&pins, &["in", "0"]);
    divider_resistors(e);
}

/// A phase margin written before any run has a value after the run at every
/// point of the run set. The amplifier is a 10 mS transconductance into a
/// load `rl` in parallel with 1 nF, so its gain from `in` to `out` is
/// `a0 / (1 + jf/fp)` with `a0 = 10 mS * rl`: one pole, whose phase margin is
/// `180° - atan(sqrt(a0² - 1))` for any `a0` above 1, wherever the pole sits.
/// The run set sweeps `rl` over 200 Ω, 1 kΩ and 10 kΩ, `a0` of 2, 10 and 100:
/// margins of 120°, 95.74° and 90.57°.
#[test]
fn a_phase_margin_written_before_the_run_has_a_value_at_every_point() {
    let mut engineer = Engineer::new_project("margin");
    let e = &mut engineer;
    one_pole_amplifier(e, &["200", "1000", "10000"]);
    add_expression(e, "pm", "phaseMargin(V(out)/V(in))", true);

    let run = e.run();
    let mut loads = Vec::new();
    for analysis in &run.analyses {
        let rl = analysis
            .provenance
            .as_ref()
            .and_then(|provenance| provenance.pvt_point())
            .and_then(|point| {
                point
                    .swept_values()
                    .iter()
                    .find(|swept| swept.name == "rl")
                    .map(|swept| swept.value.clone())
            })
            .expect("each point of the run set names its load");
        let receipt = analysis
            .saved_output_receipts
            .iter()
            .find(|receipt| receipt.name == "pm")
            .unwrap_or_else(|| panic!("rl = {rl}: the point holds no pm"));
        let margin = receipt
            .value()
            .unwrap_or_else(|| panic!("rl = {rl}: pm holds no value: {:?}", receipt.status))
            .value();
        let a0 = 0.01 * rl.parse::<f64>().expect("a load in ohms");
        let expected = 180.0 - (a0 * a0 - 1.0).sqrt().atan().to_degrees();
        assert!(
            (margin - expected).abs() < 0.05,
            "rl = {rl}: pm is {margin}°, the single pole's margin {expected}°"
        );
        loads.push(rl);
    }
    loads.sort();
    assert_eq!(loads, ["1000", "10000", "200"], "one value per point");
}

/// The single-pole amplifier: a 1 V AC drive on `in`, a behavioural 10 mS
/// transconductance from `in` into `out`, and `out` loaded by `rl` in
/// parallel with 1 nF; an AC analysis from 1 Hz to 1 GHz alone, the run set
/// sweeping the design variable `rl` over `loads`.
pub(super) fn one_pole_amplifier(e: &mut Engineer, loads: &[&str]) {
    use rspice_app_state::product::AnalysisInstanceId;
    use rspice_app_state::simulation::plan::{AnalysisDraft, AnalysisKind};
    use rspice_simulation_contract::run_set::{AxisTarget, RunSetDimension, RunSetDimensionKind};

    e.variable("rl", loads[0]);
    e.top_sheet();
    let pins = e.place(
        "voltage source",
        "Voltage Source",
        (100, 100),
        &[
            ("Name", "vin"),
            ("DC voltage, V", "0"),
            ("AC magnitude, V", "1"),
        ],
    );
    e.connect(&pins, &["in", "0"]);
    let pins = e.place(
        "behavioral",
        "Behavioral Source",
        (250, 100),
        &[("Name", "bgm"), ("Expression", "I=-0.01*V(in)")],
    );
    e.connect(&pins, &["out", "0"]);
    let pins = e.place(
        "resistor",
        "Resistor",
        (400, 100),
        &[("Name", "rload"), ("Resistance, \u{3a9}", "{rl}")],
    );
    e.connect(&pins, &["out", "0"]);
    let pins = e.place(
        "capacitor",
        "Capacitor",
        (550, 100),
        &[("Name", "cload"), ("Capacitance, F", "1n")],
    );
    e.connect(&pins, &["out", "0"]);

    let setup = &mut e.replay.app.state.model.sim_setup;
    let plan = setup
        .stable_analysis_plan_mut()
        .expect("a new project owns a stable plan");
    for id in plan
        .instances()
        .iter()
        .map(|instance| instance.id())
        .collect::<Vec<_>>()
    {
        plan.set_enabled(id, false).expect("an analysis disables");
    }
    let position = plan.instances().len();
    plan.insert_draft_with_id(
        AnalysisInstanceId::new(),
        AnalysisDraft::for_kind(AnalysisKind::Ac),
        true,
        position,
    )
    .expect("an AC analysis has no prerequisites");
    for dimension in &mut setup.run_set.dimensions {
        dimension.enabled = false;
    }
    let mut axis = RunSetDimension::new("dimension-rl", RunSetDimensionKind::Parameter, loads);
    axis.target = AxisTarget::Variable {
        name: Some("rl".to_owned()),
    };
    setup.run_set.dimensions.push(axis);
}

/// A Verify specification is a limit on an output: added from Add
/// specification, which offers the plan's outputs, it is judged from the
/// value the run kept for that output at every point. The amplifier's margins are 120°, 95.74° and 90.57°, so a
/// minimum of 85° passes, and moved to 95° it fails at the 10 kΩ load, with
/// no new run.
#[test]
fn a_limit_on_an_output_passes_and_fails_as_the_limit_moves() {
    use rspice_results::verification::RowStatus;

    let mut engineer = Engineer::new_project("margin limit");
    let e = &mut engineer;
    one_pole_amplifier(e, &["200", "1000", "10000"]);
    add_expression(e, "pm", "phaseMargin(V(out)/V(in))", true);
    limit_output(e, "pm", "85");
    let model = &e.replay.app.state.model;
    let plan = model.sim_setup.analysis_plan.as_ref().expect("a plan").id();
    let data = model
        .workspace
        .content
        .plan_data(plan)
        .expect("the plan's data");
    let pm = data
        .saved_outputs
        .iter()
        .find(|output| output.name == "pm")
        .expect("the pm output")
        .id;
    assert!(
        data.specification_definitions
            .iter()
            .any(|definition| definition.measurement == "pm" && definition.output == Some(pm)),
        "the specification limits pm"
    );

    e.run();
    assert_eq!(judged(e, "pm"), (Some(RowStatus::Pass), 3));

    e.press("Verify", Role::Button);
    e.field("Minimum", "95");
    let (status, points) = judged(e, "pm");
    assert_eq!((status, points), (Some(RowStatus::Fail), 3));
    let worst = worst_margin(e, "pm");
    let expected = 180.0 - (9999.0_f64).sqrt().atan().to_degrees();
    assert!(
        (worst - expected).abs() < 0.05,
        "the worst point is the 10 kΩ load's {expected}°, not {worst}°"
    );
}

/// A point whose output has no value fails the limit on it, and Verify says
/// why. With a 50 Ω load the amplifier's loop gain is 0.5 at every
/// frequency, so its phase margin is undefined there: that point fails, with
/// the measure's own reason, while the 1 kΩ point's 95.74° holds. Outputs
/// opens the reason with the point it is of, as the value beside it is the
/// other point's.
#[test]
fn a_point_with_no_value_fails_its_limit_and_says_why() {
    use rspice_results::verification::{CellStatus, RowStatus};

    let mut engineer = Engineer::new_project("no crossing");
    let e = &mut engineer;
    one_pole_amplifier(e, &["1000", "50"]);
    add_expression(e, "pm", "phaseMargin(V(out)/V(in))", true);
    limit_output(e, "pm", "85");

    e.run();
    assert_eq!(judged(e, "pm"), (Some(RowStatus::Error), 1));
    let sheet = e
        .replay
        .app
        .state
        .model
        .simulation
        .verification_sheet()
        .expect("the run is judged");
    let row = sheet
        .rows
        .iter()
        .find(|row| row.measurement == "pm")
        .expect("the pm row");
    let why = row.failure.as_deref().unwrap_or_default();
    assert!(
        why.contains("crosses 0 dB"),
        "the row says why the point has no value: {why:?}"
    );
    // The run keeps the measure's own sentence about the expression, which
    // the Outputs page shows as it is, not the layers that carried it.
    let run = e
        .replay
        .app
        .state
        .model
        .simulation
        .retained
        .runs
        .first()
        .expect("the run is retained");
    let kept = run
        .analyses
        .iter()
        .flat_map(|analysis| &analysis.saved_output_receipts)
        .filter(|receipt| receipt.name == "pm")
        .find_map(|receipt| match &receipt.status {
            rspice_app_state::state::SavedOutputMaterializationStatus::Unavailable { reason } => {
                Some(reason.clone())
            }
            _ => None,
        })
        .expect("the 50 \u{3a9} point keeps no pm");
    assert!(
        kept.starts_with("phaseMargin finds no frequency"),
        "one sentence about the expression: {kept:?}"
    );
    let failed = row
        .cells
        .iter()
        .filter(|cell| cell.status == CellStatus::Error)
        .collect::<Vec<_>>();
    assert_eq!(failed.len(), 1, "only the 50 Ω point fails");
    assert_eq!(
        failed[0].failure.as_deref(),
        Some(why),
        "and its cell says so"
    );

    e.setup_page("Outputs");
    let controls = e.step(Vec::new());
    assert!(
        controls.iter().any(|control| control.role == Role::Row
            && control
                .label
                .contains("At rl = 50: phaseMargin finds no frequency")),
        "the status opens with the point: {controls:?}"
    );
}

/// The status Verify gives the specification of `measurement`, and how many
/// points judged it.
fn judged(
    e: &mut Engineer,
    measurement: &str,
) -> (Option<rspice_results::verification::RowStatus>, usize) {
    e.step(Vec::new());
    let sheet = e
        .replay
        .app
        .state
        .model
        .simulation
        .verification_sheet()
        .expect("the run is judged");
    let row = sheet
        .rows
        .iter()
        .find(|row| row.measurement == measurement)
        .unwrap_or_else(|| panic!("no row for {measurement}"));
    let points = row.cells.iter().filter(|cell| cell.value.is_some()).count();
    (row.status, points)
}

/// The worst value Verify found for `measurement`.
fn worst_margin(e: &Engineer, measurement: &str) -> f64 {
    let sheet = e
        .replay
        .app
        .state
        .model
        .simulation
        .verification_sheet()
        .expect("the run is judged");
    sheet
        .rows
        .iter()
        .find(|row| row.measurement == measurement)
        .and_then(|row| row.worst.as_ref()?.value)
        .expect("a worst value")
}

/// An output is read only from the analyses that hold what its expression
/// measures. `bandwidth` reads a frequency sweep, so with Analyses left at
/// all compatible analyses, beside a transient, the output has a value at
/// the AC points alone and a limit on it is judged from them. The one-pole
/// amplifier's -3 dB frequency is `fp·sqrt(10^0.3 - 1)`, `fp = 1/(2π·rl·1 nF)`:
/// 15.88 kHz at the 10 kΩ load, the lowest of the three. The limit reads in
/// the output's hertz, and its inspector names the output with no measurement
/// beside it. With the AC analysis turned off, Check says on the
/// specification which analysis it needs.
#[test]
fn a_limit_on_a_bandwidth_is_judged_from_the_ac_points_alone() {
    use rspice_app_state::simulation::plan::AnalysisKind;
    use rspice_results::analysis_type::AnalysisType;
    use rspice_results::verification::RowStatus;

    let mut engineer = Engineer::new_project("bandwidth limit");
    let e = &mut engineer;
    one_pole_amplifier(e, &["200", "1000", "10000"]);
    add_analysis(e, AnalysisKind::Transient);
    add_expression(e, "bw", "bandwidth(V(out)/V(in))", true);
    limit_output(e, "bw", "10k");
    let shown = e.step(Vec::new()).to_vec();
    assert!(
        !shown
            .iter()
            .any(|control| control.label == "Measurement" && control.role == Role::TextInput),
        "a limit on an output shows the output, not a measurement name"
    );
    assert_eq!(
        shown
            .iter()
            .find(|control| control.label == "Unit" && control.role == Role::TextInput)
            .map(|control| control.value.as_str()),
        Some("Hz"),
        "the limit reads in the output's unit"
    );

    let run = e.run();
    for analysis in &run.analyses {
        let bw = analysis
            .saved_output_receipts
            .iter()
            .find(|receipt| receipt.name == "bw");
        match analysis.analysis_type {
            AnalysisType::Ac => assert!(
                bw.and_then(|receipt| receipt.value()).is_some(),
                "every AC point gives bw a value: {bw:?}"
            ),
            AnalysisType::Transient => {
                assert!(bw.is_none(), "a transient gives bw no value: {bw:?}");
            }
            other => panic!("the plan runs AC and transient only, not {other:?}"),
        }
    }
    assert_eq!(judged(e, "bw"), (Some(RowStatus::Pass), 3));
    let pole = 1.0 / (2.0 * std::f64::consts::PI * 1.0e4 * 1.0e-9);
    let expected = pole * (10.0_f64.powf(0.3) - 1.0).sqrt();
    let worst = worst_margin(e, "bw");
    assert!(
        ((worst - expected) / expected).abs() < 0.005,
        "the lowest bandwidth is the 10 kΩ load's {expected} Hz, not {worst} Hz"
    );

    let plan = e
        .replay
        .app
        .state
        .model
        .sim_setup
        .analysis_plan
        .as_mut()
        .expect("a plan");
    let ac = plan
        .instances()
        .iter()
        .filter(|instance| instance.kind() == AnalysisKind::Ac)
        .map(|instance| instance.id())
        .collect::<Vec<_>>();
    for id in ac {
        plan.set_enabled(id, false).expect("an analysis disables");
    }
    let report = rspice_app_runs::workbench::preflight::collect_report(&e.replay.app.state);
    let blocker = report
        .blockers
        .iter()
        .find(|issue| issue.check == "Specification measurement")
        .unwrap_or_else(|| panic!("a limit no analysis can judge blocks: {report:?}"));
    assert_eq!(blocker.observed, "bw needs an AC analysis");
}

/// A specification limiting the plan's output `output`, from Verify: Add
/// specification > the output, at least `minimum`.
fn limit_output(e: &mut Engineer, output: &str, minimum: &str) {
    e.press("Verify", Role::Button);
    e.press("Add specification", Role::Button);
    e.press(output, Role::Button);
    e.press("Comparison", Role::ComboBox);
    e.press("At least", Role::Button);
    e.field("Minimum", minimum);
}

/// An enabled analysis of `kind`, its defaults, added to the plan.
fn add_analysis(e: &mut Engineer, kind: rspice_app_state::simulation::plan::AnalysisKind) {
    use rspice_app_state::product::AnalysisInstanceId;
    use rspice_app_state::simulation::plan::AnalysisDraft;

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
        AnalysisDraft::for_kind(kind),
        true,
        position,
    )
    .expect("the analysis has no prerequisites");
}

/// The controls Verify publishes while `measurement`'s specification is
/// selected.
fn inspecting(e: &mut Engineer, measurement: &str) -> Vec<crate::feature_tests::replay::Control> {
    e.press("Verify", Role::Button);
    e.replay.app.state.simulate.selected_specification = Some(measurement.to_owned());
    e.step(Vec::new());
    e.step(Vec::new()).to_vec()
}

/// No route writes a specification a `.MEAS` card of its own: Add
/// specification offers outputs and the run's measurements, never a new
/// measurement, and the inspector names no measurement, no source and no card,
/// for a limit on an output or on a measurement an imported card defines.
#[test]
fn no_route_writes_a_specification_a_measurement_card_of_its_own() {
    let mut engineer = Engineer::new_project("no card");
    let e = &mut engineer;
    divider(e);
    add_expression(e, "gain", "db(V(out)/V(in))", true);
    e.plan_measurement("vmid", ".MEAS TRAN vmid AVG V(out)");

    e.press("Verify", Role::Button);
    e.press("Add specification", Role::Button);
    let offered = e.step(Vec::new()).to_vec();
    assert!(
        offered.iter().any(|control| control.label == "gain"),
        "the plan's output is offered: {offered:?}"
    );
    assert!(
        !offered
            .iter()
            .any(|control| control.label.starts_with("New measurement")),
        "{offered:?}"
    );
    e.escape();

    limit_output(e, "gain", "-10");
    for measurement in ["gain", "vmid"] {
        let shown = inspecting(e, measurement);
        assert!(
            shown.iter().any(|control| control.label == "Comparison"),
            "{measurement}'s inspector is open: {shown:?}"
        );
        for gone in ["Measurement", "Source", "Card", "Expression"] {
            assert!(
                !shown.iter().any(|control| control.label == gone),
                "{measurement} shows no {gone}: {shown:?}"
            );
        }
        assert!(
            !shown
                .iter()
                .any(|control| control.label.starts_with("Build measurement card")),
            "{shown:?}"
        );
    }
}

/// A specification's requirement key is its internal id: no route shows or
/// edits it, and the plan keeps it through an edit in the inspector.
#[test]
fn no_route_shows_a_specifications_requirement_key() {
    let mut engineer = Engineer::new_project("no key");
    let e = &mut engineer;
    divider(e);
    add_expression(e, "gain", "db(V(out)/V(in))", true);
    limit_output(e, "gain", "-10");
    let key = |e: &Engineer| {
        let model = &e.replay.app.state.model;
        let plan = model.sim_setup.analysis_plan.as_ref().expect("a plan").id();
        model
            .workspace
            .content
            .plan_data(plan)
            .and_then(|data| {
                data.specification_definitions
                    .iter()
                    .find(|definition| definition.measurement == "gain")
                    .map(|definition| definition.requirement_key.clone())
            })
            .expect("the plan holds gain's specification")
    };
    let before = key(e);
    let shown = inspecting(e, "gain");
    assert!(
        shown.iter().any(|control| control.label == "Comparison"),
        "gain's inspector is open: {shown:?}"
    );
    assert!(
        !shown
            .iter()
            .any(|control| control.label == "Key" || control.label.contains(&before)),
        "{shown:?}"
    );
    e.field("Minimum", "-20");
    let after = key(e);
    assert_eq!(after, before);
}

/// An imported `.MEAS` card still measures the design and its limit still
/// judges it: the divider's output averages 0.5 V, so at least 0.4 V passes,
/// and moved to 0.6 V in the inspector it fails, with no new run.
#[test]
fn an_imported_measurement_card_still_measures_and_is_judged() {
    use rspice_results::verification::RowStatus;

    let mut engineer = Engineer::new_project("imported card");
    let e = &mut engineer;
    divider(e);
    e.plan_measurement("vmid", ".MEAS TRAN vmid AVG V(out)");
    inspecting(e, "vmid");
    e.press("Comparison", Role::ComboBox);
    e.press("At least", Role::Button);
    e.field("Minimum", "0.4");

    e.run();
    assert_eq!(judged(e, "vmid"), (Some(RowStatus::Pass), 1));
    let vmid = worst_margin(e, "vmid");
    assert!((vmid - 0.5).abs() < 1e-9, "vmid is half of 1 V: {vmid}");

    e.press("Verify", Role::Button);
    e.field("Minimum", "0.6");
    assert_eq!(judged(e, "vmid"), (Some(RowStatus::Fail), 1));
}

/// Outputs > Pick on schematic takes the schematic's clicks until Escape: a
/// pin adds its net's voltage and a source's body its current, each one
/// step of Undo, and Escape brings the reader back to Outputs.
#[test]
fn signals_picked_on_the_schematic_are_outputs_one_undo_step_each() {
    use rspice_app_state::workbench::workspace::Workspace;

    let mut engineer = Engineer::new_project("picked");
    let e = &mut engineer;
    divider(e);
    let pins_of = |e: &mut Engineer, name: &str| {
        let part = e
            .replay
            .app
            .state
            .model
            .schematic
            .document()
            .components
            .iter()
            .find(|part| part.spice_instance_name().eq_ignore_ascii_case(name))
            .cloned()
            .unwrap_or_else(|| panic!("{name} is drawn"));
        e.pins_of(&part)
    };
    let out = pins_of(e, "r2")[0].1;
    let source = pins_of(e, "vin");
    let body = Point::new(
        (source[0].1.x + source[1].1.x) / 2,
        (source[0].1.y + source[1].1.y) / 2,
    );
    let expressions = |e: &Engineer| {
        let model = &e.replay.app.state.model;
        let plan = model.sim_setup.analysis_plan.as_ref().expect("a plan").id();
        model
            .workspace
            .content
            .plan_data(plan)
            .map(|data| {
                data.saved_outputs
                    .iter()
                    .map(|output| output.source_expression.clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    e.setup_page("Outputs");
    let before = expressions(e).len();

    e.press("Pick on schematic", Role::Button);
    let workspace = |e: &Engineer| e.replay.app.state.workbench.workspace;
    assert_eq!(
        workspace(e),
        Workspace::Design,
        "the schematic takes the clicks"
    );
    // The pick's bar takes its row over the drawing on the schematic's first
    // frame, so the taps aim at where the drawing stands under it.
    e.step(Vec::new());
    e.tap(out);
    e.tap(body);
    assert_eq!(
        workspace(e),
        Workspace::Design,
        "the pick keeps taking clicks"
    );
    e.escape();
    assert_eq!(
        workspace(e),
        Workspace::Simulate,
        "Escape goes back to Outputs"
    );
    e.step(Vec::new());

    let added = expressions(e).split_off(before);
    assert_eq!(added.len(), 2, "{added:?}");
    assert_eq!(added[0], "V(out)", "a pin adds its net's voltage");
    assert!(
        added[1].starts_with("I(") && added[1].to_ascii_lowercase().contains("vin"),
        "a source's body adds its current: {added:?}"
    );
    e.command("Undo");
    assert_eq!(
        expressions(e).split_off(before),
        ["V(out)"],
        "one step of Undo each"
    );
}

/// How many rows the Outputs table says it holds, the row Add output
/// appended among them.
fn outputs_table_rows(controls: &[crate::feature_tests::replay::Control]) -> Option<usize> {
    controls
        .iter()
        .filter(|control| control.role == Role::Grid)
        .find_map(|control| {
            control
                .label
                .strip_prefix("Table, ")?
                .split(' ')
                .next()?
                .parse()
                .ok()
        })
}

/// Pick on schematic pressed while the row Add output appended is open with
/// nothing typed: the press takes the empty row away, so once the pick ends
/// with Escape the table holds the stored outputs and the picked one alone,
/// with no blank row and no cell open. The press used to close the empty
/// name as Enter does, which opened the row's expression for typing; the
/// schematic then took the screen, and the row came back blank, its
/// expression open with nothing holding the keyboard.
#[test]
fn a_pick_leaves_no_blank_row_behind() {
    use rspice_app_state::workbench::workspace::Workspace;

    let mut engineer = Engineer::new_project("picked-blank");
    let e = &mut engineer;
    divider(e);
    let r2 = e
        .replay
        .app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|part| part.spice_instance_name().eq_ignore_ascii_case("r2"))
        .cloned()
        .expect("R2 is drawn");
    let out = e.pins_of(&r2)[0].1;
    e.setup_page("Outputs");
    let stored = outputs_table_rows(e.step(Vec::new())).expect("the outputs table");

    e.press("Add output", Role::Button);
    let opened = e.step(Vec::new());
    assert_eq!(
        outputs_table_rows(opened),
        Some(stored + 1),
        "precondition: Add output appends a row"
    );
    e.press("Pick on schematic", Role::Button);
    assert_eq!(e.replay.app.state.workbench.workspace, Workspace::Design);
    e.step(Vec::new());
    e.tap(out);
    e.escape();
    assert_eq!(e.replay.app.state.workbench.workspace, Workspace::Simulate);
    e.step(Vec::new());
    let back = e.step(Vec::new()).to_vec();

    assert_eq!(
        outputs_table_rows(&back),
        Some(stored + 1),
        "the stored outputs and the picked one, and no blank row"
    );
    let open = back
        .iter()
        .filter(|control| control.role == Role::TextInput)
        .filter(|control| control.label == "Name" || control.label == "Expression")
        .map(|control| control.label.clone())
        .collect::<Vec<_>>();
    assert!(open.is_empty(), "no cell is left open: {open:?}");
}

/// While Outputs picks on the schematic, a bar over the drawing says what to
/// click and how many it has picked, and its Done ends the pick back on
/// Outputs, as Escape does, with what was picked added.
#[test]
fn done_on_the_pick_bar_ends_the_pick_back_on_outputs() {
    use rspice_app_state::state::SimulationPage;
    use rspice_app_state::workbench::workspace::Workspace;

    let mut engineer = Engineer::new_project("picked-done");
    let e = &mut engineer;
    divider(e);
    let r2 = e
        .replay
        .app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|part| part.spice_instance_name().eq_ignore_ascii_case("r2"))
        .cloned()
        .expect("R2 is drawn");
    let out = e.pins_of(&r2)[0].1;
    e.setup_page("Outputs");
    e.press("Pick on schematic", Role::Button);
    e.step(Vec::new());
    assert!(
        e.painted()
            .contains("as many as you need. None picked yet."),
        "the bar says what to click"
    );
    e.tap(out);
    assert!(
        e.painted().contains("1 picked."),
        "the bar counts the picks"
    );
    e.press("Done", Role::Button);
    let app = &e.replay.app.state;
    assert_eq!(app.workbench.workspace, Workspace::Simulate);
    assert_eq!(app.simulate.simulation_page, SimulationPage::Outputs);
    assert!(app.workbench.schematic_pick.armed().is_none());
    e.step(Vec::new());
    let plan = e
        .replay
        .app
        .state
        .model
        .sim_setup
        .analysis_plan
        .as_ref()
        .expect("a plan")
        .id();
    let picked = e
        .replay
        .app
        .state
        .model
        .workspace
        .content
        .plan_data(plan)
        .is_some_and(|data| {
            data.saved_outputs
                .iter()
                .any(|output| output.source_expression == "V(out)")
        });
    assert!(picked, "the picked pin's voltage is an output");
}

/// With a symbol in front of Design, Outputs > Pick on schematic brings the
/// schematic the plan simulates forward to take the clicks, and Escape gives
/// the pick up back on Outputs. Armed over the symbol itself, the pick is
/// still what Escape gives up, before anything the symbol editor holds.
#[test]
fn a_pick_armed_over_a_symbol_takes_its_clicks_on_the_simulated_schematic() {
    use rspice_app_state::workbench::workspace::Workspace;
    use rspice_app_workbench::workbench::state::schematic_pick::{PickKind, PickRequest};

    let mut engineer = Engineer::new_project("picked-past-a-symbol");
    let e = &mut engineer;
    divider(e);
    let r2 = e
        .replay
        .app
        .state
        .model
        .schematic
        .document()
        .components
        .iter()
        .find(|part| part.spice_instance_name().eq_ignore_ascii_case("r2"))
        .cloned()
        .expect("R2 is drawn");
    let out = e.pins_of(&r2)[0].1;
    e.schematic_cell("blk");
    e.pins("a", "Input", &[(100, 400)]);
    e.symbol_from_schematic("blk");
    let in_front = |e: &Engineer| {
        let view = &e.replay.app.state.model.workspace.content.active_view;
        format!("{}/{}", view.cell, view.view)
    };
    assert_eq!(
        in_front(e),
        "blk/symbol",
        "the symbol is in front of Design"
    );
    let workspace = |e: &Engineer| e.replay.app.state.workbench.workspace;

    e.setup_page("Outputs");
    e.press("Pick on schematic", Role::Button);
    assert_eq!(workspace(e), Workspace::Design);
    assert_eq!(
        in_front(e),
        "top/schematic",
        "the schematic the plan simulates takes the clicks"
    );
    e.step(Vec::new());
    e.tap(out);
    e.escape();
    assert_eq!(
        workspace(e),
        Workspace::Simulate,
        "Escape goes back to Outputs"
    );
    let model = &e.replay.app.state.model;
    let plan = model.sim_setup.analysis_plan.as_ref().expect("a plan").id();
    let added: Vec<String> = model
        .workspace
        .content
        .plan_data(plan)
        .map(|data| {
            data.saved_outputs
                .iter()
                .map(|output| output.source_expression.clone())
                .collect()
        })
        .unwrap_or_default();
    assert!(
        added.iter().any(|expression| expression == "V(out)"),
        "the click on the schematic picked R2's net: {added:?}"
    );

    e.press("Schematic", Role::Button);
    e.press("blk \u{b7} symbol", Role::Tab);
    assert_eq!(in_front(e), "blk/symbol");
    e.replay
        .app
        .state
        .workbench
        .schematic_pick
        .arm(PickRequest {
            kind: PickKind::Net,
            owner: "test".to_owned(),
            field: 0,
            label: "Output".to_owned(),
            repeat: false,
            return_to: Workspace::Simulate,
        });
    e.escape();
    let app = &e.replay.app.state;
    assert!(
        app.workbench.schematic_pick.armed().is_none(),
        "Escape gives the pick up first"
    );
    assert_eq!(app.workbench.workspace, Workspace::Simulate);
}
