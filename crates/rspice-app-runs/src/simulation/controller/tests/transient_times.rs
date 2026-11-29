//! A small-signal analysis run at times during a transient: one result per
//! time, named by its time, each linearized around the transient's state
//! there; and the refusals, each with its reason, that keep it from a state
//! it cannot read.

use super::transient_accuracy::{add, empty_test, place};
use crate::simulation::controller::SimulationController;
use crate::simulation::controller::SimulationRunIntent;
use crate::simulation::controller::test_execution::run_generated_batch_in;
use crate::simulation::controller::test_host::RunTestHost;
use crate::simulation::plan::AnalysisDraft;
use crate::state::{
    AnalysisResult, AnalysisType, ComponentType, DesignNote, DesignNoteKind, Point,
};
use rspice_results::number_format::fmt_si_significant;
use rspice_results::run::SimulationRunLifecycle;
use rspice_simulation_contract::drafts::{AcSetup, TranSetup};
use rspice_simulation_contract::small_signal_at::SmallSignalAt;

/// QSPICE64 (build Oct 27 2026), `.op` of the same circuit with V1 a DC
/// source at each level less 1 mV, at it, and plus 1 mV: V(a), in volts.
const QSPICE_ANODE: [(f64, [f64; 3]); 2] = [
    (
        1.0,
        [
            0.629_375_587_831_368_7,
            0.629_440_910_479_530_9,
            0.629_506_079_280_372_3,
        ],
    ),
    (
        3.0,
        [
            0.676_908_498_886_638_8,
            0.676_919_512_503_271_9,
            0.676_930_521_483_781_9,
        ],
    ),
];

/// When each level has held long enough to settle: 1 V from 0.1 ms, 3 V
/// from 1.1 ms, against a node that settles in microseconds.
const TIMES: [f64; 2] = [0.9e-3, 1.9e-3];

const R1: f64 = 1e3;
const C1: f64 = 1e-9;

/// A diode loaded through 1k, with 1 nF across it, driven to 1 V and then to
/// 3 V: the state at each time is the operating point at that level, which
/// the oracle solves directly.
fn diode_rc() -> RunTestHost {
    let mut state = empty_test();
    place(
        &mut state,
        ComponentType::VoltageSource,
        "PWL(0 0 0.1m 1 1m 1 1.1m 3) AC 1",
        &["in", "0"],
    );
    place(&mut state, ComponentType::Resistor, "1k", &["in", "a"]);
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
                9_002,
                Point::new(100, 400),
                DesignNoteKind::SpiceDirective,
                ".model DMOD D(Is=1e-14 N=1)",
            )
            .expect("a directive the netlist takes"),
        );
    state
}

fn transient() -> AnalysisDraft {
    AnalysisDraft::Transient(TranSetup {
        stop: "2m".into(),
        step: "1u".into(),
        start: "0".into(),
        ..TranSetup::default()
    })
}

/// An AC from 10 Hz to 1 MHz, a point a decade, at `at`.
fn ac(at: SmallSignalAt) -> AnalysisDraft {
    AnalysisDraft::Ac(AcSetup {
        fstart: "10".into(),
        fstop: "1meg".into(),
        points: "1".into(),
        sweep: 0,
        at,
        over: None,
    })
}

fn at_times(transient: crate::product::AnalysisInstanceId, times: &str) -> SmallSignalAt {
    SmallSignalAt::TransientTimes {
        transient: Some(transient),
        times: times.into(),
    }
}

/// |V(a)| of `result` at `frequency`, from its complex parts.
fn anode_gain(result: &AnalysisResult, frequency: f64) -> f64 {
    let waveform = result
        .waveforms
        .iter()
        .find(|waveform| waveform.name.eq_ignore_ascii_case("V(a)"))
        .unwrap_or_else(|| panic!("V(a) in {}", result.label));
    let x = waveform.x.read_whole().unwrap();
    let index = x
        .iter()
        .position(|f| (f / frequency - 1.0).abs() < 1e-9)
        .unwrap_or_else(|| panic!("{frequency} Hz in {x:?}"));
    let complex = waveform.complex.as_ref().expect("an AC result is complex");
    let real = complex.real.read_whole().unwrap()[index];
    let imag = complex.imag.read_whole().unwrap()[index];
    real.hypot(imag)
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

#[test]
fn an_ac_at_two_transient_times_matches_qspice_at_each_level() {
    let mut state = diode_rc();
    let tran = add(&mut state, transient(), None);
    let ac_id = add(&mut state, ac(at_times(tran, "0.9m 1.9m")), None);
    let name = state
        .model
        .sim_setup
        .stable_analysis_plan()
        .unwrap()
        .instance(ac_id)
        .unwrap()
        .display_name()
        .to_owned();
    let run = run_generated_batch_in(&mut state, SimulationRunLifecycle::Completed);
    let results = run
        .analyses
        .iter()
        .filter(|analysis| analysis.analysis_type == AnalysisType::Ac)
        .collect::<Vec<_>>();
    assert_eq!(results.len(), 2, "one AC result per time: {results:?}");
    for ((result, time_s), (level, [below, at, above])) in
        results.iter().zip(TIMES).zip(QSPICE_ANODE)
    {
        assert_eq!(
            result.label,
            format!("{name} at {}", fmt_si_significant(time_s, "s", 4))
        );
        let state_at = result
            .provenance
            .as_ref()
            .and_then(|provenance| provenance.transient_state())
            .expect("the result names its transient state");
        assert_eq!((state_at.parent, state_at.time_s), (tran, time_s));
        // The oracle's linearization at the level: its own small-signal
        // gain, the slope of its operating points, and the capacitor across
        // the diode's conductance that gain implies. The two agree to 3e-6
        // at 1 V (|V(a)| 0.06524555 against 0.06524572 at 10 Hz) and to
        // 1e-6 at 3 V (0.01101129 against 0.01101130).
        let slope = (above - below) / 2e-3;
        let expected = |frequency: f64| {
            let omega = 2.0 * std::f64::consts::PI * frequency;
            1.0 / (1.0 / slope).hypot(omega * R1 * C1)
        };
        for frequency in [10.0, 1e6] {
            let gain = anode_gain(result, frequency);
            assert!(
                (gain / expected(frequency) - 1.0).abs() < 2e-5,
                "{level} V at {frequency} Hz: |V(a)| {gain} against QSPICE {} \
                 (V(a) {at})",
                expected(frequency)
            );
        }
    }
}

#[test]
fn a_time_past_the_transients_stop_is_refused_with_its_reason() {
    let mut state = diode_rc();
    let tran = add(&mut state, transient(), None);
    add(&mut state, ac(at_times(tran, "0.9m 2.5m")), None);
    let error = refusal(&mut state);
    assert!(
        error.contains("2.5 ms is past") && error.contains("stop time of 2 ms"),
        "{error}"
    );
}

#[test]
fn a_transient_the_run_does_not_solve_or_one_not_chosen_is_refused_with_its_reason() {
    let mut state = diode_rc();
    let tran = add(&mut state, transient(), None);
    state
        .model
        .sim_setup
        .analysis_plan
        .as_mut()
        .unwrap()
        .set_enabled(tran, false)
        .unwrap();
    add(&mut state, ac(at_times(tran, "0.9m")), None);
    let error = refusal(&mut state);
    assert!(
        error.contains("the transient it runs at is not enabled"),
        "{error}"
    );

    let mut state = diode_rc();
    add(&mut state, transient(), None);
    add(
        &mut state,
        ac(SmallSignalAt::TransientTimes {
            transient: None,
            times: "0.9m".into(),
        }),
        None,
    );
    let error = refusal(&mut state);
    assert!(
        error.contains("choose the transient whose times it runs at"),
        "{error}"
    );
}

#[test]
fn a_dc_sensitivity_at_transient_times_is_refused_with_its_reason() {
    let mut state = diode_rc();
    let tran = add(&mut state, transient(), None);
    let mut sensitivity =
        AnalysisDraft::for_kind(crate::simulation::plan::AnalysisKind::Sensitivity);
    if let AnalysisDraft::Sensitivity(draft) = &mut sensitivity {
        draft.sens_type_idx = 0;
        draft.at = at_times(tran, "0.9m");
    }
    add(&mut state, sensitivity, None);
    let error = refusal(&mut state);
    assert!(
        error.contains("a DC sensitivity runs at its operating point"),
        "{error}"
    );
}
