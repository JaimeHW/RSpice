//! Generated compact models through both envelope engines: multirate
//! envelope, which advances the carrier's coefficients in slow time, and
//! harmonic-balance envelope continuation, which starts a transient from the
//! carrier's periodic state. Each is checked against an ordinary transient of
//! the same deck, demodulated over windows of whole carrier periods.

use num_complex::Complex64;
#[cfg(any(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-ekv-va",
    feature = "veriloga-model-bjt504va"
))]
use rspice_core::analysis::harmonic_balance::HbConfig;
use rspice_core::analysis::quasi_periodic::QuasiPeriodicSolveConfig;
#[cfg(any(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-ekv-va",
    feature = "veriloga-model-bjt504va",
    feature = "veriloga-model-angelov-gan"
))]
use rspice_core::analysis::quasi_periodic::SpectralEnvelopeMethod;
use rspice_core::engine::{Engine, SimulationConfig, SpiceDialect};
use rspice_core::engine::{EnvelopeCarrierBasis, SpectralEnvelopeConfig};
#[cfg(any(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-ekv-va",
    feature = "veriloga-model-bjt504va",
    feature = "veriloga-model-angelov-gan"
))]
use rspice_core::engine::{EnvelopeSourceSide, PeriodicDcOperatingPointSeed};
use rspice_core::{Netlist, NoAbort};
use std::f64::consts::TAU;

/// The carrier every deck here is driven at.
const CARRIER_HZ: f64 = 1.0e6;
/// Carrier periods one demodulation window spans.
const WINDOW_PERIODS: usize = 20;
/// Carrier harmonics both envelope engines keep.
const HARMONICS: usize = 6;
/// Multirate envelope's fixed step, half a carrier period.
const MULTIRATE_STEP: f64 = 0.5e-6;
/// How far multirate envelope's carrier may stray from the transient's, as a
/// fraction of the transient's carrier: its fixed step resolves the 20 kHz
/// modulation in a hundred steps.
#[cfg(any(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-ekv-va",
    feature = "veriloga-model-bjt504va",
    feature = "veriloga-model-angelov-gan"
))]
const MULTIRATE_ALLOWANCE: f64 = 1e-3;
/// How far continuation's carrier may stray from the transient's, as a
/// fraction of the transient's carrier: once started it is a transient too.
#[cfg(any(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-ekv-va",
    feature = "veriloga-model-bjt504va"
))]
const CONTINUATION_ALLOWANCE: f64 = 1e-4;
/// Points a carrier period at which multirate envelope's waveform is summed,
/// as many as the transients here take at their largest step.
#[cfg(any(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-ekv-va",
    feature = "veriloga-model-bjt504va",
    feature = "veriloga-model-angelov-gan"
))]
const SAMPLES_PER_PERIOD: usize = 200;

/// An engine in the Xyce dialect or in RSpice's own; LEVEL=11 is the
/// generated VBIC 1.3 in both.
fn engine(xyce: bool) -> Engine {
    Engine::new(SimulationConfig {
        spice_dialect: if xyce {
            SpiceDialect::Xyce
        } else {
            SimulationConfig::default().spice_dialect
        },
        transient_nonlinear_reltol: Some(1e-9),
        ..SimulationConfig::default()
    })
}

/// Multirate envelope over `[0, stop]` in steps of `MULTIRATE_STEP`, with
/// `modulation` sampled in slow time.
fn multirate_config(modulation: &[&str], stop: f64) -> SpectralEnvelopeConfig {
    SpectralEnvelopeConfig {
        carrier: EnvelopeCarrierBasis::Periodic {
            frequency_hz: CARRIER_HZ,
            harmonics: HARMONICS,
            samples: 4 * HARMONICS + 1,
        },
        solver: QuasiPeriodicSolveConfig {
            relative_tolerance: 1e-8,
            ..Default::default()
        },
        source_tones: Vec::new(),
        modulation_sources: modulation.iter().map(|name| (*name).to_owned()).collect(),
        stop_time: stop,
        source_time_step: MULTIRATE_STEP,
    }
}

/// The deck's operating point as a periodic solve's Newton guess.
#[cfg(any(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-ekv-va",
    feature = "veriloga-model-bjt504va",
    feature = "veriloga-model-angelov-gan"
))]
fn dc_seed(engine: &Engine, netlist: &Netlist) -> PeriodicDcOperatingPointSeed {
    let dc = engine
        .run_dc_op_with_abort(netlist, &NoAbort)
        .unwrap_or_else(|error| panic!("the operating point must solve: {error}"));
    PeriodicDcOperatingPointSeed::try_new(
        dc.node_names.into_iter().skip(1).collect(),
        dc.branch_names,
        dc.node_voltages
            .into_iter()
            .skip(1)
            .chain(dc.branch_currents)
            .collect(),
    )
    .expect("the operating point seeds the carrier")
}

/// Node `node`'s waveform over `[0, stop]` from multirate envelope: its
/// harmonics, each interpolated linearly in slow time between steps, summed
/// at `SAMPLES_PER_PERIOD` points a carrier period.
#[cfg(any(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-ekv-va",
    feature = "veriloga-model-bjt504va",
    feature = "veriloga-model-angelov-gan"
))]
fn multirate_waveform(
    engine: &Engine,
    netlist: &Netlist,
    modulation: &[&str],
    stop: f64,
    node: &str,
) -> (Vec<f64>, Vec<f64>) {
    let steps = (stop / MULTIRATE_STEP).round() as usize;
    let config = multirate_config(modulation, stop);
    let mut prepared = engine
        .prepare_spectral_envelope_with_abort(netlist, config, &NoAbort)
        .unwrap_or_else(|error| panic!("multirate envelope must prepare: {error}"));
    let row = prepared
        .node_names()
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("node {node} present"));
    let seed = dc_seed(engine, netlist);
    let mut state = prepared
        .initialize_with_abort(0.0, EnvelopeSourceSide::Published, Some(&seed), &NoAbort)
        .unwrap_or_else(|error| panic!("the carrier must solve at time zero: {error}"));
    let lines = (0..=HARMONICS as i32)
        .map(|harmonic| state.grid().index_of(&[harmonic]).expect("a carrier line"))
        .collect::<Vec<_>>();
    let mut spectra = vec![
        lines
            .iter()
            .map(|&line| state.spectra()[row][line])
            .collect::<Vec<_>>(),
    ];
    for step in 1..=steps {
        let time = stop * step as f64 / steps as f64;
        state = prepared
            .step_with_abort(
                &state,
                time,
                SpectralEnvelopeMethod::Bdf2,
                EnvelopeSourceSide::Published,
                &NoAbort,
            )
            .unwrap_or_else(|error| panic!("multirate envelope must step to {time:e}: {error}"));
        spectra.push(
            lines
                .iter()
                .map(|&line| state.spectra()[row][line])
                .collect(),
        );
    }
    let step = stop / steps as f64;
    let samples = (stop * CARRIER_HZ).round() as usize * SAMPLES_PER_PERIOD;
    (0..=samples)
        .map(|index| {
            let time = stop * index as f64 / samples as f64;
            let at = ((time / step).floor() as usize).min(steps - 1);
            let fraction = time / step - at as f64;
            let value = spectra[at]
                .iter()
                .zip(&spectra[at + 1])
                .enumerate()
                .map(|(harmonic, (&left, &right))| {
                    let coefficient = left + (right - left) * fraction;
                    let rotation =
                        Complex64::from_polar(1.0, TAU * CARRIER_HZ * harmonic as f64 * time);
                    let term = (coefficient * rotation).re;
                    if harmonic == 0 { term } else { 2.0 * term }
                })
                .sum::<f64>();
            (time, value)
        })
        .unzip()
}

/// Node `node`'s waveform over `[0, stop]` from harmonic-balance envelope
/// continuation, its carrier solved with `frozen` held at its time-zero
/// value.
#[cfg(any(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-ekv-va",
    feature = "veriloga-model-bjt504va"
))]
fn continued_waveform(
    engine: &Engine,
    netlist: &Netlist,
    frozen: &[&str],
    stop: f64,
    node: &str,
) -> (Vec<f64>, Vec<f64>) {
    let mut config = HbConfig::new(CARRIER_HZ).with_harmonics(HARMONICS);
    config.tolerance = 1e-10;
    let frozen = frozen
        .iter()
        .map(|name| (*name).to_owned())
        .collect::<Vec<_>>();
    let result = engine
        .run_envelope_with_abort(
            netlist,
            config,
            &frozen,
            stop,
            1.0 / (CARRIER_HZ * 200.0),
            &NoAbort,
        )
        .unwrap_or_else(|error| panic!("harmonic-balance envelope must run: {error}"));
    let transient = result.continued_transient();
    let waveform = transient
        .try_voltage_waveform_named(node)
        .unwrap_or_else(|| panic!("node {node} recorded"))
        .to_vec();
    (transient.time.clone(), waveform)
}

/// Node `node`'s waveform from an ordinary transient over `[0, stop]`.
fn transient_waveform(
    engine: &Engine,
    netlist: &Netlist,
    stop: f64,
    node: &str,
) -> (Vec<f64>, Vec<f64>) {
    let transient = engine
        .run_tran(netlist, stop, 1.0 / (CARRIER_HZ * 200.0))
        .unwrap_or_else(|error| panic!("the transient must run: {error}"));
    let waveform = transient
        .try_voltage_waveform_named(node)
        .unwrap_or_else(|| panic!("node {node} recorded"))
        .to_vec();
    (transient.time.clone(), waveform)
}

/// A piecewise-linear waveform's value at `t`.
fn interpolate(time: &[f64], waveform: &[f64], t: f64) -> f64 {
    let hi = time.partition_point(|&x| x < t).min(time.len() - 1);
    let lo = hi.saturating_sub(1);
    if hi == lo || time[hi] == time[lo] {
        waveform[hi]
    } else {
        waveform[lo] + (waveform[hi] - waveform[lo]) * (t - time[lo]) / (time[hi] - time[lo])
    }
}

/// The carrier phasor of a piecewise-linear waveform over `[start, end]`:
/// `2/(end - start) ∫ v(t) e^{-jωt} dt`, integrated exactly on each segment.
fn demodulate(time: &[f64], waveform: &[f64], start: f64, end: f64) -> Complex64 {
    let jw = Complex64::new(0.0, TAU * CARRIER_HZ);
    let mut knots = vec![(start, interpolate(time, waveform, start))];
    knots.extend(
        time.iter()
            .zip(waveform)
            .filter(|&(&t, _)| t > start && t < end)
            .map(|(&t, &v)| (t, v)),
    );
    knots.push((end, interpolate(time, waveform, end)));
    // ∫ v(t) e^{-jωt} dt for v = v0 + s (t - t0) on [t0, t1] has the
    // primitive -v e^{-jωt}/(jω) - s e^{-jωt}/(jω)².
    let mut sum = Complex64::new(0.0, 0.0);
    for pair in knots.windows(2) {
        let ((t0, v0), (t1, v1)) = (pair[0], pair[1]);
        if t1 <= t0 {
            continue;
        }
        let slope = (v1 - v0) / (t1 - t0);
        let primitive = |t: f64, v: f64| {
            let e = (-jw * t).exp();
            -e * v / jw - e * slope / (jw * jw)
        };
        sum += primitive(t1, v1) - primitive(t0, v0);
    }
    sum * 2.0 / (end - start)
}

/// The demodulation windows over `[settled, stop]`.
fn windows(settled: f64, stop: f64) -> Vec<(f64, f64)> {
    let width = WINDOW_PERIODS as f64 / CARRIER_HZ;
    let first = (settled / width).round() as usize;
    let count = (stop / width).round() as usize;
    (first..count)
        .map(|index| (index as f64 * width, (index + 1) as f64 * width))
        .collect()
}

/// The largest distance between two phasor series, window by window.
fn largest_gap(a: &[Complex64], b: &[Complex64]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(x, y)| (x - y).norm())
        .fold(0.0, f64::max)
}

/// The largest carrier amplitude of a phasor series.
fn amplitude(series: &[Complex64]) -> f64 {
    series.iter().map(|value| value.norm()).fold(0.0, f64::max)
}

/// One model's carrier, window by window from `settled` on, through both
/// envelope engines and an ordinary transient, and continuation's waveform
/// over its first two carrier periods, where its starting state shows.
#[cfg(any(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-ekv-va",
    feature = "veriloga-model-bjt504va"
))]
struct Carriers {
    multirate: Vec<Complex64>,
    continued: Vec<Complex64>,
    transient: Vec<Complex64>,
    /// Read only by the VBIC 1.3 dialect comparison.
    #[cfg(feature = "veriloga-model-vbic13")]
    opening: (Vec<f64>, Vec<f64>),
}

#[cfg(any(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-ekv-va",
    feature = "veriloga-model-bjt504va"
))]
impl Carriers {
    fn new(
        engine: &Engine,
        netlist: &Netlist,
        modulation: &[&str],
        settled: f64,
        stop: f64,
        node: &str,
    ) -> Self {
        let windows = windows(settled, stop);
        let demodulated = |(time, waveform): (Vec<f64>, Vec<f64>)| {
            windows
                .iter()
                .map(|&(start, end)| demodulate(&time, &waveform, start, end))
                .collect::<Vec<_>>()
        };
        let multirate = demodulated(multirate_waveform(engine, netlist, modulation, stop, node));
        let continued = continued_waveform(engine, netlist, modulation, stop, node);
        #[cfg(feature = "veriloga-model-vbic13")]
        let opening = continued
            .0
            .iter()
            .zip(&continued.1)
            .filter(|&(&t, _)| t <= 2.0 / CARRIER_HZ)
            .map(|(&t, &v)| (t, v))
            .unzip();
        Self {
            multirate,
            continued: demodulated(continued),
            transient: demodulated(transient_waveform(engine, netlist, stop, node)),
            #[cfg(feature = "veriloga-model-vbic13")]
            opening,
        }
    }

    /// Each engine's largest distance from the transient, as a fraction of
    /// the transient's carrier.
    fn engines_against_transient(&self) -> [(&'static str, f64); 2] {
        let scale = amplitude(&self.transient);
        [
            (
                "multirate",
                largest_gap(&self.multirate, &self.transient) / scale,
            ),
            (
                "continuation",
                largest_gap(&self.continued, &self.transient) / scale,
            ),
        ]
    }
}

/// Multirate envelope within `MULTIRATE_ALLOWANCE` of the transient's carrier
/// and continuation within `CONTINUATION_ALLOWANCE`.
#[cfg(any(
    feature = "veriloga-model-vbic13",
    feature = "veriloga-model-ekv-va",
    feature = "veriloga-model-bjt504va"
))]
fn assert_engines_follow_transient(model: &str, carriers: &Carriers) {
    for (engine, gap) in carriers.engines_against_transient() {
        let allowance = if engine == "multirate" {
            MULTIRATE_ALLOWANCE
        } else {
            CONTINUATION_ALLOWANCE
        };
        eprintln!("{model} {engine} against its transient: {gap:e} of the carrier");
        assert!(
            gap <= allowance,
            "{model} {engine} strays {gap:e} of the carrier from its transient \
             (allowed {allowance:e})\n{engine:?}: {:?}\ntransient: {:?}",
            if engine == "multirate" {
                &carriers.multirate
            } else {
                &carriers.continued
            },
            carriers.transient
        );
    }
}

/// An amplitude-modulated VBIC 1.3 amplifier: the base bias `VB` swings
/// slowly at 20 kHz, so the 1 MHz carrier `VRF` riding on it reaches the
/// collector with the stage's gain as the bias moves it.
#[cfg(feature = "veriloga-model-vbic13")]
fn am_vbic() -> Netlist {
    Netlist::parse(
        "* AM VBIC amplifier\nVCC vcc 0 5\nVB b1 0 SIN(0.78 0.02 20k)\n\
         VRF b1 b2 SIN(0 10m 1MEG)\nRB b2 b 100\nRC vcc c 2k\nCC c 0 1p\nQ1 c b 0 qn\n\
         .model qn npn (level=11 is=1e-16 ibei=1e-18 nei=1 rbx=10 rbi=40 re=2 rcx=10 \
         rci=20 cje=1e-13 cjc=5e-14 tf=1e-11)\n.end\n",
    )
    .expect("parse")
}

/// The amplitude-modulated VBIC 1.3 amplifier through both envelope engines:
/// the generated model's collector carrier in the Xyce dialect is its
/// carrier in the default dialect within 1e-4 of the carrier in every
/// 20-period window, continuation's waveform is the default dialect's over
/// its first two carrier periods (where the generated charges' histories,
/// taken from the carrier at phase zero, show), and each engine's carrier is
/// the ordinary transient's, demodulated over the same windows.
#[cfg(feature = "veriloga-model-vbic13")]
#[test]
fn a_generated_vbic_follows_the_same_envelope_in_both_dialects() {
    let netlist = am_vbic();
    let stop = 100.0e-6;
    let xyce = Carriers::new(&engine(true), &netlist, &["VB"], 0.0, stop, "c");
    let default = Carriers::new(&engine(false), &netlist, &["VB"], 0.0, stop, "c");
    let scale = amplitude(&default.transient);
    for (engine, xyce, default) in [
        ("multirate", &xyce.multirate, &default.multirate),
        ("continuation", &xyce.continued, &default.continued),
        ("transient", &xyce.transient, &default.transient),
    ] {
        let gap = largest_gap(xyce, default) / scale;
        eprintln!("VBIC 1.3 {engine}: Xyce against default dialect {gap:e} of the carrier");
        assert!(
            gap <= 1e-4,
            "VBIC 1.3 {engine}: the Xyce dialect's carrier strays {gap:e} of the carrier \
             from the default dialect's\nXyce: {xyce:?}\ndefault: {default:?}"
        );
    }
    let (time, waveform) = &xyce.opening;
    let opening = time
        .iter()
        .zip(waveform)
        .map(|(&t, &v)| (v - interpolate(&default.opening.0, &default.opening.1, t)).abs())
        .fold(0.0, f64::max)
        / scale;
    eprintln!(
        "VBIC 1.3 continuation's first two periods: Xyce against default dialect {opening:e}"
    );
    assert!(
        opening <= 1e-4,
        "VBIC 1.3 continuation opens {opening:e} of the carrier from the default dialect's"
    );
    assert_engines_follow_transient("VBIC 1.3, Xyce dialect", &xyce);
    assert_engines_follow_transient("VBIC 1.3, default dialect", &default);
}

/// An EKV 2.6 common-source stage whose gate bias `VG` swings slowly at
/// 20 kHz under the 1 MHz carrier `VRF`: multirate envelope and continuation
/// converge, and each one's drain carrier is an ordinary transient's,
/// demodulated over 20-period windows.
#[cfg(feature = "veriloga-model-ekv-va")]
#[test]
fn a_generated_ekv_follows_its_transient_through_both_envelopes() {
    let netlist = Netlist::parse(
        "* AM EKV stage\nVDD vdd 0 1\nVG g1 0 SIN(0.6 0.02 20k)\nVRF g1 g2 SIN(0 50m 1MEG)\n\
         RG g2 g 1k\nRD vdd d 1k\nXM d g 0 0 ekv_va\n.end\n",
    )
    .expect("parse");
    let carriers = Carriers::new(&engine(false), &netlist, &["VG"], 0.0, 100.0e-6, "d");
    assert_engines_follow_transient("EKV 2.6", &carriers);
}

/// Mextram 504 carries one `ddt` as an unknown of its own, which multirate
/// envelope stores at its output row: an amplitude-modulated common-emitter
/// stage runs through both engines and follows its transient. (The carried
/// `ddt` is of the noise node's voltage, which no deterministic analysis
/// drives, so this shows the row taken, not its slow-time storage at work.)
#[cfg(feature = "veriloga-model-bjt504va")]
#[test]
fn multirate_envelope_carries_a_generated_models_derivative() {
    let netlist = Netlist::parse(
        "* AM Mextram stage\nVCC vcc 0 3\nVB b1 0 SIN(0.8 0.02 20k)\nVRF b1 b2 SIN(0 10m 1MEG)\n\
         RB b2 b 10k\nRC vcc c 1k\nXQ c b 0 0 bjt504va\n.end\n",
    )
    .expect("parse");
    let carriers = Carriers::new(&engine(false), &netlist, &["VB"], 0.0, 100.0e-6, "c");
    assert_engines_follow_transient("Mextram 504", &carriers);
}

/// Angelov-GaN carries the `ddt` of one gate charge as an unknown of its
/// own. Behind 200 kΩ its gate-source charge (`CGS0`) follows the 20 kHz
/// swing of the gate bias over about 4 µs, a lag multirate envelope gives
/// only through the carried `ddt`'s slow-time storage. Once the transient has settled from its operating point
/// (40 µs), multirate envelope's drain carrier follows it.
#[cfg(feature = "veriloga-model-angelov-gan")]
#[test]
fn multirate_envelope_stores_a_carried_derivative_in_slow_time() {
    let netlist = Netlist::parse(
        "* AM GaN stage behind a slow gate\nVDD vdd 0 10\nVG g1 0 SIN(-1.2 0.2 20k)\n\
         VRF g1 g2 SIN(0 0.5 1MEG)\nRG g2 g 200k\nRD vdd d 200\nMA d g 0 ag\n\
         .model ag angelov_gan cgs0=20p\n.end\n",
    )
    .expect("parse");
    let engine = engine(false);
    let (settled, stop) = (40.0e-6, 140.0e-6);
    let demodulated = |(time, waveform): (Vec<f64>, Vec<f64>)| {
        windows(settled, stop)
            .iter()
            .map(|&(start, end)| demodulate(&time, &waveform, start, end))
            .collect::<Vec<_>>()
    };
    let multirate = demodulated(multirate_waveform(&engine, &netlist, &["VG"], stop, "d"));
    let transient = demodulated(transient_waveform(&engine, &netlist, stop, "d"));
    let gap = largest_gap(&multirate, &transient) / amplitude(&transient);
    eprintln!("Angelov-GaN multirate against its transient: {gap:e} of the carrier");
    assert!(
        gap <= MULTIRATE_ALLOWANCE,
        "Angelov-GaN multirate strays {gap:e} of the carrier from its transient\n\
         multirate: {multirate:?}\ntransient: {transient:?}"
    );
}

/// An amplitude-modulated non-quasi-static PSP stage, whose charges are
/// `idt`s carried as unknowns of their own.
#[cfg(feature = "veriloga-model-pspnqs102va")]
fn am_non_quasi_static_stage() -> Netlist {
    Netlist::parse(
        "* AM non-quasi-static stage\nVDD vdd 0 1\nVG g1 0 SIN(0.6 0.02 20k)\n\
         VRF g1 g2 SIN(0 50m 1MEG)\nRG g2 g 1k\nRD vdd a 1k\nM1 a g 0 0 nq\n\
         .model nq PSPNQS102VA SWNQS=3\n.end\n",
    )
    .expect("parse")
}

/// Multirate envelope refuses a carried `idt` by name, whose slow-time state
/// it does not advance; continuation starts each one from the carrier's value
/// of its output, and follows the stage's transient.
#[cfg(feature = "veriloga-model-pspnqs102va")]
#[test]
fn multirate_envelope_refuses_a_generated_models_integral() {
    // PSP's evaluation outgrows a test thread's stack in a debug build.
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(refuse_and_continue_a_non_quasi_static_stage)
        .expect("a thread for the stage")
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
}

#[cfg(feature = "veriloga-model-pspnqs102va")]
fn refuse_and_continue_a_non_quasi_static_stage() {
    let netlist = am_non_quasi_static_stage();
    let stop = 100.0e-6;
    let engine = engine(false);
    let refusal = match engine.prepare_spectral_envelope_with_abort(
        &netlist,
        multirate_config(&["VG"], stop),
        &NoAbort,
    ) {
        Ok(_) => panic!("multirate envelope must refuse a carried idt"),
        Err(error) => error.to_string(),
    };
    assert!(
        refusal.to_ascii_lowercase().contains("m1") && refusal.contains("`idt`"),
        "the refusal names the instance and its carried idt: {refusal}"
    );
    let windows = windows(0.0, stop);
    let (time, waveform) = continued_waveform(&engine, &netlist, &["VG"], stop, "a");
    let continued = windows
        .iter()
        .map(|&(start, end)| demodulate(&time, &waveform, start, end))
        .collect::<Vec<_>>();
    let (time, waveform) = transient_waveform(&engine, &netlist, stop, "a");
    let transient = windows
        .iter()
        .map(|&(start, end)| demodulate(&time, &waveform, start, end))
        .collect::<Vec<_>>();
    let gap = largest_gap(&continued, &transient) / amplitude(&transient);
    eprintln!("PSP 102 non-quasi-static continuation against its transient: {gap:e}");
    assert!(
        gap <= CONTINUATION_ALLOWANCE,
        "PSP continuation strays {gap:e} of the carrier from its transient\n\
         continued: {continued:?}\ntransient: {transient:?}"
    );
}
