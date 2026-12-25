//! Tian-method loop-gain validation against closed-form feedback loops.
//!
//! Three analytic gates:
//! 1. A single-pole inverting loop has T(f) = A/(1 + j f/fp) exactly, with
//!    closed-form phase margin and crossover.
//! 2. The same loop probed with reversed orientation, and probed in the
//!    grounded return leg, must give the same loop gain (Tian is
//!    orientation-independent).
//! 3. A break point loaded comparably from both sides: Tian must still match
//!    the return ratio while plain single voltage injection — measured with
//!    the same engine — is off by tens of percent.

use num_complex::Complex64;
use rspice_core::Value;
use rspice_core::analysis::stb::StbConfig;
use rspice_core::engine::{Engine, SimulationConfig, StbAnalysisResult};
use rspice_core::netlist::Netlist;
use std::f64::consts::PI;

fn run_stb(deck: &str, probe: &str, start: Value, stop: Value, ppd: usize) -> StbAnalysisResult {
    let netlist = Netlist::parse(deck).expect("deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let config = StbConfig::new()
        .with_sweep(start, stop, ppd)
        .with_probe(probe)
        .with_nyquist(true);
    engine.run_stb(&netlist, config).expect("STB completes")
}

const A0: f64 = 1000.0;
const FP: f64 = 1.0e3;

/// Single-pole inverting loop with the probe at the amplifier output.
/// C = 1/(2*pi*1k*1kHz) puts the pole exactly at 1 kHz.
const SINGLE_POLE: &str = "\
* single-pole inverting loop
e1 eo 0 ctrl 0 -1000
vprobe eo x 0
r1 x ctrl 1k
c1 ctrl 0 159.154943091895n
.end
";

fn single_pole_t(f: Value) -> Complex64 {
    Complex64::new(A0, 0.0) / Complex64::new(1.0, f / FP)
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn single_pole_loop_gain_matches_the_closed_form() {
    let analysis = run_stb(SINGLE_POLE, "vprobe", 10.0, 1.0e7, 20);

    for (&f, &t) in analysis.frequencies.iter().zip(&analysis.loop_gains) {
        let expected = single_pole_t(f);
        assert!(
            (t - expected).norm() < 5e-3 * expected.norm(),
            "loop gain at {f:.3e} Hz: got {t}, want {expected}"
        );
    }

    let margins = &analysis.result.margins;

    // DC gain: 60 dB.
    assert!(
        (margins.dc_gain_db().unwrap() - 60.0).abs() < 0.05,
        "DC loop gain must be 60 dB, got {}",
        margins.dc_gain_db().unwrap()
    );

    // Unity crossover at fp*sqrt(A^2 - 1), phase margin 180 - atan(fu/fp).
    let fu_expected = FP * (A0 * A0 - 1.0).sqrt();
    assert!(
        (margins.phase_margin.unwrap().frequency - fu_expected).abs() < 0.02 * fu_expected,
        "crossover must sit at {fu_expected:.4e} Hz, got {:.4e}",
        margins.phase_margin.unwrap().frequency
    );
    let pm_expected = 180.0 - (fu_expected / FP).atan() * 180.0 / PI;
    assert!(
        (margins.phase_margin.unwrap().value - pm_expected).abs() < 0.5,
        "phase margin must be {pm_expected:.2} deg, got {:.2}",
        margins.phase_margin.unwrap().value
    );

    // No negative-real crossing is observed in the finite sweep.
    assert_eq!(margins.gain_margin, None);
}

/// `LOOPGAIN=TRANSMISSION` reports -T, whose phase starts near 180 degrees
/// around this negative-feedback loop and reads as the phase margin at unity
/// gain; the margins are the same numbers as the return ratio's.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn the_loop_transmission_is_the_return_ratio_negated_with_the_same_margins() {
    let run = |form: &str| {
        let netlist = Netlist::parse(&SINGLE_POLE.replace(
            ".end",
            &format!(".stb dec 20 10 1e7 probe=vprobe{form}\n.end"),
        ))
        .expect("deck parses");
        let card = netlist
            .analyses
            .iter()
            .find(|analysis| matches!(analysis, rspice_core::netlist::AnalysisCommand::Stb { .. }))
            .expect("the card parses");
        Engine::new(SimulationConfig::default())
            .run_stb(&netlist, StbConfig::try_from(card).expect("the card maps"))
            .expect("STB completes")
    };
    let ratio = run("");
    let transmission = run(" loopgain=transmission");
    assert_eq!(ratio.frequencies, transmission.frequencies);
    for (&t, &l) in ratio.loop_gains.iter().zip(&transmission.loop_gains) {
        assert_eq!(l, -t);
    }
    for (t, l) in ratio
        .result
        .bode_points
        .iter()
        .zip(&transmission.result.bode_points)
    {
        assert_eq!(l.loop_gain, -t.loop_gain);
        assert_eq!(l.magnitude_db, t.magnitude_db);
        let turn = (l.phase_deg.unwrap() - t.phase_deg.unwrap()).rem_euclid(360.0);
        assert!((turn - 180.0).abs() < 1e-9, "the phases differ by {turn}");
    }
    assert!(transmission.result.loop_transmission && !ratio.result.loop_transmission);
    for (t, l) in ratio
        .result
        .nyquist_points
        .iter()
        .zip(&transmission.result.nyquist_points)
    {
        assert_eq!((l.real, l.imag), (-t.real, -t.imag));
    }
    let first = transmission.result.bode_points[0].phase_deg.unwrap();
    assert!(
        (first - 180.0).abs() < 1.0,
        "the phase starts near 180 degrees: {first}"
    );
    let (ratio_margins, margins) = (&ratio.result.margins, &transmission.result.margins);
    assert_eq!(margins.phase_margin, ratio_margins.phase_margin);
    assert_eq!(margins.gain_margin, ratio_margins.gain_margin);
    // Spectre reads the phase margin as the loop gain's phase at unity gain.
    let crossover = margins.phase_margin.unwrap();
    let at_crossover = transmission
        .result
        .bode_points
        .iter()
        .min_by(|a, b| {
            (a.frequency - crossover.frequency)
                .abs()
                .total_cmp(&(b.frequency - crossover.frequency).abs())
        })
        .and_then(|point| point.phase_deg)
        .unwrap();
    assert!(
        (at_crossover - crossover.value).abs() < 2.0,
        "phase {at_crossover} at unity gain against margin {}",
        crossover.value
    );
}

/// Reversing the probe must not change the Tian loop gain.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn loop_gain_is_independent_of_probe_orientation() {
    let reversed = "\
* single-pole inverting loop, probe reversed
e1 eo 0 ctrl 0 -1000
vprobe x eo 0
r1 x ctrl 1k
c1 ctrl 0 159.154943091895n
.end
";
    let analysis = run_stb(reversed, "vprobe", 10.0, 1.0e7, 10);
    for (&f, &t) in analysis.frequencies.iter().zip(&analysis.loop_gains) {
        let expected = single_pole_t(f);
        assert!(
            (t - expected).norm() < 5e-3 * expected.norm(),
            "orientation-independent loop gain at {f:.3e} Hz: got {t}, want {expected}"
        );
    }
}

/// A probe with a grounded terminal cannot measure loop transmission: the
/// 0 V probe shorts the current injection to the reference, so the second
/// Tian experiment carries no information and T degenerates to 0 for any
/// circuit — silently reporting "no feedback" for a live loop. That must be
/// a hard error pointing at the signal path, not a number.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn grounded_probe_terminal_is_rejected() {
    let grounded_leg = "\
* probe tied to the reference node
e1 eo eneg ctrl 0 -1000
vprobe 0 eneg 0
r1 eo ctrl 1k
c1 ctrl 0 159.154943091895n
.end
";
    let netlist = Netlist::parse(grounded_leg).expect("deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let config = StbConfig::new()
        .with_sweep(10.0, 1.0e6, 10)
        .with_probe("vprobe");

    let err = engine
        .run_stb(&netlist, config)
        .expect_err("grounded probe terminal must be rejected");
    let message = err.to_string();
    assert!(
        message.contains("grounded terminal"),
        "error must explain the grounded-terminal restriction, got: {message}"
    );
}

#[test]
fn probe_that_names_no_voltage_source_is_rejected() {
    let netlist = Netlist::parse(
        "* single-pole loop\nE1 eo 0 ctrl 0 -1000\nVPROBE eo x 0\nR1 x ctrl 1k\nC1 ctrl 0 159.154943091895n\n\
         .stb dec 20 10 10meg probe=VPROBE\n.end\n",
    )
    .expect("deck parses");
    let config = StbConfig::new()
        .with_sweep(10.0, 1.0e7, 20)
        .with_probe("MISSING");
    let message = Engine::new(SimulationConfig::default())
        .run_stb(&netlist, config)
        .expect_err("an absent probe must not be measured")
        .to_string();
    assert!(
        message.contains("not a voltage source"),
        "error must name the probe contract, got: {message}"
    );
}

const A2: f64 = 200.0;
const RO: f64 = 10.0e3;
const RF: f64 = 10.0e3;
const RG: f64 = 10.0e3;
const CG: f64 = 10.0e-9;

/// Loaded break: 10k output resistance on one side, a 10k/10k divider with a
/// pole on the other, so the impedances facing the probe are comparable.
const LOADED_BREAK: &str = "\
* loaded feedback divider behind output resistance
e1 eo 0 ctrl 0 -200
ro eo out 10k
vprobe out fbtop 0
rf fbtop ctrl 10k
rg ctrl 0 10k
cg ctrl 0 10n
.end
";

/// Return ratio of the controlled source: T = A*Zg/(Ro + Rf + Zg) with
/// Zg = Rg || 1/(j w C). Single loop, so this is the loop gain at any break
/// in the path.
fn loaded_break_t(f: Value) -> Complex64 {
    let zg = Complex64::new(RG, 0.0) / Complex64::new(1.0, 2.0 * PI * f * RG * CG);
    Complex64::new(A2, 0.0) * zg / (Complex64::new(RO + RF, 0.0) + zg)
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn loaded_break_matches_the_return_ratio_where_single_injection_fails() {
    let analysis = run_stb(LOADED_BREAK, "vprobe", 10.0, 1.0e6, 20);

    for (&f, &t) in analysis.frequencies.iter().zip(&analysis.loop_gains) {
        let expected = loaded_break_t(f);
        assert!(
            (t - expected).norm() < 5e-3 * expected.norm(),
            "Tian loop gain at {f:.3e} Hz: got {t}, want {expected}"
        );
    }

    // Plain single voltage injection at the same break, measured with the
    // same engine: drive the probe source with AC 1 and form -V(out)/V(fbtop).
    // Analytically this returns A*Zg/(Rf + Zg) + Ro/(Rf + Zg) — the divider
    // unloaded by Ro plus a direct loading term — which at low frequency is
    // ~101 against the true ~66.7.
    let naive_deck = LOADED_BREAK.replace("vprobe out fbtop 0", "vprobe out fbtop 0 ac 1");
    let netlist = Netlist::parse(&naive_deck).expect("naive deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let ac = engine.run_ac(&netlist, &[10.0]).expect("AC completes");
    let names = &ac[0].node_names;
    let out_idx = names
        .iter()
        .position(|n| n.eq_ignore_ascii_case("out"))
        .expect("out node");
    let fbtop_idx = names
        .iter()
        .position(|n| n.eq_ignore_ascii_case("fbtop"))
        .expect("fbtop node");
    let t_naive = -ac[0].voltages[out_idx] / ac[0].voltages[fbtop_idx];

    let t_true = loaded_break_t(10.0);
    let naive_error = (t_naive - t_true).norm() / t_true.norm();
    assert!(
        naive_error > 0.3,
        "single voltage injection must be visibly wrong at this break \
         (got {t_naive}, true {t_true}, error {naive_error:.3})"
    );

    let tian_at_10 = analysis.loop_gains[0];
    let tian_error = (tian_at_10 - t_true).norm() / t_true.norm();
    assert!(
        tian_error < 5e-3,
        "Tian must match the return ratio where single injection fails \
         (got {tian_at_10}, true {t_true}, error {tian_error:.5})"
    );
}

/// The `.STB` netlist card drives the same analysis from deck text: the
/// card parses into `AnalysisCommand::Stb`, and mapping it to a config the
/// way the CLI does reproduces the closed-form loop gain.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn stb_card_parses_and_drives_the_same_loop_gain() {
    use rspice_core::analysis::stb::StbSweepType;
    use rspice_core::netlist::{AnalysisCommand, FreqVariation};

    let deck = "\
* single-pole loop carrying its own .stb card
e1 eo 0 ctrl 0 -1000
vprobe eo x 0
r1 x ctrl 1k
c1 ctrl 0 159.154943091895n
.stb dec 20 10 10meg probe=vprobe
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let card = netlist
        .analyses
        .iter()
        .find(|analysis| matches!(analysis, AnalysisCommand::Stb { .. }))
        .expect(".stb card parses into an analysis");

    let AnalysisCommand::Stb {
        variation,
        points,
        start_freq,
        stop_freq,
        probe,
        compute_nyquist,
        pair: None,
        carrier: rspice_core::netlist::StbCarrier::OperatingPoint,
        loop_gain: rspice_core::netlist::StbLoopGain::ReturnRatio,
    } = card
    else {
        unreachable!("the card was selected by its variant");
    };
    assert_eq!(*variation, FreqVariation::Dec);
    assert_eq!(*points, 20);
    assert!((start_freq - 10.0).abs() < 1e-12);
    assert!((stop_freq - 10.0e6).abs() < 1e-3);
    assert!(
        probe.eq_ignore_ascii_case("vprobe"),
        "probe name survives parsing: {probe}"
    );
    assert!(*compute_nyquist, "an unauthored contour switch is on");

    // Map card -> config exactly the way every surface now does.
    let config = StbConfig::try_from(card).expect("the card is a configuration");
    assert_eq!(config.sweep_type, StbSweepType::Decade);
    let engine = Engine::new(SimulationConfig::default());
    let analysis = engine.run_stb(&netlist, config).expect("STB completes");

    for (&f, &t) in analysis.frequencies.iter().zip(&analysis.loop_gains) {
        let expected = single_pole_t(f);
        assert!(
            (t - expected).norm() < 5e-3 * expected.norm(),
            "card-driven loop gain at {f:.3e} Hz: got {t}, want {expected}"
        );
    }
}

/// The probe also parses as a bare trailing name (no PROBE= key).
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn stb_card_accepts_a_bare_probe_name() {
    use rspice_core::netlist::AnalysisCommand;

    let deck = "\
* bare probe name
e1 eo 0 ctrl 0 -1000
vprobe eo x 0
r1 x ctrl 1k
c1 ctrl 0 159.154943091895n
.stb oct 5 100 1meg vprobe
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let probe = netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::Stb { probe, .. } => Some(probe.clone()),
            _ => None,
        })
        .expect(".stb card parses");
    assert!(probe.eq_ignore_ascii_case("vprobe"));
}

/// A probeless `.stb` card is a parse error that names the requirement,
/// not a deferred runtime failure.
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn stb_card_without_probe_is_a_parse_error() {
    let deck = "\
* missing probe
v1 in 0 ac 1
r1 in out 1k
c1 out 0 1u
.stb dec 10 1k 1meg
.end
";
    let err = Netlist::parse(deck).expect_err("probeless .stb must not parse");
    let message = err.to_string();
    assert!(
        message.to_ascii_lowercase().contains("probe"),
        "error names the missing probe: {message}"
    );
}

#[derive(Default)]
struct Progress {
    samples: std::sync::Mutex<Vec<f64>>,
    cancelled: std::sync::atomic::AtomicBool,
    stop_at: Option<f64>,
    completed: std::sync::atomic::AtomicBool,
    polls_after_completion: std::sync::atomic::AtomicUsize,
}
impl rspice_core::AbortSignal for Progress {
    fn is_aborted(&self) -> bool {
        if self.completed.load(std::sync::atomic::Ordering::Relaxed) {
            self.polls_after_completion
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        self.cancelled.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn observe_progress(&self, fraction: f64) {
        self.samples.lock().unwrap().push(fraction);
        if fraction == 1.0 {
            self.completed
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if self.stop_at.is_some_and(|threshold| fraction >= threshold) {
            self.cancelled
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn stb_progress_is_monotonic_and_completes_only_a_successful_study() {
    let netlist = Netlist::parse(SINGLE_POLE).unwrap();
    for probe in ["VPROBE", "MISSING"] {
        let observer = Progress::default();
        let config = StbConfig::new().with_sweep(10.0, 1e6, 3).with_probe(probe);
        let result = Engine::default().run_stb_with_abort(&netlist, config, &observer);
        let samples = observer.samples.lock().unwrap();
        assert!(
            samples
                .iter()
                .all(|value| value.is_finite() && (0.0..=1.0).contains(value))
        );
        assert!(
            samples.windows(2).all(|pair| pair[0] <= pair[1]),
            "{samples:?}"
        );
        if probe == "VPROBE" {
            result.unwrap();
            assert_eq!(samples.last(), Some(&1.0));
            assert_eq!(
                samples.iter().filter(|value| **value == 1.0).count(),
                1,
                "{samples:?}"
            );
            assert!(samples.len() >= 2);
            // Completion follows Bode/Nyquist and margin construction. Only
            // the callback-cancellation check remains after notification.
            assert_eq!(
                observer
                    .polls_after_completion
                    .load(std::sync::atomic::Ordering::Relaxed),
                1
            );
        } else {
            assert!(result.unwrap_err().to_string().contains("MISSING"));
            assert!(
                !samples.contains(&1.0),
                "failed study completed: {samples:?}"
            );
        }
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn stb_observes_cancellation_from_work_and_completion_callbacks() {
    let netlist = Netlist::parse(SINGLE_POLE).unwrap();
    for stop_at in [0.25, 0.5, 0.95, 0.975, 1.0] {
        let observer = Progress {
            stop_at: Some(stop_at),
            ..Default::default()
        };
        let config = StbConfig::new()
            .with_sweep(10.0, 1e6, 3)
            .with_probe("VPROBE");
        let result = Engine::default().run_stb_with_abort(&netlist, config, &observer);
        assert!(
            matches!(result, Err(rspice_core::SimulationError::Aborted)),
            "{result:?}"
        );
        let samples = observer.samples.lock().unwrap();
        assert!(samples.last().is_some_and(|value| *value >= stop_at));
        assert!(
            samples[..samples.len() - 1]
                .iter()
                .all(|value| *value < stop_at),
            "{samples:?}"
        );
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn stb_sparse_linear_crossover_survives_result_and_document_reopen() {
    use rspice_core::analysis::stb::StbSweepType;
    use rspice_core::execution::{AnalysisInstanceId, AnalysisKind, AnalysisResultDocument};
    use rspice_core::netlist::StbLoopGain;
    use rspice_core::{NoAbort, ResourceLimits};

    let engine = Engine::new(SimulationConfig::default());
    let netlist = Netlist::parse(&SINGLE_POLE.replace("-1000", "-2")).unwrap();
    let config = StbConfig::new()
        .with_sweep(1.0, 1_000_001.0, 501)
        .with_sweep_type(StbSweepType::Linear)
        .with_probe("vprobe")
        .with_nyquist(true);
    for form in [StbLoopGain::ReturnRatio, StbLoopGain::Transmission] {
        let mut config = config.clone();
        config.loop_gain = form;
        let analysis = engine.run_stb(&netlist, config).unwrap();
        assert_eq!(analysis.frequencies.len(), 501);
        assert_eq!(analysis.frequencies[1], 2001.0);
        let mut result = analysis.result;
        assert_eq!(result.bode_points.len(), 501);
        assert_eq!(result.nyquist_points.len(), 501);
        assert_eq!(result.margin_refinement.len(), 10);
        let margin = result.margins.phase_margin.unwrap();
        assert!((margin.value - 120.0).abs() < 0.1, "{margin:?}");
        assert!(
            (margin.frequency / (FP * 3f64.sqrt()) - 1.0).abs() < 1e-3,
            "{margin:?}"
        );
        assert_eq!(result.margins.num_crossovers, 1);
        assert_eq!(result.margins.gain_margin, None);

        let document = AnalysisResultDocument::from_stability(
            AnalysisInstanceId::new(AnalysisKind::Stb, 0),
            &result,
        )
        .unwrap()
        .build()
        .unwrap();
        let json = document.to_json().unwrap();
        assert_eq!(AnalysisResultDocument::from_json(&json).unwrap(), document);
        let mut wire: serde_json::Value = serde_json::from_str(&json).unwrap();
        let evidence = wire["payload"]["marginRefinement"].as_array_mut().unwrap();
        assert_eq!(evidence.len(), result.margin_refinement.len());
        evidence.pop();
        assert!(AnalysisResultDocument::from_json(&wire.to_string()).is_err());

        let limits = ResourceLimits::default();
        result.validate_with_abort(&limits, &NoAbort).unwrap();
        result.margin_refinement[0].frequency += 1.0;
        assert!(result.validate_with_abort(&limits, &NoAbort).is_err());
        result.margin_refinement.clear();
        assert!(result.validate_with_abort(&limits, &NoAbort).is_err());
    }
}
