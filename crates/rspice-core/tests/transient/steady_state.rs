//! `.TRAN ... STEADY`: a switching circuit runs until it reaches its periodic steady state, and
//! the cycle at the detection edge is checked against the same circuit run far past it.

use rspice_core::engine::{Engine, SimulationConfig, TransientResult, TransientSteadyState};
use rspice_core::netlist::Netlist;

fn run(deck: &str, tstop: f64, max_step: f64) -> TransientResult {
    let netlist = Netlist::parse(deck).expect("deck parses");
    Engine::new(SimulationConfig::default())
        .run_tran(&netlist, tstop, max_step)
        .expect("transient solves")
}

fn steady(result: &TransientResult) -> &TransientSteadyState {
    result
        .steady_state
        .as_ref()
        .expect("a steady-state run reports what it found")
}

fn node(result: &TransientResult, name: &str) -> usize {
    result
        .node_names
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("node {name} present"))
}

/// `values` at `time`, linearly interpolated between the points either side.
fn at(time: &[f64], values: &[f64], when: f64) -> f64 {
    let after = time.partition_point(|&t| t < when).min(time.len() - 1);
    if after == 0 || time[after] == when {
        return values[after];
    }
    let (t0, t1) = (time[after - 1], time[after]);
    let fraction = (when - t0) / (t1 - t0);
    values[after - 1] + fraction * (values[after] - values[after - 1])
}

/// How far the cycle of `name` that starts at `start` in `near` lies from the cycle that starts
/// at `far_start` in `far`, as a fraction of the far cycle's swing: the largest difference at
/// any of a few hundred phases.
fn cycle_difference(
    (near, start): (&TransientResult, f64),
    (far, far_start): (&TransientResult, f64),
    period: f64,
    name: &str,
) -> f64 {
    let (near_values, far_values) = (
        &near.voltages[node(near, name)],
        &far.voltages[node(far, name)],
    );
    let phases: Vec<f64> = (0..=400).map(|k| period * f64::from(k) / 400.0).collect();
    let far_cycle: Vec<f64> = phases
        .iter()
        .map(|phase| at(&far.time, far_values, far_start + phase))
        .collect();
    let swing = far_cycle.iter().copied().fold(f64::NEG_INFINITY, f64::max)
        - far_cycle.iter().copied().fold(f64::INFINITY, f64::min);
    let largest = phases
        .iter()
        .zip(&far_cycle)
        .map(|(phase, far_value)| (at(&near.time, near_values, start + phase) - far_value).abs())
        .fold(0.0, f64::max);
    largest / swing
}

/// The time of the rising crossing of `values`' mid level nearest `when`.
fn rising_crossing_near(time: &[f64], values: &[f64], when: f64) -> f64 {
    let low = values.iter().copied().fold(f64::INFINITY, f64::min);
    let high = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let level = 0.5 * (low + high);
    (1..values.len())
        .filter(|&index| values[index - 1] < level && values[index] >= level)
        .map(|index| {
            let (v0, v1) = (values[index - 1], values[index]);
            let (t0, t1) = (time[index - 1], time[index]);
            t0 + (level - v0) / (v1 - v0) * (t1 - t0)
        })
        .min_by(|a, b| (a - when).abs().total_cmp(&(b - when).abs()))
        .expect("the clock node crosses its mid level")
}

/// Run `deck` with `.TRAN ... STEADY`, then the same deck without it to far past the detection
/// edge, and return what the steady run found, and how far its first window cycle at `probe`
/// lies from the far one. A circuit that clocks itself has no phase to keep, so its two cycles
/// are each taken from the rising crossing of `clock` nearest where they are due.
fn against_far_future(
    deck: &str,
    (tstop, max_step): (f64, f64),
    probe: &str,
    clock: Option<&str>,
) -> (TransientSteadyState, f64) {
    let near = run(deck, tstop, max_step);
    let found = steady(&near).clone();
    let detected = found.detected_at.expect("steady state found");
    let period = found.period.expect("a clock period");
    let (start, _) = found.window.expect("a steady-state window");
    // The far run goes on for as long again as the circuit took to settle, and for a hundred
    // cycles at least.
    let far_cycles = (detected / period).ceil().max(100.0);
    let far_start = start + far_cycles * period;
    let far = run(
        &deck.replace(" steady", ""),
        far_start + 2.0 * period,
        max_step,
    );
    let (start, far_start) = match clock {
        Some(clock) => (
            rising_crossing_near(&near.time, &near.voltages[node(&near, clock)], start),
            rising_crossing_near(&far.time, &far.voltages[node(&far, clock)], far_start),
        ),
        None => (start, far_start),
    };
    let difference = cycle_difference((&near, start), (&far, far_start), period, probe);
    (found, difference)
}

const CCM_BUCK: &str = "\
* ccm buck, 500 kHz, 12 V to about 6 V into 1 ohm
vin in 0 12
vg g 0 pulse(0 5 0 10n 10n 0.99u 2u)
s1 in sw g 0 swm
d1 0 sw dmod
l1 sw out 10u
c1 out 0 10u
rload out 0 1
.model swm sw(ron=0.01 roff=1meg vt=2.5)
.model dmod d(is=1e-9 rs=0.01)
.tran 0 2m steady
.end
";

#[test]
fn a_ccm_buck_is_found_steady_and_its_window_cycle_matches_the_far_future() {
    let (found, difference) = against_far_future(CCM_BUCK, (2e-3, 50e-9), "out", None);
    assert!(found.warning.is_none(), "{:?}", found.warning);
    assert!(difference < 1e-3, "difference {difference}");
}

const DCM_BUCK: &str = "\
* dcm buck: the inductor current falls to zero before each cycle ends
vin in 0 12
vg g 0 pulse(0 5 0 10n 10n 0.39u 2u)
s1 in sw g 0 swm
d1 0 sw dmod
l1 sw out 4.7u
c1 out 0 2u
rload out 0 50
.model swm sw(ron=0.01 roff=1meg vt=2.5)
.model dmod d(is=1e-9 rs=0.01)
.tran 0 3m steady
.end
";

#[test]
fn a_dcm_buck_is_found_steady() {
    let (found, difference) = against_far_future(DCM_BUCK, (3e-3, 50e-9), "out", None);
    assert!(found.warning.is_none(), "{:?}", found.warning);
    assert!(difference < 1e-3, "difference {difference}");
}

const BOOST: &str = "\
* boost, 500 kHz, 5 V to about 10 V
vin in 0 5
vg g 0 pulse(0 5 0 10n 10n 0.99u 2u)
l1 in sw 2.2u
s1 sw 0 g 0 swm
d1 sw out dmod
c1 out 0 4.7u
rload out 0 4
.model swm sw(ron=0.01 roff=1meg vt=2.5)
.model dmod d(is=1e-9 rs=0.01)
.tran 0 2m steady
.end
";

#[test]
fn a_boost_is_found_steady() {
    let (found, difference) = against_far_future(BOOST, (2e-3, 50e-9), "out", None);
    assert!(found.warning.is_none(), "{:?}", found.warning);
    assert!(difference < 1e-3, "difference {difference}");
}

const FLYBACK: &str = "\
* flyback with coupled windings, 200 kHz
vin in 0 12
vg g 0 pulse(0 5 0 10n 10n 1.49u 5u)
lp in drain 20u
ls 0 sec 20u
k1 lp ls 0.98
s1 drain 0 g 0 swm
rsn drain snub 50
csn snub 0 1n
d1 sec out dmod
c1 out 0 22u
rload out 0 10
.model swm sw(ron=0.01 roff=1meg vt=2.5)
.model dmod d(is=1e-9 rs=0.01)
.tran 0 4m steady
.end
";

#[test]
fn a_flyback_with_coupled_windings_is_found_steady() {
    let (found, difference) = against_far_future(FLYBACK, (4e-3, 100e-9), "out", None);
    assert!(found.warning.is_none(), "{:?}", found.warning);
    assert!(difference < 1e-3, "difference {difference}");
}

const SOFT_START_BUCK: &str = "\
* voltage-mode buck closing its loop on a soft-start reference
vin in 0 12
vref ref 0 pwl(0 0 200u 5)
vramp ramp 0 pulse(0 1 0 1.98u 10n 10n 2u)
gerr 0 ea ref out 0.2m
rea ea 0 1meg
rz ea z 20k
cz z 0 2n
s1 in sw ea ramp swm
d1 0 sw dmod
l1 sw out 10u
c1 out 0 10u
rload out 0 2
.model swm sw(ron=0.01 roff=1meg vt=0)
.model dmod d(is=1e-9 rs=0.01)
.tran 0 3m steady
.end
";

#[test]
fn a_closed_loop_buck_with_a_soft_start_is_found_steady_after_its_ramp() {
    let (found, difference) = against_far_future(SOFT_START_BUCK, (3e-3, 50e-9), "out", None);
    assert!(found.warning.is_none(), "{:?}", found.warning);
    assert!(found.detected_at.expect("found") > 200e-6);
    assert!(difference < 1e-3, "difference {difference}");
}

const HYSTERETIC_BUCK: &str = "\
* hysteretic buck: it clocks itself, so the switching node clocks the run
vin in 0 12
vref ref 0 5
s1 in sw ref fb swm
d1 0 sw dmod
l1 sw out 10u
c1 out x 10u
resr x 0 0.05
rload out 0 5
rf out fb 1
.model swm sw(ron=0.01 roff=1meg vt=0 vh=0.05)
.model dmod d(is=1e-9 rs=0.01)
.options ststnode=sw
.tran 0 3m uic steady
.end
";

#[test]
fn a_hysteretic_buck_is_clocked_by_its_switching_node() {
    // A circuit that clocks itself switches where its steps find the comparator's crossing,
    // so its cycles repeat to within a step: short steps let them repeat within SSTOL.
    let (found, difference) = against_far_future(HYSTERETIC_BUCK, (3e-3, 10e-9), "out", Some("sw"));
    assert_eq!(
        found.clock,
        rspice_core::engine::SteadyStateClock::Node("sw".to_owned())
    );
    assert!(found.warning.is_none(), "{:?}", found.warning);
    assert!(difference < 1e-3, "difference {difference}");
}

const PULSE_SKIPPING_BUCK: &str = "\
* light-load buck that skips pulses: the clock reaches the switch only while the output is low
vin in 0 12
vclk clk 0 pulse(0 5 0 10n 10n 0.49u 2u)
vref ref 0 5
s2 clk g ref out swen
rg g 0 1k
s1 in sw g 0 swm
d1 0 sw dmod
l1 sw out 10u
c1 out 0 10u
rload out 0 100
.model swen sw(ron=1 roff=1g vt=0 vh=0.05)
.model swm sw(ron=0.01 roff=1meg vt=2.5)
.model dmod d(is=1e-9 rs=0.01)
.tran 0 2m steady
.end
";

#[test]
fn a_buck_that_skips_pulses_is_never_called_steady() {
    let result = run(PULSE_SKIPPING_BUCK, 2e-3, 50e-9);
    let found = steady(&result);
    assert_eq!(found.detected_at, None);
    assert!(
        found
            .warning
            .as_deref()
            .is_some_and(|warning| warning.contains("stop time"))
    );
    // A run that found no steady state keeps every point.
    assert_eq!(result.time.first().copied(), Some(0.0));
    assert!(
        result
            .time
            .last()
            .is_some_and(|&last| (last - 2e-3).abs() < 1e-12)
    );
}

#[test]
fn nodiscard_keeps_the_start_up_and_the_window_still_ends_on_a_clock_edge() {
    let result = run(
        &CCM_BUCK.replace(" steady", " steady nodiscard"),
        2e-3,
        50e-9,
    );
    let found = steady(&result);
    let (start, end) = found.window.expect("a window");
    assert!(!found.discarded_startup);
    assert_eq!(result.time.first().copied(), Some(0.0));
    let period = found.period.expect("a period");
    assert!(
        (((end - start) / period) - 10.0).abs() < 1e-6,
        "{start} {end}"
    );
    assert!(
        result
            .time
            .last()
            .is_some_and(|&last| (last - end).abs() < 1e-12)
    );
}

#[test]
fn the_window_holds_ststclocks_cycles_and_nothing_before_it() {
    let deck = CCM_BUCK.replace(".tran", ".options ststclocks=4\n.tran");
    let result = run(&deck, 2e-3, 50e-9);
    let found = steady(&result);
    let (start, end) = found.window.expect("a window");
    let period = found.period.expect("a period");
    assert!(found.discarded_startup);
    assert!(
        (((end - start) / period) - 4.0).abs() < 1e-6,
        "{start} {end}"
    );
    assert_eq!(result.time.first().copied(), Some(start));
    assert!(result.step_sizes.first().is_some_and(|&step| step == 0.0));
    let out = &result.voltages[node(&result, "out")];
    assert_eq!(out.len(), result.time.len());
    // The shell a store keeps beside its rows carries the report.
    let shell = rspice_core::engine::decode_transient_shell(
        &rspice_core::engine::encode_transient_shell(&result),
    )
    .expect("the shell decodes");
    assert_eq!(shell.steady_state.as_ref(), Some(found));
}

#[test]
fn a_run_into_a_sink_keeps_the_same_window_as_one_in_memory() {
    let netlist = Netlist::parse(CCM_BUCK).expect("deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let memory = engine
        .run_tran(&netlist, 2e-3, 50e-9)
        .expect("transient solves");
    let mut sink = rspice_core::result_sink::VecSink::new();
    let sunk = engine
        .run_tran_into_sink_with_startup_mode_and_abort(
            &netlist,
            2e-3,
            50e-9,
            rspice_core::engine::TransientStartupMode::OperatingPoint,
            &rspice_core::NoAbort,
            &mut sink,
        )
        .expect("transient solves");
    assert_eq!(sunk.result.steady_state, memory.steady_state);
    assert_eq!(sink.x(), memory.time.as_slice());
}

#[test]
fn an_advanced_source_counts_distinct_cycles_for_steady_state_and_energy() {
    let period = 2.0_f64.powi(-20);
    let simulate = |cycles: f64, stop: f64, analysis: &str, load: &str| {
        let stop = stop * period;
        let step = period / 64.0;
        let edge = period / 32.0;
        let width = period * 0.46875;
        let delay = cycles * period;
        run(
            &format!(
                "advanced source\nV1 ck 0 PULSE(0 1 {delay} {edge} {edge} {width} {period})\n\
                 R1 ck out 1k\nR2 out 0 1k\n{load}\n.tran {step} {stop} {analysis}\n.end"
            ),
            stop,
            step,
        )
    };
    for cycles in [0.0, -2.0_f64.powi(54)] {
        // The capacitor is still charging. Counting the same edge at
        // zero several times would incorrectly certify convergence.
        let charging = simulate(cycles, 50.0, "steady", "C1 out 0 100n");
        assert_eq!(steady(&charging).detected_at, None);
        let settled = simulate(cycles, 20.0, "steady", "*");
        assert_eq!(steady(&settled).detected_at, Some(4.0 * period));
        let measured = simulate(cycles, 13.25, "", ".options EFFINPUT=V1 EFFLOAD=R2");
        let report = measured.energy.unwrap().report.unwrap();
        assert_eq!(report.window, (12.0 * period, 13.0 * period));
    }
}

#[test]
fn a_node_clock_waits_for_delayed_periodic_drives() {
    let result = run(
        "delayed second clock\nVclk ck 0 PULSE(0 1 0 10n 10n 480n 1u)\nRck ck 0 1k\n\
         Vin in 0 PULSE(0 1 30u 10n 10n 480n 1u)\nRin in 0 1k\n\
         .options STSTNODE=ck\n.tran 20n 60u steady\n.end",
        60e-6,
        20e-9,
    );
    let detected = steady(&result)
        .detected_at
        .expect("clock reached steady state");
    assert!(detected >= 30e-6, "detected at {detected}");
    assert!(
        result.voltages[node(&result, "in")]
            .iter()
            .any(|&voltage| voltage > 0.9)
    );
}

#[test]
fn steady_state_waits_for_the_last_finite_exponential_onset() {
    // The last onset may be the rise, the only edge or the final fall
    // of a counted train.
    for (profile, timing) in [
        ("rspice", "30u .1u 1u .2u"),
        ("rspice", "30u .1u"),
        ("qspice", "10u .1u .5u .2u 5u 5"),
        ("ltspice", "10u .1u 10.5u .2u 5u 5"),
    ] {
        let result = run(
            &format!(
                "late exponential\n.options rspice_dialect={profile}\nVclk ck 0 PULSE(0 1 0 10n 10n 480n 1u)\nRck ck 0 1k\n\
                 Vin in 0 EXP(0 1 {timing})\nRin in 0 1k\n.tran 20n 60u steady\n.end"
            ),
            60e-6,
            20e-9,
        );
        let detected = steady(&result).detected_at.expect("settled by 60 us");
        assert!(detected >= 30e-6, "{timing} detected at {detected}");
    }
}

#[test]
fn steady_state_waits_for_the_played_table_to_activate() {
    use rspice_core::SpiceDialect;
    use rspice_core::device::pwl_file::{register_table, unregister_table};

    let path = "rspice-steady-advanced-table.csv";
    register_table(
        path,
        std::sync::Arc::from(&b"0 0.25\n0.5 0.75\n1 0.25\n"[..]),
    );
    for repeat in ["", "R=0"] {
        let netlist = Netlist::parse(&format!(
            "delayed table\nVclk ck 0 PULSE(0 1 0 10n 10n 480n 1u)\nRck ck 0 1k\n\
             Vin in 0 PWL(FILE='{path}' TSCALE=1u TOFFSET=-60u TD=30u {repeat})\n\
             Rin in 0 1k\n.tran 20n 60u steady\n.end"
        ))
        .unwrap();
        for profile in [SpiceDialect::BestAvailable, SpiceDialect::Xyce] {
            let engine = Engine::new(SimulationConfig::default().with_spice_dialect(profile));
            let result = engine.run_tran(&netlist, 60e-6, 20e-9).unwrap();
            let detected = steady(&result)
                .detected_at
                .expect("clock reached steady state");
            // Only Xyce holds zero to TD, even for an advanced table.
            assert_eq!(
                detected >= 30e-6,
                profile == SpiceDialect::Xyce,
                "{profile:?} {repeat} t={detected}"
            );
            let input = &result.voltages[node(&result, "in")];
            assert!(input.iter().any(|&voltage| voltage >= 0.24));
        }
    }
    unregister_table(path);
}

#[test]
fn a_steady_run_with_nothing_to_count_cycles_by_is_refused_before_it_solves() {
    let deck = "\
* an rc with a dc source has no clock
v1 in 0 5
r1 in out 1k
c1 out 0 1u
.tran 0 1m steady
.end
";
    let refusal = |deck: &str| {
        let netlist = Netlist::parse(deck).expect("deck parses");
        Engine::new(SimulationConfig::default())
            .run_tran(&netlist, 1e-3, 1e-6)
            .expect_err("refused")
            .to_string()
    };
    let error = refusal(deck);
    assert!(error.contains("STSTNODE"), "{error}");
    let error = refusal(&deck.replace("v1 in 0 5", "v1 in 0 trnoise(1m 1u 0 0)"));
    assert!(error.contains("never repeats"), "{error}");
    let error = refusal(&deck.replace(".tran", ".options ststnode=nowhere\n.tran"));
    assert!(error.contains("nowhere"), "{error}");
}
