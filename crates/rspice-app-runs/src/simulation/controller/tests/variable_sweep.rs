//! An AC or noise swept over a design variable or the temperature at one
//! frequency: one result laid out against the swept values, each value the
//! same analysis run with the variable at that value, its operating point
//! solved again; and the refusals, each with its reason.

use super::transient_accuracy::{add, empty_test, place};
use crate::simulation::controller::SimulationController;
use crate::simulation::controller::SimulationRunIntent;
use crate::simulation::controller::test_execution::{
    pvt, run_generated_batch, run_generated_batch_in,
};
use crate::simulation::controller::test_host::RunTestHost;
use crate::simulation::plan::AnalysisDraft;
use crate::state::{
    AnalysisResult, AnalysisType, ComponentType, DesignNote, DesignNoteKind, Point,
};
use rspice_results::run::SimulationRunLifecycle;
use rspice_simulation_contract::design_variable::DesignVariable;
use rspice_simulation_contract::design_variable_quantity::DesignVariableQuantity;
use rspice_simulation_contract::drafts::{AcSetup, NoiseDraft};
use rspice_simulation_contract::small_signal_at::SmallSignalAt;
use rspice_simulation_contract::small_signal_sweep::VariableSweep;

/// The frequency every AC here runs at, where the 1 nF across the diode
/// already shares the node with the diode's own conductance.
const FREQUENCY: &str = "10k";

/// A diode fed from 1 V through `{rload}`, with 1 nF across it: the load sets
/// the diode's current, so each value has its own small-signal conductance and
/// an AC that reused one operating point would not follow it.
fn diode_load(rload: &str) -> RunTestHost {
    let mut state = empty_test();
    place(
        &mut state,
        ComponentType::VoltageSourceAc,
        "1",
        &["in", "0"],
    );
    state.model.schematic.document_mut_for_test().components[0].params = "dc=1".into();
    place(&mut state, ComponentType::Resistor, "{rload}", &["in", "a"]);
    place(&mut state, ComponentType::Diode, "DMOD", &["a", "0"]);
    place(&mut state, ComponentType::Capacitor, "1n", &["a", "0"]);
    place(&mut state, ComponentType::Ground, "", &["0"]);
    state
        .model
        .schematic
        .document_mut_for_test()
        .design_notes
        .push(
            DesignNote::new(
                9_003,
                Point::new(100, 400),
                DesignNoteKind::SpiceDirective,
                ".model DMOD D(Is=1e-14 N=1)",
            )
            .expect("a directive the netlist takes"),
        );
    let plan = state
        .model
        .sim_setup
        .stable_analysis_plan()
        .expect("a plan")
        .id();
    state
        .model
        .workspace
        .content
        .add_design_variable(
            plan,
            DesignVariable::new(
                "rload",
                rload,
                DesignVariableQuantity::Resistance,
                "",
                None,
                true,
            )
            .expect("a well-formed variable"),
        )
        .expect("the store takes the variable");
    state
}

/// An AC at `FREQUENCY` alone.
fn ac_at_frequency() -> AnalysisDraft {
    AnalysisDraft::Ac(AcSetup {
        fstart: FREQUENCY.into(),
        fstop: FREQUENCY.into(),
        points: "1".into(),
        sweep: 0,
        ..AcSetup::default()
    })
}

/// An AC swept over `sweep`.
fn ac_over(sweep: VariableSweep) -> AnalysisDraft {
    AnalysisDraft::Ac(AcSetup {
        over: Some(sweep),
        ..AcSetup::default()
    })
}

/// The load sweep: 500 to 2k ohm in four steps, at `FREQUENCY`.
fn load_sweep() -> VariableSweep {
    VariableSweep {
        start: "500".into(),
        stop: "2k".into(),
        points: "4".into(),
        frequency: FREQUENCY.into(),
        ..VariableSweep::of_variable("rload")
    }
}

/// V(a) of `result`, as its retained complex parts, sample by sample.
fn anode(result: &AnalysisResult) -> Vec<(f64, f64)> {
    let waveform = result
        .waveforms
        .iter()
        .find(|waveform| waveform.name.eq_ignore_ascii_case("|V(a)|"))
        .unwrap_or_else(|| panic!("|V(a)| in {}", result.label));
    let complex = waveform.complex.as_ref().expect("an AC result is complex");
    complex
        .real
        .read_whole()
        .unwrap()
        .iter()
        .copied()
        .zip(complex.imag.read_whole().unwrap().iter().copied())
        .collect()
}

fn ac_result(state: &mut RunTestHost) -> AnalysisResult {
    let run = run_generated_batch_in(state, SimulationRunLifecycle::Completed);
    let mut results = run
        .analyses
        .iter()
        .filter(|analysis| analysis.analysis_type == AnalysisType::Ac)
        .cloned()
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 1, "one AC result: {results:?}");
    results.remove(0)
}

/// What the run is refused for.
fn refusal(state: &mut RunTestHost) -> String {
    state.model.simulation.execution.run_intent = SimulationRunIntent::SimulateRunSet;
    state.sync_active_schematic_to_workspace();
    let error = SimulationController::new()
        .preflight_run_set(state)
        .expect_err("the run is refused");
    format!("{error:?}")
}

/// What the sheet of `analysis` names under its curves, and the unit.
fn swept_over(analysis: &AnalysisResult) -> (String, String) {
    let axis = analysis.sweep_axis();
    (axis.name, axis.unit)
}

#[test]
fn an_ac_over_a_design_variable_matches_the_same_ac_run_at_each_value() {
    let mut state = diode_load("1k");
    add(&mut state, ac_over(load_sweep()), None);
    let swept = ac_result(&mut state);

    let values = [500.0, 1000.0, 1500.0, 2000.0];
    let x = swept.waveforms[0].x.read_whole().unwrap();
    assert_eq!(&x[..], &values, "the result is laid out against the loads");
    assert_eq!(swept_over(&swept), ("rload".to_owned(), "".to_owned()));
    let swept = anode(&swept);
    assert_eq!(swept.len(), values.len());

    for (index, value) in ["500", "1k", "1.5k", "2k"].into_iter().enumerate() {
        let mut state = diode_load(value);
        add(&mut state, ac_at_frequency(), None);
        let [(real, imag)] = anode(&ac_result(&mut state))[..] else {
            panic!("one frequency");
        };
        let (swept_real, swept_imag) = swept[index];
        let scale = real.hypot(imag);
        assert!(
            (swept_real - real).abs() <= 1e-9 * scale && (swept_imag - imag).abs() <= 1e-9 * scale,
            "rload {value}: swept V(a) {swept_real} {swept_imag}j against {real} {imag}j"
        );
    }
    // Each value solved its own operating point. With rd = Vt/I and
    // I = (1 V - Vd)/rload, the gain rd/(rload + rd) is near Vt/(1 V - Vd),
    // which falls as a larger load lowers the diode's forward voltage.
    let gain = |(real, imag): (f64, f64)| real.hypot(imag);
    assert!(
        gain(swept[3]) < gain(swept[0]) * 0.95,
        "the gain falls as the load rises: {swept:?}"
    );
}

#[test]
fn an_ac_over_the_temperature_reads_against_degrees_and_moves_with_them() {
    let mut state = diode_load("1k");
    add(
        &mut state,
        ac_over(VariableSweep {
            start: "-40".into(),
            stop: "125".into(),
            points: "3".into(),
            frequency: FREQUENCY.into(),
            ..VariableSweep::temperature()
        }),
        None,
    );
    let swept = ac_result(&mut state);
    let x = swept.waveforms[0].x.read_whole().unwrap();
    assert_eq!(&x[..], &[-40.0, 42.5, 125.0]);
    assert_eq!(
        swept_over(&swept),
        ("Temperature".to_owned(), "°C".to_owned())
    );
    let gains = anode(&swept)
        .into_iter()
        .map(|(real, imag)| real.hypot(imag))
        .collect::<Vec<_>>();
    // A hotter diode has a larger saturation current and a larger thermal
    // voltage; at a fixed load its incremental resistance, and so the gain
    // across it, rises with temperature.
    assert!(
        gains.windows(2).all(|pair| pair[0] != pair[1]),
        "the gain moves with the temperature: {gains:?}"
    );
}

#[test]
fn a_noise_over_the_temperature_follows_the_thermal_noise_of_its_divider() {
    // R1 = R2 = 1k with 1 pF across R2: the output sees 500 ohm, whose
    // density is 4kT·500 at each temperature, rolled off by the 1 pF.
    let mut state = pvt::divider();
    add(
        &mut state,
        AnalysisDraft::Noise(NoiseDraft {
            output: "out".into(),
            input: "VDD".into(),
            over: Some(VariableSweep {
                start: "-40".into(),
                stop: "125".into(),
                points: "3".into(),
                frequency: "1k".into(),
                ..VariableSweep::temperature()
            }),
            ..NoiseDraft::default()
        }),
        None,
    );
    let run = run_generated_batch(state, SimulationRunLifecycle::Completed);
    let noise = run
        .analyses
        .iter()
        .find(|analysis| analysis.analysis_type == AnalysisType::Noise)
        .unwrap_or_else(|| panic!("a noise result in {:?}", run.analyses));
    assert_eq!(
        swept_over(&noise),
        ("Temperature".to_owned(), "°C".to_owned())
    );
    assert!(noise.noise_summary.is_none(), "one frequency has no band");
    let output = noise
        .waveforms
        .iter()
        .find(|waveform| waveform.name == "onoise")
        .expect("the output density");
    let temperatures = [-40.0, 42.5, 125.0];
    assert_eq!(&output.x.read_whole().unwrap()[..], &temperatures);
    let omega_tau = 2.0 * std::f64::consts::PI * 1e3 * 500.0 * 1e-12;
    for (celsius, density) in temperatures
        .into_iter()
        .zip(output.y.read_whole().unwrap().iter().copied())
    {
        let expected = 4.0 * rspice_core::constants::K_BOLTZMANN * (celsius + 273.15) * 500.0
            / (1.0 + omega_tau * omega_tau);
        assert!(
            (density / expected - 1.0).abs() < 1e-9,
            "{celsius} °C: {density} V²/Hz against 4kTR {expected}"
        );
    }
}

#[test]
fn a_sweep_over_a_variable_is_refused_with_its_reason() {
    let mut state = diode_load("1k");
    add(&mut state, ac_over(VariableSweep::of_variable("")), None);
    let error = refusal(&mut state);
    assert!(error.contains("choose the variable it sweeps"), "{error}");

    let mut state = diode_load("1k");
    add(
        &mut state,
        ac_over(VariableSweep {
            start: "-300".into(),
            ..VariableSweep::temperature()
        }),
        None,
    );
    let error = refusal(&mut state);
    assert!(error.contains("-300 °C is below absolute zero"), "{error}");

    let mut state = diode_load("1k");
    let mut draft = ac_over(load_sweep());
    if let AnalysisDraft::Ac(setup) = &mut draft {
        setup.at = SmallSignalAt::TransientTimes {
            transient: None,
            times: "1m".into(),
        };
    }
    add(&mut state, draft, None);
    let error = refusal(&mut state);
    assert!(
        error.contains("a sweep over a variable solves the operating point at each value"),
        "{error}"
    );
}
