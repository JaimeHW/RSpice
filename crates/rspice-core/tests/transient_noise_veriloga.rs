//! Transient noise (`.TRAN … NOISEFMAX=`) beyond the native device catalog.
//!
//! The native mechanisms have their own analytic oracles beside the injection
//! code. This suite owns what a transient-noise run promises about everything
//! else that can carry a noise source, and about the run's own contract:
//!
//! * Verilog-A noise functions — in runtime modules, in mixed Verilog-AMS
//!   hosts and in generated devices — are rendered, at their own densities;
//! * one noise-function call reaching several branches is one coherent
//!   process, and two calls are independent whatever their names;
//! * flicker and tabulated densities keep their shape in time;
//! * noise the module shapes through `ddt`, `idt` or `laplace_*` renders at
//!   `|H|²·S`. Fixed delays shift the same samples to their arrival times.
//!   Dynamics that move with the bias are refused by name;
//! * the run is a function of its seed alone, rejected steps included;
//! * the run seed is one seed, whatever authored the noise;
//! * checkpoints preserve accepted histories, sample positions and gains.
//!   A changed colored-train horizon is refused explicitly.
//!
//! Every statistical assertion states its interval and where the interval
//! comes from before it runs, and every run is seeded, so a failure is a
//! defect rather than a draw.

#[cfg(feature = "veriloga")]
use rspice_core::SimulationError;
use rspice_core::abort_signal::NoAbort;
use rspice_core::engine::{
    TransientCheckpoint, TransientCheckpointEncoding, TransientCheckpointStart,
    TransientStartupMode,
};
#[cfg(feature = "veriloga")]
use rspice_core::identity::AnalysisKind;
use rspice_core::{Engine, Netlist, SimulationConfig};
#[cfg(feature = "veriloga")]
use std::collections::BTreeMap;

/// Capability token for incompatible checkpoint noise state.
#[cfg(feature = "veriloga")]
const CHECKPOINT_TOKEN: &str = "analysis.tran.checkpoint.transient_noise";

fn engine() -> Engine {
    Engine::new(SimulationConfig::default())
}

#[cfg(feature = "veriloga")]
fn assert_checkpoint_refusal(error: &SimulationError, site: &str) {
    let SimulationError::UnsupportedCapability(refusal) = error else {
        panic!("{site}: expected a capability refusal, got {error}");
    };
    assert_eq!(refusal.capability, CHECKPOINT_TOKEN, "{site}: {error}");
    assert_eq!(
        error.descriptor().analysis_kind,
        Some(AnalysisKind::Tran),
        "{site}: the refusal must name the transient as its analysis kind"
    );
    assert!(
        error.to_string().contains("NOISEFMAX"),
        "{site}: the detail must still name the keyword for a person: {error}"
    );
}

/// A scheduled save never changes the solve. Compare every resumed sample
/// and accepted timestamp with the exact suffix of that uninterrupted solve.
fn assert_noise_checkpoint(netlist: &Netlist, nodes: &[&str]) -> TransientCheckpoint {
    let engine = engine();
    let stop = 32e-9;
    let step = 0.25e-9;
    let times = [10.5e-9];
    engine
        .validate_transient_checkpoint_request(
            netlist,
            stop,
            step,
            TransientCheckpointStart::Fresh(TransientStartupMode::OperatingPoint),
            &times,
            &NoAbort,
        )
        .unwrap();
    let (full, scheduled) = engine
        .run_tran_checkpoint_schedule_with_startup_mode_and_abort(
            netlist,
            stop,
            step,
            TransientStartupMode::OperatingPoint,
            &times,
            &NoAbort,
        )
        .unwrap();
    let encoded = scheduled[0]
        .checkpoint
        .to_bytes_with_abort(TransientCheckpointEncoding::Packed, &NoAbort)
        .unwrap();
    let checkpoint = TransientCheckpoint::from_bytes(&encoded).unwrap();
    let (resumed, _) = engine
        .run_tran_resume_with_abort(netlist, &checkpoint, stop, step, &NoAbort)
        .unwrap();
    let offset = full
        .time
        .iter()
        .position(|&t| t == checkpoint.time)
        .unwrap();
    assert_eq!(resumed.time.len(), full.time.len() - offset);
    for (index, &time) in resumed.time.iter().enumerate() {
        assert_eq!(
            time.to_bits(),
            full.time[index + offset].to_bits(),
            "time {index}"
        );
    }
    for &node in nodes {
        let actual = resumed.try_voltage_waveform_named(node).unwrap();
        let expected = full.try_voltage_waveform_named(node).unwrap();
        for (index, &value) in actual.iter().enumerate() {
            assert_eq!(
                value.to_bits(),
                expected[index + offset].to_bits(),
                "{node} at {index}"
            );
        }
    }
    checkpoint
}

#[test]
fn checkpoint_preserves_native_transient_noise_and_refuses_an_older_format() {
    let deck = "checkpointed transient noise\nR1 out 0 1k\nC1 out 0 1p\n.TRAN 1n 32n NOISEFMAX=500meg NOISESEED=7\n.END\n";
    assert_noise_checkpoint(&Netlist::parse(deck).unwrap(), &["out"]);

    let quiet = Netlist::parse(&deck.replace(" NOISEFMAX=500meg NOISESEED=7", "")).unwrap();
    let (_, saved) = engine()
        .run_tran_checkpointed_with_abort(&quiet, 10e-9, 0.25e-9, &NoAbort)
        .unwrap();
    let text = saved.into_checkpoint().unwrap().to_text();
    let older = text.replace("RSPICE-CHECKPOINT 69", "RSPICE-CHECKPOINT 67");
    assert_ne!(older, text);
    assert!(
        TransientCheckpoint::from_text(&older)
            .unwrap_err()
            .contains("version 67")
    );
}

/// One run, one seed: an authored `TRNOISE` source draws from `NOISESEED=`
/// when the transient card names one, exactly as device noise does, and
/// from `.OPTIONS SEED` otherwise.
#[test]
fn trnoise_draws_from_the_transient_cards_noise_seed() {
    // An ideal source pins `in` to the TRNOISE value, so the resistor's own
    // injected thermal current cannot move the observed waveform.
    let waveform = |options: &str, card_seed: &str| {
        let deck = format!(
            "trnoise seed\n\
             {options}\n\
             V1 in 0 TRNOISE(1m 1n 0 0)\n\
             R1 in 0 1k\n\
             .TRAN 1n 200n NOISEFMAX=500meg {card_seed}\n\
             .END\n"
        );
        let netlist = Netlist::parse(&deck).expect("the deck parses");
        let result = engine()
            .run_tran(&netlist, 200.0e-9, 1.0e-9)
            .expect("the run converges");
        let values = result
            .try_voltage_waveform_named("in")
            .expect("the source node is retained")
            .to_vec();
        assert!(
            values.iter().any(|value| *value != 0.0),
            "the TRNOISE source must draw"
        );
        (result.time, values)
    };

    let card = waveform("", "NOISESEED=42");
    let options = waveform(".OPTIONS SEED=42", "");
    let both = waveform(".OPTIONS SEED=7", "NOISESEED=42");
    let other = waveform(".OPTIONS SEED=7", "");

    assert_eq!(
        card, options,
        "NOISESEED=42 and .OPTIONS SEED=42 name the same run seed"
    );
    assert_eq!(
        both, card,
        "the transient card's NOISESEED wins over .OPTIONS SEED"
    );
    assert_ne!(
        other.1, card.1,
        "a different run seed must draw a different TRNOISE realization"
    );
}

// ---------------------------------------------------------------------------
// Verilog-A noise processes
// ---------------------------------------------------------------------------

#[cfg(feature = "veriloga")]
mod veriloga {
    use super::*;
    use rspice_core::engine::TransientResult;
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static MODEL_SEQUENCE: AtomicU64 = AtomicU64::new(0);

    /// A `.va` written to a unique path, deleted when the guard drops. The
    /// Verilog-A cache is keyed by path, so a shared name is a shared entry.
    struct ModelFile(PathBuf);

    impl ModelFile {
        fn new(name: &str, source: &str) -> Self {
            let sequence = MODEL_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let mut path = std::env::temp_dir();
            path.push(format!(
                "rspice_transient_noise_{name}_{}_{sequence}.va",
                std::process::id()
            ));
            let mut file = std::fs::File::create(&path).expect("create the model file");
            file.write_all(source.as_bytes()).expect("write the model");
            Self(path)
        }

        fn deck_path(&self) -> String {
            self.0.display().to_string().replace('\\', "/")
        }
    }

    impl Drop for ModelFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn run(deck: &str, tstop: f64, max_step: f64) -> TransientResult {
        let netlist = Netlist::parse(deck).expect("the deck parses");
        engine()
            .run_tran(&netlist, tstop, max_step)
            .unwrap_or_else(|error| panic!("the deck must run: {error}"))
    }

    /// The held noise samples a node shows, keyed by sample boundary.
    ///
    /// Every sample boundary `j·NT` is a solver breakpoint, and a node whose
    /// voltage is an algebraic function of the injected currents shows there
    /// the sample held over `((j-1)·NT, j·NT]`.
    fn held_samples(result: &TransientResult, node: &str, nt: f64) -> BTreeMap<usize, f64> {
        let waveform = result
            .try_voltage_waveform_named(node)
            .unwrap_or_else(|| panic!("node '{node}' is retained"));
        let mut samples = BTreeMap::new();
        for (time, value) in result.time.iter().zip(waveform) {
            let boundary = (time / nt).round();
            if boundary >= 1.0 && (time - boundary * nt).abs() <= 1.0e-6 * nt {
                // The first point at a boundary is the one that closes its
                // hold interval; a later point within this tolerance may
                // already lie in the next interval, as when an event
                // micro-steps just past the boundary.
                samples.entry(boundary as usize).or_insert(*value);
            }
        }
        samples
    }

    /// The samples whose hold interval ends in `(from, to]`.
    fn window(samples: &BTreeMap<usize, f64>, nt: f64, from: f64, to: f64) -> Vec<f64> {
        let first = (from / nt).round() as usize + 1;
        let last = (to / nt).round() as usize;
        let values: Vec<f64> = (first..=last)
            .map(|boundary| {
                *samples
                    .get(&boundary)
                    .unwrap_or_else(|| panic!("the run did not land on boundary {boundary}"))
            })
            .collect();
        values
    }

    fn mean(values: &[f64]) -> f64 {
        values.iter().sum::<f64>() / values.len() as f64
    }

    /// Population standard deviation about the record's own mean.
    fn std_dev(values: &[f64]) -> f64 {
        let centre = mean(values);
        (values.iter().map(|v| (v - centre).powi(2)).sum::<f64>() / values.len() as f64).sqrt()
    }

    fn correlation(left: &[f64], right: &[f64]) -> f64 {
        let (left_mean, right_mean) = (mean(left), mean(right));
        let covariance: f64 = left
            .iter()
            .zip(right)
            .map(|(l, r)| (l - left_mean) * (r - right_mean))
            .sum();
        covariance / (left.len() as f64 * std_dev(left) * std_dev(right))
    }

    fn assert_within(label: &str, measured: f64, low: f64, high: f64) {
        println!("{label}: {measured:e} in [{low:e}, {high:e}]");
        assert!(
            (low..=high).contains(&measured),
            "{label}: {measured:e} is outside [{low:e}, {high:e}]"
        );
    }

    /// A one-sided Welch periodogram of a sampled sequence, per hertz:
    /// Hann-windowed segments at 50% overlap, record mean removed.
    fn welch(samples: &[f64], nt: f64, segment: usize) -> Vec<(f64, f64)> {
        use rustfft::{FftPlanner, num_complex::Complex};
        let centre = mean(samples);
        let window: Vec<f64> = (0..segment)
            .map(|index| {
                0.5 - 0.5 * (std::f64::consts::TAU * index as f64 / (segment as f64 - 1.0)).cos()
            })
            .collect();
        let normalization: f64 = window.iter().map(|w| w * w).sum();
        let fft = FftPlanner::new().plan_fft_forward(segment);
        let mut accumulated = vec![0.0; segment / 2 + 1];
        let mut segments = 0usize;
        let mut start = 0usize;
        while start + segment <= samples.len() {
            let mut buffer: Vec<Complex<f64>> = samples[start..start + segment]
                .iter()
                .zip(&window)
                .map(|(value, weight)| Complex::new((value - centre) * weight, 0.0))
                .collect();
            fft.process(&mut buffer);
            for (bin, slot) in accumulated.iter_mut().enumerate() {
                let fold = if bin == 0 || bin == segment / 2 {
                    1.0
                } else {
                    2.0
                };
                *slot += fold * nt * buffer[bin].norm_sqr() / normalization;
            }
            segments += 1;
            start += segment / 2;
        }
        assert!(segments > 0, "the record must cover one segment");
        let resolution = 1.0 / (segment as f64 * nt);
        accumulated
            .into_iter()
            .enumerate()
            .map(|(bin, total)| (bin as f64 * resolution, total / segments as f64))
            .collect()
    }

    /// The bin-by-bin mean of several periodograms of one length.
    fn average_estimates(estimates: &[Vec<(f64, f64)>]) -> Vec<(f64, f64)> {
        (0..estimates[0].len())
            .map(|bin| {
                let density = estimates
                    .iter()
                    .map(|estimate| estimate[bin].1)
                    .sum::<f64>()
                    / estimates.len() as f64;
                (estimates[0][bin].0, density)
            })
            .collect()
    }

    /// Mean measured and model density over the bins in `[low, high]`. The
    /// model is averaged over the same bins, so the comparison is of densities
    /// rather than of a band mean against a point value.
    fn band(
        estimate: &[(f64, f64)],
        low: f64,
        high: f64,
        model: impl Fn(f64) -> f64,
    ) -> (f64, f64) {
        let bins: Vec<&(f64, f64)> = estimate
            .iter()
            .filter(|(frequency, _)| *frequency >= low && *frequency <= high)
            .collect();
        assert!(!bins.is_empty(), "the band holds no bin");
        let count = bins.len() as f64;
        (
            bins.iter().map(|(_, density)| density).sum::<f64>() / count,
            bins.iter()
                .map(|(frequency, _)| model(*frequency))
                .sum::<f64>()
                / count,
        )
    }

    /// Least-squares slope of `log10(density)` against `log10(frequency)`.
    fn log_log_slope(estimate: &[(f64, f64)], low: f64, high: f64) -> f64 {
        let points: Vec<(f64, f64)> = estimate
            .iter()
            .filter(|(f, d)| *f >= low && *f <= high && *d > 0.0)
            .map(|(f, d)| (f.log10(), d.log10()))
            .collect();
        let count = points.len() as f64;
        let mean_x = points.iter().map(|(x, _)| x).sum::<f64>() / count;
        let mean_y = points.iter().map(|(_, y)| y).sum::<f64>() / count;
        let covariance: f64 = points
            .iter()
            .map(|(x, y)| (x - mean_x) * (y - mean_y))
            .sum();
        let variance: f64 = points.iter().map(|(x, _)| (x - mean_x).powi(2)).sum();
        covariance / variance
    }

    const NOISY_MIXED: &str = r#"
`include "disciplines.vams"
`timescale 1ns/1ps
module noisy_mixed(p, n, q);
  inout p, n; electrical p, n; output q; reg q;
  initial q = 1'b0; always #50 q = ~q;
  analog I(p, n) <+ V(p, n)/1000.0 + white_noise(1e-18, "w");
endmodule
"#;

    const NOISY_VA: &str = r#"
`include "disciplines.vams"
`timescale 1ns/1ps
module noisy_va(p, n);
  inout p, n; electrical p, n;
  analog I(p, n) <+ V(p, n)/1000.0 + white_noise(1e-18, "w");
endmodule
"#;

    /// The sample interval of `.TRAN 1n 2u NOISEFMAX=500meg`.
    const NT: f64 = 1.0e-9;

    /// Test 1, the probe `p06a-trnoise-module` verbatim: a mixed host,
    /// its analog-only twin and a native resistor as the control, in one run.
    ///
    /// Each module is a 1 kΩ conductance with a `white_noise(1e-18)` current,
    /// so its node holds `σ = sqrt(1e-18·1e6·5e8) = 22.36 mV`; the resistor's
    /// is `sqrt(4kT·1k·5e8) = 91.0 µV`. Over `[0.1u, 2u]` the 1900 held
    /// samples are independent, and the 99% χ² interval of a standard
    /// deviation from 1900 samples is ±4.2%, which gives the probe's
    /// intervals. Both modules once read σ = 0.
    #[test]
    fn mixed_and_runtime_module_noise_reach_the_transient() {
        let mixed = ModelFile::new("noisy_mixed", NOISY_MIXED);
        let analog = ModelFile::new("noisy_va", NOISY_VA);
        let deck = format!(
            "* p06a-trnoise-module\n\
             x1 p 0 q noisy_mixed\n\
             rq q 0 10k\n\
             x2 pv 0 noisy_va\n\
             rn pn 0 1k\n\
             .va \"{}\" noisy_mixed\n\
             .va \"{}\" noisy_va\n\
             .tran 1n 2u NOISEFMAX=500meg NOISESEED=7\n\
             .end\n",
            mixed.deck_path(),
            analog.deck_path()
        );
        let result = run(&deck, 2.0e-6, 1.0e-9);
        let toggles = result
            .digital_trace_named("q")
            .expect("the mixed host's digital output is traced")
            .len();
        assert!(
            toggles >= 40,
            "x1 must run as a mixed host: q toggles every 50 ns, traced {toggles} points"
        );

        let sigma = |node: &str| {
            std_dev(&window(
                &held_samples(&result, node, NT),
                NT,
                0.1e-6,
                2.0e-6,
            ))
        };
        assert_within("σ(V(p)) mixed host (V)", sigma("p"), 21.4e-3, 23.3e-3);
        assert_within("σ(V(pv)) runtime module (V)", sigma("pv"), 21.4e-3, 23.3e-3);
        assert_within(
            "σ(V(pn)) native resistor (V)",
            sigma("pn"),
            87.2e-6,
            94.8e-6,
        );
    }

    const COHERENT: &str = r#"
`include "disciplines.vams"
module coherent(a, b, c, d);
  inout a, b, c, d; electrical a, b, c, d;
  real n;
  analog begin
    n = white_noise(1e-18);
    V(a, b) <+ 1.0*n;
    V(c, d) <+ -2.0*n;
  end
endmodule
"#;

    const NAMED_TWICE: &str = r#"
`include "disciplines.vams"
module named_twice(a, b, c, d);
  inout a, b, c, d; electrical a, b, c, d;
  analog begin
    V(a, b) <+ white_noise(1e-18, "x");
    V(c, d) <+ white_noise(1e-18, "x");
  end
endmodule
"#;

    /// Test 2, LRM 2.4 §4.6.4.6: correlation follows the noise-function call.
    ///
    /// One call reaching two potential branches is one process: the branches
    /// carry `n` and `-2n` from one train, so their correlation is -1 and
    /// their σ ratio 2, both up to rounding alone; -0.999 and 2 ± 0.02 leave
    /// room for nothing statistical. Two calls that share the label "x" are
    /// two processes: the correlation of 1900 independent sample pairs has
    /// standard deviation `1/sqrt(1900)`, so `|ρ| < 4/sqrt(N)` is a 4σ bound.
    #[test]
    fn correlation_follows_the_noise_function_call_not_its_name() {
        let coherent = ModelFile::new("coherent", COHERENT);
        let named = ModelFile::new("named_twice", NAMED_TWICE);
        let deck = format!(
            "* noise correlation follows the call\n\
             x1 a 0 c 0 coherent\n\
             ra a 0 1k\n\
             rc c 0 1k\n\
             x2 e 0 f 0 named_twice\n\
             re e 0 1k\n\
             rf f 0 1k\n\
             .va \"{}\" coherent\n\
             .va \"{}\" named_twice\n\
             .tran 1n 2u NOISEFMAX=500meg NOISESEED=7\n\
             .end\n",
            coherent.deck_path(),
            named.deck_path()
        );
        let result = run(&deck, 2.0e-6, 1.0e-9);
        let record = |node: &str| window(&held_samples(&result, node, NT), NT, 0.1e-6, 2.0e-6);
        let (a, c) = (record("a"), record("c"));
        let rho = correlation(&a, &c);
        println!("ρ(V(a), V(c)) = {rho}");
        assert!(
            rho < -0.999,
            "one call's two injections must be coherent: ρ = {rho}"
        );
        assert_within("σ(V(c))/σ(V(a))", std_dev(&c) / std_dev(&a), 1.98, 2.02);
        assert_within("σ(V(a)) (V)", std_dev(&a), 21.4e-6, 23.3e-6);

        let (e, f) = (record("e"), record("f"));
        let rho = correlation(&e, &f);
        let bound = 4.0 / (e.len() as f64).sqrt();
        println!("ρ(V(e), V(f)) = {rho}, bound {bound}");
        assert!(
            rho.abs() < bound,
            "two calls sharing a name must stay independent: ρ = {rho}, bound {bound}"
        );
    }

    /// Instances in a bank: independent records of one process kind, which is
    /// what an estimate's precision rests on.
    const BANK: usize = 16;

    /// A bank of `BANK` instances of `module`, each on its own node `p<k>`,
    /// run as `.TRAN 10n 200u NOISEFMAX=50meg NOISEFMIN=10k NOISESEED=7`, and
    /// the bin-averaged Welch estimate of their node voltages.
    fn bank_estimate(module: &str, source: &str, segment: usize) -> Vec<(f64, f64)> {
        const BANK_NT: f64 = 10.0e-9;
        let model = ModelFile::new(module, source);
        let mut deck = format!("* {module} bank\n");
        for instance in 1..=BANK {
            deck.push_str(&format!("x{instance} p{instance} 0 {module}\n"));
        }
        deck.push_str(&format!(
            ".va \"{}\" {module}\n\
             .tran 10n 200u NOISEFMAX=50meg NOISEFMIN=10k NOISESEED=7\n\
             .end\n",
            model.deck_path()
        ));
        let result = run(&deck, 200.0e-6, 10.0e-9);
        let estimates: Vec<Vec<(f64, f64)>> = (1..=BANK)
            .map(|instance| {
                let samples = window(
                    &held_samples(&result, &format!("p{instance}"), BANK_NT),
                    BANK_NT,
                    0.0,
                    200.0e-6,
                );
                welch(&samples, BANK_NT, segment)
            })
            .collect();
        average_estimates(&estimates)
    }

    /// Test 3: `flicker_noise(1e-20, 1.0)` into its own 1 kΩ holds the node
    /// at `1e-20·(1k)²/f = 1e-14/f` V²/Hz.
    ///
    /// Sixteen 20000-sample records in 4096-sample segments give 128
    /// segment periodograms, so one bin's estimate has a relative standard
    /// deviation near 1/sqrt(128·0.7) ≈ 11% once the 50% overlap is counted.
    /// The slope fit over the 81 bins of 20 k–2 MHz then has a standard error
    /// near 0.03, so ±0.1 is over 3σ. The density is compared over
    /// 200 k–2 MHz, the 74 bins where the kernel's truncation at NOISEFMIN —
    /// a ripple of relative size `(f/fmin)^-1/2/sqrt(pi)` — is below 5%; the
    /// band mean's standard error is under 3%, so 10% is over 3σ.
    #[test]
    fn flicker_noise_keeps_its_slope_and_density_in_time() {
        let estimate = bank_estimate(
            "flick",
            r#"
`include "disciplines.vams"
module flick(p, n);
  inout p, n; electrical p, n;
  analog I(p, n) <+ V(p, n)/1000.0 + flicker_noise(1e-20, 1.0, "f");
endmodule
"#,
            4096,
        );
        let slope = log_log_slope(&estimate, 20.0e3, 2.0e6);
        assert_within("flicker slope over 20 k–2 MHz", slope, -1.1, -0.9);
        let (measured, model) = band(&estimate, 200.0e3, 2.0e6, |f| 1.0e-14 / f);
        assert_within(
            "flicker density over 200 k–2 MHz against 1e-14/f (ratio)",
            measured / model,
            0.9,
            1.1,
        );
    }

    /// Test 4: `noise_table` renders its interpolated table in time.
    ///
    /// The table falls linearly from 1e-18 A²/Hz at 1 kHz to 1e-20 A²/Hz at
    /// 1 MHz and is clamped above, so through the module's own 1 kΩ the node
    /// holds `1e6·T(f)` V²/Hz. Two bands two decades apart: 100–600 kHz on
    /// the slope and 5–20 MHz on the clamp. 2048-sample segments give 288
    /// periodograms over the bank, about 6% per bin; the narrower band holds
    /// 11 bins, so its mean's standard error is under 3% and 10% is over 3σ.
    #[test]
    fn a_noise_table_renders_its_interpolated_density() {
        let estimate = bank_estimate(
            "tabled",
            r#"
`include "disciplines.vams"
module tabled(p, n);
  inout p, n; electrical p, n;
  analog I(p, n) <+ V(p, n)/1000.0 + noise_table('{1e3, 1e-18, 1e6, 1e-20}, "t");
endmodule
"#,
            2048,
        );
        let table = |f: f64| {
            let clamped = f.clamp(1.0e3, 1.0e6);
            1.0e6 * (1.0e-18 + (clamped - 1.0e3) / (1.0e6 - 1.0e3) * (1.0e-20 - 1.0e-18))
        };
        for (low, high) in [(100.0e3, 600.0e3), (5.0e6, 20.0e6)] {
            let (measured, model) = band(&estimate, low, high, table);
            assert_within(
                &format!("table density over {low:e}–{high:e} Hz (ratio)"),
                measured / model,
                0.9,
                1.1,
            );
        }
    }

    /// The low-pass of test 6: `laplace_np(n, {1}, {-1e6, 0})` is
    /// `H(s) = 1/(1 + s/1e6)` (LRM 2.4 §4.5.13: a pole entry is the root of
    /// `1 − s/p`, so the stable pole is the negative one).
    const SHAPED: &str = r#"
`include "disciplines.vams"
module shaped(p, n);
  inout p, n; electrical p, n;
  analog I(p, n) <+ V(p, n)/1000.0 + laplace_np(white_noise(1e-18, "b"), '{1}, '{-1e6, 0});
endmodule
"#;

    /// The same analog body in a mixed Verilog-AMS host.
    const SHAPED_MIXED: &str = r#"
`include "disciplines.vams"
`timescale 1ns/1ps
module shaped_mixed(p, n, q);
  inout p, n; electrical p, n; output q; reg q;
  initial q = 1'b0; always #50 q = ~q;
  analog I(p, n) <+ V(p, n)/1000.0 + laplace_np(white_noise(1e-18, "b"), '{1}, '{-1e6, 0});
endmodule
"#;

    /// `|H(j2πf)|²·S·R²` against the bank's estimate over each band, with
    /// `injected(f) = |H(j2πf)|²·S` in A²/Hz and `R` the module's 1 kΩ.
    ///
    /// Every band ends at or below `fmax/4`, where the backward difference
    /// and the sampled record together move a pure power of `s` by at most
    /// `(θ/(2·sin(θ/2)))^±2 − 1 = 5.3%` at `θ = 2πf·NT = π/4`; the bands
    /// average over their bins, which keeps the discretization under 3%. The
    /// first two bins are left out: they carry the Hann window's leakage of
    /// each segment's own mean. 2048-sample segments give 288 periodograms
    /// over the bank, about 6% per bin, and every band holds at least 9
    /// bins, so its mean's standard error is under 2.5%: 10% is over 4σ.
    fn assert_shaped_density(
        label: &str,
        estimate: &[(f64, f64)],
        bands: &[(f64, f64)],
        injected: impl Fn(f64) -> f64,
    ) {
        let model = |f: f64| 1.0e6 * injected(f);
        for (low, high) in bands {
            let (measured, expected) = band(estimate, *low, *high, model);
            assert_within(
                &format!("{label} density over {low:e}–{high:e} Hz (ratio)"),
                measured / expected,
                0.9,
                1.1,
            );
        }
    }

    /// Test 6: noise the module shapes through `laplace_np` renders, with
    /// the density `|H|²·S` below `fmax/4`.
    ///
    /// `S = 1e-18` A²/Hz into 1 kΩ and `|H|² = 1/(1 + (2πf/1e6)²)`. The
    /// filter's 1 µs time constant is a hundredth of the 100 µs warm-up the
    /// 10 kHz `NOISEFMIN` sets, so the record opens stationary.
    #[test]
    fn a_laplace_shaped_process_renders_its_transfer() {
        let estimate = bank_estimate("shaped", SHAPED, 2048);
        assert_shaped_density(
            "laplace_np low-pass",
            &estimate,
            &[(90.0e3, 500.0e3), (1.0e6, 12.5e6)],
            |f| 1.0e-18 / (1.0 + (std::f64::consts::TAU * f / 1.0e6).powi(2)),
        );
    }

    /// An `idt`-shaped process is the integral of its noise:
    /// `|H|² = 1/(2πf)²`.
    ///
    /// The integral is a random walk, so each segment carries its own trend,
    /// whose Hann-windowed leakage falls as the fourth power of the bin
    /// index against the `1/f²` density; the bands start at bin 6, where it
    /// is under 0.1%.
    #[test]
    fn an_idt_shaped_process_renders_its_transfer() {
        let estimate = bank_estimate(
            "integrated",
            r#"
`include "disciplines.vams"
module integrated(p, n);
  inout p, n; electrical p, n;
  analog I(p, n) <+ V(p, n)/1000.0 + idt(white_noise(1e-18, "i"), 0.0);
endmodule
"#,
            2048,
        );
        assert_shaped_density(
            "idt",
            &estimate,
            &[(290.0e3, 1.0e6), (1.0e6, 12.5e6)],
            |f| 1.0e-18 / (std::f64::consts::TAU * f).powi(2),
        );
    }

    /// A `ddt`-shaped process is the derivative of its noise:
    /// `|H|² = (2πf)²`.
    #[test]
    fn a_ddt_shaped_process_renders_its_transfer() {
        let estimate = bank_estimate(
            "differentiated",
            r#"
`include "disciplines.vams"
module differentiated(p, n);
  inout p, n; electrical p, n;
  analog I(p, n) <+ V(p, n)/1000.0 + ddt(white_noise(1e-30, "d"));
endmodule
"#,
            2048,
        );
        assert_shaped_density("ddt", &estimate, &[(90.0e3, 1.0e6), (1.0e6, 12.5e6)], |f| {
            1.0e-30 * (std::f64::consts::TAU * f).powi(2)
        });
    }

    /// A shaped process in a mixed host renders through the same collector
    /// and filter as its analog-only twin: one instance name, one mechanism
    /// and one call give one seed, so the two runs inject the same samples.
    #[test]
    fn a_shaped_process_renders_identically_in_a_mixed_host() {
        let analog = ModelFile::new("shaped", SHAPED);
        let mixed = ModelFile::new("shaped_mixed", SHAPED_MIXED);
        let samples = |instance: &str, model: &ModelFile, module: &str| {
            let deck = format!(
                "* shaped noise route\n\
                 {instance}\n\
                 rq q 0 10k\n\
                 .va \"{}\" {module}\n\
                 .tran 1n 2u NOISEFMAX=500meg NOISESEED=7\n\
                 .end\n",
                model.deck_path()
            );
            let result = run(&deck, 2.0e-6, 1.0e-9);
            (
                window(&held_samples(&result, "p", NT), NT, 0.0, 2.0e-6),
                result
                    .digital_trace_named("q")
                    .map_or(0, |trace| trace.len()),
                result.time.len(),
            )
        };
        let (runtime, _, runtime_points) = samples("x1 p 0 shaped", &analog, "shaped");
        let (host, toggles, host_points) = samples("x1 p 0 q shaped_mixed", &mixed, "shaped_mixed");
        assert!(
            toggles >= 40,
            "x1 must run as a mixed host: traced {toggles} points"
        );
        // A new held sample steps `p` at the first point after its boundary.
        // The host's deck is on the generic voltage estimate, and history
        // straddling that step walked each sample's next step down by
        // halvings: 20350 points against the runtime twin's 10004. The 40
        // digital edges add a few points each.
        assert!(
            2 * host_points < 3 * runtime_points,
            "the host accepts {host_points} points, the runtime twin {runtime_points}"
        );
        assert!(
            runtime.iter().any(|value| *value != 0.0),
            "the shaped process must inject"
        );
        for (index, (left, right)) in runtime.iter().zip(&host).enumerate() {
            assert!(
                (left - right).abs() <= 1.0e-9 * left.abs().max(right.abs()),
                "sample {index}: runtime {left:e}, mixed host {right:e}"
            );
        }
    }

    /// Run a deck expected to refuse, returning the typed refusal.
    fn refused(name: &str, source: &str, deck_body: &str) -> SimulationError {
        let model = ModelFile::new(name, source);
        let deck = format!(
            "* refused shaping\n\
             {deck_body}\n\
             .va \"{}\" {name}\n\
             .tran 1n 2u NOISEFMAX=500meg NOISESEED=7\n\
             .end\n",
            model.deck_path()
        );
        let netlist = Netlist::parse(&deck).expect("the deck parses");
        engine()
            .run_tran(&netlist, 2.0e-6, 1.0e-9)
            .expect_err("the shaping must be refused")
    }

    fn assert_shaping_refusal(error: &SimulationError, token: &str, module: &str) {
        let SimulationError::UnsupportedCapability(refusal) = error else {
            panic!("expected a capability refusal, got {error}");
        };
        assert_eq!(refusal.capability, token, "{error}");
        assert_eq!(error.descriptor().analysis_kind, Some(AnalysisKind::Tran));
        assert_eq!(error.instance_name(), Some("x1"));
        assert_eq!(refusal.module.as_deref(), Some(module));
    }

    #[test]
    fn absdelay_tracks_one_process_across_fractional_and_cascaded_edges() {
        let file = ModelFile::new(
            "delayed",
            r#"
`include "disciplines.vams"
module delayed(raw, out, casc, n);
  inout raw, out, casc, n; electrical raw, out, casc, n;
  real x, y;
  analog begin
    x = white_noise(1e-18, "a");
    y = absdelay(x, 1.25n);
    I(raw, n) <+ V(raw, n) + x;
    I(out, n) <+ V(out, n) - 2*y;
    I(casc, n) <+ V(casc, n) + absdelay(y, 0.75n);
  end
endmodule
"#,
        );
        let deck = format!(
            "delayed noise\nx1 p q r 0 delayed\n.va \"{}\" delayed\n.tran 1n 40n NOISEFMAX=500meg NOISESEED=7\n.end\n",
            file.deck_path()
        );
        for step in [0.4e-9, 1.0e-9] {
            let result = run(&deck, 40e-9, step);
            let raw = held_samples(&result, "p", NT);
            let out = held_samples(&result, "q", NT);
            let casc = held_samples(&result, "r", NT);
            assert!(raw.values().any(|v| v.abs() > 1e-8));
            let q = result.try_voltage_waveform_named("q").unwrap();
            for k in 1..=40 {
                let direct = |j: usize| raw.get(&j).copied().unwrap_or_default();
                let expected = -2.0 * direct(k - 1);
                assert!(
                    (out[&k] - expected).abs() < 1e-12,
                    "out {k}: {} vs {expected}",
                    out[&k]
                );
                assert!(
                    (casc[&k] - direct(k.saturating_sub(2))).abs() < 1e-12,
                    "cascade {k}"
                );
                if k < 40 {
                    let edge = (k as f64 + 0.25) * NT;
                    let index = result
                        .time
                        .iter()
                        .position(|t| (t - edge).abs() < 1e-7 * NT)
                        .unwrap_or_else(|| panic!("missing delayed edge {edge:e}"));
                    assert!((q[index] - expected).abs() < 1e-12, "edge {k}");
                }
            }
        }
    }

    // A pure unity hold is frequency-flat. Every sample and both ends of
    // every ramp must nevertheless follow the filter's clock, even after a
    // second time shift. Compare against the same source's undelayed branch.
    #[test]
    fn sampled_noise_tracks_its_clock_and_shifted_ramp_corners() {
        let file = ModelFile::new(
            "samplehold",
            r#"
`include "disciplines.vams"
module samplehold(raw, y, shifted, n);
  inout raw, y, shifted, n; electrical raw, y, shifted, n;
  real x, held;
  analog begin
    x = white_noise(1e-18, "a");
    held = zi_nd(x, '{1.0}, '{1.0}, 2.5n, 0.25n, 0.375n);
    I(raw, n) <+ V(raw, n) + x;
    I(y, n) <+ V(y, n) + held;
    I(shifted, n) <+ V(shifted, n) - 2.0*absdelay(held, 0.75n);
  end
endmodule
"#,
        );
        let deck = format!(
            "sampled noise\nx1 p q r 0 samplehold\n.va \"{}\" samplehold\n.tran 1n 20n NOISEFMAX=500meg NOISESEED=7\n.end\n",
            file.deck_path()
        );
        for step in [0.4e-9, 1.0e-9] {
            let result = run(&deck, 20e-9, step);
            let raw = held_samples(&result, "p", NT);
            let index = |edge: f64| {
                result
                    .time
                    .iter()
                    .position(|t| (t - edge * NT).abs() < 1e-7 * NT)
                    .unwrap_or_else(|| panic!("missing edge {edge} ns"))
            };
            let q = result.try_voltage_waveform_named("q").unwrap();
            let r = result.try_voltage_waveform_named("r").unwrap();
            let mut previous = 0.0;
            for k in 0..8 {
                let edge = 0.375 + 2.5 * k as f64;
                let sample = raw[&(edge.ceil() as usize)];
                for (time, expected) in [(edge, previous), (edge + 0.25, sample)] {
                    let direct = q[index(time)];
                    let delayed = r[index(time + 0.75)];
                    assert!(
                        (direct - expected).abs() < 1e-12,
                        "hold {time}: {direct} vs {expected}"
                    );
                    assert!(
                        (delayed + 2.0 * expected).abs() < 1e-12,
                        "delayed {time}: {delayed} vs {expected}"
                    );
                }
                previous = sample;
            }
        }

        // The last point shares the second sample's instant. The ramp
        // starts there, so the output still holds the first input.
        let stop = 2.875e-9 + 5e-21;
        let result = run(&deck, stop, NT);
        assert_eq!(result.time.last(), Some(&stop));
        let first = held_samples(&result, "p", NT)[&1];
        let q = result.try_voltage_waveform_named("q").unwrap();
        assert!((q.last().unwrap() - first).abs() < 1e-12);
    }

    #[test]
    fn circular_noise_tracks_the_wrapped_integral_of_the_same_seeded_process() {
        let file = ModelFile::new(
            "circular",
            r#"
`include "disciplines.vams"
module circular(raw, y, n);
  inout raw, y, n; electrical raw, y, n;
  real x;
  analog begin
    x = white_noise(1e-18, "a");
    I(raw, n) <+ V(raw, n) + x;
    I(y, n) <+ V(y, n) - idtmod(1e13*x, 0.25, 1.0, -0.5);
  end
endmodule
"#,
        );
        let deck = format!(
            "circular noise\nx1 p q 0 circular\n.va \"{}\" circular\n.tran 1n 48n NOISEFMAX=500meg NOISESEED=7\n.end\n",
            file.deck_path()
        );
        for step in [0.4e-9, 1.0e-9] {
            let result = run(&deck, 48e-9, step);
            let raw = held_samples(&result, "p", NT);
            let out = held_samples(&result, "q", NT);
            let mut phase = 0.25;
            let mut wraps = 0;
            for k in 1..=48 {
                let candidate = phase - raw[&k] * NT * 1e13;
                if !(-0.5..0.5).contains(&candidate) {
                    wraps += 1;
                }
                phase = (candidate + 0.5).rem_euclid(1.0) - 0.5;
                assert!(
                    (out[&k] - phase).abs() < 1e-9,
                    "phase {k}: {} vs {phase}",
                    out[&k]
                );
            }
            assert!(wraps >= 2, "expected repeated wrap crossings");
        }
    }

    #[test]
    fn circular_noise_tracks_the_sum_of_independent_calls_before_wrapping() {
        let file = ModelFile::new(
            "shared",
            r#"
`include "disciplines.vams"
module shared(a, b, phase, mirror, n);
  inout a, b, phase, mirror, n; electrical a, b, phase, mirror, n;
  real x, y, z;
  analog begin
    x = white_noise(1e-18, "same");
    y = white_noise(1e-18, "same");
    z = idtmod(1e13 * (x - 2.0*y), 0.25, 1.0, -0.5);
    I(a, n) <+ V(a, n) + x;
    I(b, n) <+ V(b, n) + y;
    I(phase, n) <+ V(phase, n) - z;
    I(mirror, n) <+ V(mirror, n) + 2.0*z;
  end
endmodule
"#,
        );
        let deck = format!(
            "joint noise\nx1 a b phi mirror 0 shared\n.va \"{}\" shared\n.tran 1n 32n NOISEFMAX=500meg NOISESEED=7\n.end\n",
            file.deck_path()
        );
        let result = run(&deck, 32e-9, NT);
        let x = held_samples(&result, "a", NT);
        let y = held_samples(&result, "b", NT);
        let phase = held_samples(&result, "phi", NT);
        let mirror = held_samples(&result, "mirror", NT);
        assert_ne!(x, y);
        let mut expected = 0.25;
        for k in 1..=32 {
            expected = (expected - (x[&k] - 2.0 * y[&k]) * NT * 1e13 + 0.5).rem_euclid(1.0) - 0.5;
            assert!(
                (phase[&k] - expected).abs() < 1e-9,
                "joint phase {k}: {} vs {expected}",
                phase[&k]
            );
            assert!(
                (mirror[&k] + 2.0 * expected).abs() < 1e-9,
                "joint mirror {k}"
            );
        }
        assert_noise_checkpoint(
            &Netlist::parse(&deck).unwrap(),
            &["a", "b", "phi", "mirror"],
        );
    }

    #[test]
    fn circular_noise_tracks_delayed_wraps_after_late_activation_and_gain_refresh() {
        let file = ModelFile::new(
            "lategate",
            r#"
`include "disciplines.vams"
module lategate(raw, out, en, g, n);
  inout raw, out, en, g, n; electrical raw, out, en, g, n;
  real x;
  analog begin
    x = 0.0;
    if (V(en,n)>0.5) x = white_noise(1e-18, "gated");
    I(raw,n) <+ V(raw,n) + x;
    I(out,n) <+ V(out,n) - V(g,n)*absdelay(idtmod(1e13*x, 0.25, 1.0, -0.5), 0.375n);
  end
endmodule
"#,
        );
        let deck = format!(
            "delayed wrap\nx1 p q en g 0 lategate\nVen en 0 PWL(0 0 2n 0 3n 1 32n 1)\nVg g 0 PWL(0 1 15n 1 16n -2 32n -2)\n.va \"{}\" lategate\n.tran 1n 32n NOISEFMAX=500meg NOISESEED=7\n.end\n",
            file.deck_path()
        );
        let result = run(&deck, 32e-9, NT);
        let raw = result.try_voltage_waveform_named("p").unwrap();
        let out = result.try_voltage_waveform_named("q").unwrap();
        let mut integrated = vec![0.25];
        let mut wraps = 0;
        let wrap = |x: f64| (x + 0.5).rem_euclid(1.0) - 0.5;
        for (i, &time) in result.time.iter().enumerate().skip(1) {
            let candidate = integrated[i - 1] - raw[i] * 1e13 * (time - result.time[i - 1]);
            if !(-0.5..0.5).contains(&candidate) {
                wraps += 1;
            }
            integrated.push(wrap(candidate));
            if time < 2.0 * NT {
                assert!(raw[i].abs() < 1e-15);
            }
            if time < 4.0 * NT || (15.0 * NT..16.5 * NT).contains(&time) {
                continue;
            }
            let delayed = time - 0.375 * NT;
            let j = result.time.partition_point(|t| *t < delayed);
            let gain = if time < 15.0 * NT { 1.0 } else { -2.0 };
            let expected =
                gain * wrap(integrated[j - 1] - raw[j] * 1e13 * (delayed - result.time[j - 1]));
            assert!(
                (out[i] - expected).abs() < 1e-8,
                "delayed wrap at {time:e}: {} vs {expected}",
                out[i]
            );
        }
        assert!(wraps >= 2);
        for k in 4..32 {
            let arrival = (k as f64 + 0.375) * NT;
            assert!(
                result.time.iter().any(|t| (t - arrival).abs() < 1e-7 * NT),
                "late activation missed {arrival:e}"
            );
        }
        assert_noise_checkpoint(&Netlist::parse(&deck).unwrap(), &["p", "q"]);
    }

    #[test]
    fn circular_noise_tracks_only_a_stationary_deterministic_phase() {
        let error = refused(
            "drifting",
            r#"
`include "disciplines.vams"
module drifting(p, n);
  inout p, n; electrical p, n;
  analog I(p, n) <+ V(p,n) - idtmod(1e6 + white_noise(1e-18, "a"), 0.25, 1.0);
endmodule
"#,
            "x1 p 0 drifting",
        );
        assert_shaping_refusal(
            &error,
            "analysis.tran.noise.non_rational_shaping",
            "drifting",
        );
        assert!(error.to_string().contains("deterministic phase"), "{error}");
    }

    /// `NOISY_VA`'s conductance with its white source multiplied by `gain`
    /// and its power by `power`, both free to read `g`, which is `operator`.
    fn gated(operator: &str, power: &str, gain: &str) -> String {
        format!(
            "`include \"disciplines.vams\"\n`timescale 1ns/1ps\n\
             module gated(p, n, c);\n\
             inout p, n, c; electrical p, n, c, held; real g;\n\
             analog begin\n\
             V(held) <+ {operator};\n\
             g = {operator};\n\
             I(p, n) <+ V(p, n)/1000.0 + {gain}*white_noise(1e-18*{power}, \"w\");\n\
             end\nendmodule\n"
        )
    }

    /// A noise power or gain that reads a `ddt`, an `idt` or an `idtmod` is
    /// refused before the run solves anything, by instance, module and
    /// operator. The measurement holds each at its operating-point value, and
    /// a source it switches on once stayed silent for the whole run.
    #[test]
    fn noise_that_reads_a_held_operator_is_a_typed_refusal() {
        for (name, operator) in [
            ("ddt", "ddt(1e-9*V(c))"),
            ("idt", "idt(1e6*V(c), 0.0)"),
            ("idtmod", "idtmod(1e6, 0.0, 1.0)"),
        ] {
            for (place, power, gain) in [("power", "abs(g)", "1.0"), ("gain", "1.0", "g")] {
                let error = refused("gated", &gated(operator, power, gain), "x1 p 0 p gated");
                assert_shaping_refusal(&error, "analysis.tran.noise.held_operator", "gated");
                let message = error.to_string();
                assert!(
                    message.contains(&format!("the {place} of a noise source reads `{name}`")),
                    "{name} in the {place}: {message}"
                );
            }
        }
    }

    /// Operators the refusal above must leave alone, over the same 22.36 mV
    /// source: the gain follows `V(c)`, which is 1 V for the first 2 µs and
    /// 0 V after 2.05 µs. The held samples of the first span are the ungated
    /// source's, so their σ keeps the 99% interval of
    /// [`mixed_and_runtime_module_noise_reach_the_transient`], here from 1900
    /// samples too. A `transition`, a `slew` and a one-sample `absdelay` are
    /// exactly 0 once `V(c)` is and their own ramps or delay have passed, and
    /// the noise with them.
    ///
    /// The last two cases read the refused operators as the refusal says to:
    /// through a node the module drives, or for something other than noise.
    #[test]
    fn noise_follows_the_operators_transient_noise_can_realize() {
        const RAMP: f64 = 0.05e-6;
        for (label, operator, power, gain) in [
            (
                "transition",
                "transition(V(c) > 0.5 ? 1.0 : 0.0, 0.0, 1n, 1n)",
                "1.0",
                "g",
            ),
            ("slew", "slew(V(c), 1e9, -1e9)", "1.0", "g"),
            ("absdelay", "absdelay(V(c), 1n)", "1.0", "g"),
            (
                "node of an idt",
                "idt(V(c) < 0.5 ? -1.0e6 : 0.0, 1.0)",
                "1.0",
                "V(held)",
            ),
            (
                "idtmod beside the noise",
                "idtmod(1e6, 0.0, 1.0)",
                "1.0",
                "V(c)",
            ),
        ] {
            let module = ModelFile::new("gated", &gated(operator, power, gain));
            let deck = format!(
                "* gated noise\n\
                 vc c 0 PWL(0 1 2u 1 2.05u 0)\n\
                 x1 p 0 c gated\n\
                 .va \"{}\" gated\n\
                 .tran 1n 4u NOISEFMAX=500meg NOISESEED=7\n\
                 .end\n",
                module.deck_path()
            );
            let result = run(&deck, 4.0e-6, 1.0e-9);
            let samples = held_samples(&result, "p", NT);
            let on = std_dev(&window(&samples, NT, 0.1e-6, 2.0e-6));
            assert_within(&format!("σ gated by {label}, on (V)"), on, 21.4e-3, 23.3e-3);
            if !label.starts_with("node") {
                let off = window(&samples, NT, 2.0e-6 + 2.0 * RAMP, 4.0e-6);
                assert!(
                    off.iter().all(|value| *value == 0.0),
                    "{label}: the gated source is still on after {:e} s",
                    2.0e-6 + 2.0 * RAMP
                );
            }
        }
    }

    /// A 1 kOhm conductance beside a white source of `power` times 1e-18 A²/Hz
    /// that reaches the branch through `gain`. `on` steps from 0 to 1 at 1 µs,
    /// and no node of the circuit moves until the source does: a density that
    /// starts at zero has only its own change to be followed by.
    fn moving(statements: &str, power: &str, gain: &str) -> String {
        format!(
            "`include \"disciplines.vams\"\n\
             module moving(p, n, h);\n\
             inout p, n, h; electrical p, n, h; real g, on;\n\
             analog begin\n\
             @(initial_step) on = 0.0;\n\
             @(timer(1.0e-6)) on = 1.0;\n\
             {statements}\n\
             I(p, n) <+ V(p, n)/1000.0 + {gain}*white_noise(1e-18*{power}, \"w\");\n\
             end\nendmodule\n"
        )
    }

    fn run_moving(statements: &str, power: &str, gain: &str, noise: &str) -> TransientResult {
        let module = ModelFile::new("moving", &moving(statements, power, gain));
        let deck = format!(
            "* noise that moves on its own\n\
             x1 p 0 h moving\n\
             rh h 0 1k\n\
             .va \"{}\" moving\n\
             .tran 1n 3u {noise}\n\
             .end\n",
            module.deck_path()
        );
        run(&deck, 3.0e-6, 1.0e-9)
    }

    const MOVING_NOISE: &str = "NOISEFMAX=500meg NOISESEED=7";

    /// The linear ramp from 0 at 1 µs to 1 at 2 µs.
    fn ramp(time: f64) -> f64 {
        ((time - 1.0e-6) / 1.0e-6).clamp(0.0, 1.0)
    }

    /// A noise density or gain that reads an operator with history follows the
    /// output the operator has reached, also while every node stands still.
    ///
    /// The seed fixes the unit samples, so each held sample is the sample of
    /// the same source at a constant density times `g` (a gain) or `√g` (a
    /// power), `g` the operator's closed-form output. The amplitude of a hold
    /// interval is the one of the accepted point that opens it, and an event or
    /// a delayed step falls between two accepted points at most one interval
    /// apart, so `g` lies between its values two intervals before the boundary
    /// and one after it. Every `g` here is monotone.
    #[test]
    fn noise_follows_the_output_an_operator_has_reached() {
        let reference = held_samples(&run_moving("", "1.0", "1.0", MOVING_NOISE), "p", NT);
        let step = |at: f64| move |time: f64| f64::from(time >= at);
        let settling = |time: f64| 1.0 - (-(time - 1.0e-6).max(0.0) / 1.0e-7).exp();
        // The first sample after the event at 1.05 µs, then every 100 ns:
        // y = (x + y)/2, which the output reaches along a ramp of 1 ns.
        let sampled = |time: f64| {
            let periods = (time - 1.05e-6) / 1.0e-7 + 1.0;
            let samples = periods.floor().max(0.0);
            let before = 1.0 - 0.5_f64.powf((samples - 1.0).max(0.0));
            let after = 1.0 - 0.5_f64.powf(samples);
            before + (after - before) * ((periods - samples) * 100.0).min(1.0)
        };
        type Law<'a> = &'a dyn Fn(f64) -> f64;
        let cases: [(&str, &str, &str, Law<'_>); 9] = [
            (
                "transition",
                "g = transition(on, 0.0, 1.0e-6, 1.0e-6);",
                "g",
                &ramp,
            ),
            (
                "transition in the call",
                "",
                "transition(on, 0.0, 1.0e-6, 1.0e-6)",
                &ramp,
            ),
            ("slew", "g = slew(on, 1.0e6, -1.0e6);", "g", &ramp),
            ("slew in the call", "", "slew(on, 1.0e6, -1.0e6)", &ramp),
            ("absdelay", "g = absdelay(on, 0.5e-6);", "g", &step(1.5e-6)),
            (
                "laplace_nd",
                "g = laplace_nd(on, '{1.0}, '{1.0, 1.0e-7});",
                "g",
                &settling,
            ),
            (
                "zi_nd",
                "g = zi_nd(on, '{0.5}, '{1.0, -0.5}, 1.0e-7, 1.0e-9, 5.0e-8);",
                "g",
                &sampled,
            ),
            ("an event-controlled variable", "", "on", &step(1.0e-6)),
            ("the time", "", "($abstime/3.0e-6)", &|time: f64| {
                time / 3.0e-6
            }),
        ];
        for (label, statements, operator, law) in cases {
            for (power, gain) in [(operator, "1.0"), ("1.0", operator)] {
                let label = format!(
                    "{label} in the {}",
                    if gain == "1.0" { "power" } else { "gain" }
                );
                let result = run_moving(statements, power, gain, MOVING_NOISE);
                let moving = held_samples(&result, "p", NT);
                for (&boundary, &unit) in reference.iter().filter(|(boundary, _)| **boundary > 1) {
                    let time = boundary as f64 * NT;
                    let bound = |time: f64| {
                        let g = law(time.max(0.0));
                        unit.abs() * if gain == "1.0" { g.sqrt() } else { g }
                    };
                    // A thousandth of an interval more, for the rounding of the
                    // times, which `√g` magnifies where `g` starts from zero.
                    let (low, high) = (bound(time - 2.001 * NT), bound(time + 1.001 * NT));
                    let value = moving[&boundary] * unit.signum();
                    // The solve is linear: a few units of the last place.
                    let rounding = 1.0e-12 * unit.abs();
                    assert!(
                        (low - rounding..=high + rounding).contains(&value),
                        "{label} at {time:e} s: {value:e} V is outside [{low:e}, {high:e}] V"
                    );
                }
            }
        }
    }

    /// Measuring a density reads the operators it depends on and advances none:
    /// a `transition` the noise reads has the same output with the noise on as
    /// with it off, which is its closed form at every accepted point.
    #[test]
    fn a_transition_has_one_waveform_whether_the_noise_that_reads_it_is_on_or_off() {
        let statements = "g = transition(on, 0.0, 1.0e-6, 1.0e-6); V(h) <+ g;";
        for noise in ["", MOVING_NOISE] {
            let result = run_moving(statements, "g", "1.0", noise);
            let waveform = result.try_voltage_waveform_named("h").unwrap();
            assert!(result.time.len() > 1000);
            for (&time, &value) in result.time.iter().zip(waveform) {
                assert!(
                    (value - ramp(time)).abs() <= 1.0e-9,
                    "noise '{noise}' at {time:e} s: {value:e} against {:e}",
                    ramp(time)
                );
            }
        }
    }

    #[test]
    fn absdelay_tracks_bias_refresh_without_restarting_the_history() {
        let file = ModelFile::new(
            "delaygain",
            r#"
`include "disciplines.vams"
module delaygain(raw, out, g, n);
  inout raw, out, g, n; electrical raw, out, g, n;
  real x;
  analog begin
    x = white_noise(1e-18, "a");
    I(raw, n) <+ V(raw, n) + x;
    I(out, n) <+ V(out, n) + V(g, n)*absdelay(x, 3n);
  end
endmodule
"#,
        );
        let deck = format!(
            "gain refresh\nx1 p q g 0 delaygain\nVg g 0 PWL(0 1 7n 1 8n -2 16n -2)\n.va \"{}\" delaygain\n.tran 1n 16n NOISEFMAX=500meg NOISESEED=7\n.end\n",
            file.deck_path()
        );
        let result = run(&deck, 16e-9, NT);
        let raw = held_samples(&result, "p", NT);
        let delayed = held_samples(&result, "q", NT);
        for k in (4..=7).chain(9..=16) {
            let gain = if k < 8 { 1.0 } else { -2.0 };
            assert!(
                (delayed[&k] - gain * raw[&(k - 3)]).abs() < 1e-12,
                "bias refresh at {k}"
            );
        }
    }

    /// A filter whose input map moves with the bias cannot be continued from
    /// the state integrated under the old one, and is refused by name.
    #[test]
    fn bias_dependent_shaping_is_a_typed_refusal() {
        let error = refused(
            "driftshape",
            r#"
`include "disciplines.vams"
module driftshape(p, n, c);
  inout p, n, c; electrical p, n, c;
  analog I(p, n) <+ V(p, n)/1000.0 + idt(V(c)*white_noise(1e-18, "s"), 0.0);
endmodule
"#,
            "x1 p 0 c driftshape\nVc c 0 PWL(0 1 1u 2)",
        );
        assert_shaping_refusal(
            &error,
            "analysis.tran.noise.bias_dependent_shaping",
            "driftshape",
        );
        assert!(error.to_string().contains("t="), "{error}");
    }

    #[test]
    fn checkpoint_preserves_rational_and_operator_histories() {
        let shaped = ModelFile::new("shaped", SHAPED);
        let file = ModelFile::new(
            "histories",
            r#"
`include "disciplines.vams"
module histories(raw, delayed, sampled, phase, n);
  inout raw, delayed, sampled, phase, n; electrical raw, delayed, sampled, phase, n;
  real x, y;
  analog begin
    x = white_noise(1e-18, "a");
    y = zi_nd(x, '{1.0}, '{1.0, -0.5}, 2.5n, 0.25n, 0.375n);
    I(raw, n) <+ V(raw, n) + x;
    I(delayed, n) <+ V(delayed, n) + absdelay(y, 1.25n);
    I(sampled, n) <+ V(sampled, n) + y;
    I(phase, n) <+ V(phase, n) - idtmod(1e13*x, 0.25, 1.0, -0.5);
  end
endmodule
"#,
        );
        let deck = format!(
            "checkpoint noise\nx1 p q r phi 0 histories\nx2 lp 0 shaped\n.va \"{}\" histories\n.va \"{}\" shaped\n.tran 1n 32n NOISEFMAX=500meg NOISESEED=7\n.end\n",
            file.deck_path(),
            shaped.deck_path()
        );
        assert_noise_checkpoint(
            &Netlist::parse(&deck).unwrap(),
            &["p", "q", "r", "phi", "lp"],
        );
    }

    /// A run resumed while a `transition`, a `slew` and an `absdelay` are part
    /// of the way through injects the noise the uninterrupted run does, from an
    /// analog module and from one with a digital part.
    #[test]
    fn a_checkpoint_resumes_noise_that_reads_the_output_an_operator_has_reached() {
        let body = "real on, g;\n\
             analog begin\n\
             @(initial_step) on = 0.0;\n\
             @(timer(2n)) on = 1.0;\n\
             I(p, n) <+ V(p, n)\n\
             + white_noise(1e-18*(1.0 + transition(on, 0.0, 20n, 20n)), \"a\");\n\
             I(q, n) <+ V(q, n)\n\
             + (1.0 + slew(on, 5.0e7, -5.0e7))*white_noise(1e-18, \"b\");\n\
             g = absdelay(slew(on, 5.0e7, -5.0e7), 1n);\n\
             I(r, n) <+ V(r, n) + white_noise(1e-18*(1.0 + g), \"c\");\n\
             end\nendmodule\n";
        let analog = ModelFile::new(
            "partway",
            &format!(
                "`include \"disciplines.vams\"\n\
                 module partway(p, q, r, n);\n\
                 inout p, q, r, n; electrical p, q, r, n; {body}"
            ),
        );
        let mixed = ModelFile::new(
            "partway_mixed",
            &format!(
                "`include \"disciplines.vams\"\n`timescale 1ns/1ps\n\
                 module partway_mixed(p, q, r, n);\n\
                 inout p, q, r, n; electrical p, q, r, n; reg clock;\n\
                 initial clock = 1'b0;\n\
                 always #3 clock = ~clock;\n{body}"
            ),
        );
        for (module, file) in [("partway", &analog), ("partway_mixed", &mixed)] {
            let deck = format!(
                "resumed noise\nx1 p q r 0 {module}\n.va \"{}\" {module}\n\
                 .tran 1n 32n NOISEFMAX=500meg NOISESEED=7\n.end\n",
                file.deck_path()
            );
            assert_noise_checkpoint(&Netlist::parse(&deck).unwrap(), &["p", "q", "r"]);
        }
    }

    #[test]
    fn checkpoint_replays_flicker_and_rejects_a_changed_noise_horizon() {
        let file = ModelFile::new(
            "flick",
            r#"
`include "disciplines.vams"
module flick(p,n);
  inout p,n; electrical p,n;
  analog I(p,n) <+ V(p,n) + flicker_noise(1e-18, 1.0, "f");
endmodule
"#,
        );
        let deck = format!(
            "checkpoint flicker\nx1 p 0 flick\n.va \"{}\" flick\n.tran 1n 32n NOISEFMAX=500meg NOISESEED=7\n.end\n",
            file.deck_path()
        );
        let netlist = Netlist::parse(&deck).unwrap();
        let checkpoint = assert_noise_checkpoint(&netlist, &["p"]);
        let error = engine()
            .run_tran_resume_with_abort(&netlist, &checkpoint, 35e-9, 0.25e-9, &NoAbort)
            .unwrap_err();
        assert_checkpoint_refusal(&error, "stale horizon");
        assert!(error.to_string().contains("horizon"), "{error}");
    }

    /// A flicker exponent is frozen at installation: the train realizes the
    /// slope it was drawn for, so a bias that moves the exponent refuses the
    /// run by name rather than injecting a spectrum the module no longer
    /// states.
    #[test]
    fn a_bias_dependent_flicker_exponent_is_a_typed_refusal() {
        let model = ModelFile::new(
            "driftflick",
            r#"
`include "disciplines.vams"
module driftflick(p, n, c);
  inout p, n, c; electrical p, n, c;
  analog I(p, n) <+ V(p, n)/1000.0 + flicker_noise(1e-20, 1.0 + V(c), "d");
endmodule
"#,
        );
        let deck = format!(
            "* bias-dependent flicker exponent\n\
             x1 p 0 c driftflick\n\
             Vc c 0 PWL(0 0 1u 0.5)\n\
             .va \"{}\" driftflick\n\
             .tran 1n 2u NOISEFMAX=500meg NOISESEED=7\n\
             .end\n",
            model.deck_path()
        );
        let netlist = Netlist::parse(&deck).expect("the deck parses");
        let error = engine()
            .run_tran(&netlist, 2.0e-6, 1.0e-9)
            .expect_err("a moving exponent must be refused");
        let SimulationError::UnsupportedCapability(refusal) = &error else {
            panic!("expected a capability refusal, got {error}");
        };
        assert_eq!(
            refusal.capability,
            "analysis.tran.noise.bias_dependent_spectrum"
        );
        assert_eq!(error.descriptor().analysis_kind, Some(AnalysisKind::Tran));
        assert_eq!(error.instance_name(), Some("x1"));
        assert_eq!(refusal.module.as_deref(), Some("driftflick"));
    }

    /// Test 7: a run is a function of its seed. Two identical runs are bit
    /// identical, and a run whose tight RELTOL rejects steps the default run
    /// accepts holds, at every one of its accepted times, the very sample the
    /// default run holds over the same interval: samples are functions of
    /// their index, and amplitudes move only at accepted points.
    ///
    /// The rejections are the capacitor's charge-truncation test — ngspice's
    /// LTE — at the pulse edges, which the run counts as timestep reductions.
    #[test]
    fn the_injected_samples_survive_rejected_steps() {
        assert_samples_survive_rejected_steps("noisy_va", NOISY_VA);
    }

    /// Test 7 for a shaped process: its filter state advances only at
    /// accepted points, so a rejected step restamps the sample the accepted
    /// one will see.
    #[test]
    fn shaped_samples_survive_rejected_steps() {
        assert_samples_survive_rejected_steps("shaped", SHAPED);
    }

    fn assert_samples_survive_rejected_steps(module: &str, source: &str) {
        let model = ModelFile::new(module, source);
        let deck = |options: &str| {
            format!(
                "* determinism across rejected steps\n\
                 {options}\n\
                 x1 p 0 {module}\n\
                 V1 in 0 PULSE(0 1 100n 1n 1n 200n 400n)\n\
                 R1 in c 1k\n\
                 C1 c 0 10p\n\
                 .va \"{}\" {module}\n\
                 .tran 1n 1u NOISEFMAX=500meg NOISESEED=7\n\
                 .end\n",
                model.deck_path()
            )
        };
        let run_counting = |options: &str| {
            let netlist = Netlist::parse(&deck(options)).expect("the deck parses");
            let engine = engine();
            let result = engine
                .run_tran(&netlist, 1.0e-6, 1.0e-9)
                .unwrap_or_else(|error| panic!("the deck must run: {error}"));
            (result, engine.convergence_quality().timestep_reductions)
        };

        let (first, default_rejections) = run_counting("");
        let (again, _) = run_counting("");
        assert_eq!(
            first.time, again.time,
            "the same seed replays the same grid"
        );
        assert_eq!(
            first.try_voltage_waveform_named("p"),
            again.try_voltage_waveform_named("p"),
            "the same seed replays the same samples bit for bit"
        );

        let (tight, rejections) = run_counting(".OPTIONS RELTOL=1e-7");
        println!("rejected steps: {default_rejections} at default RELTOL, {rejections} tight");
        assert!(
            rejections > default_rejections,
            "the tight run must reject steps the default run accepts"
        );
        let reference = held_samples(&first, "p", NT);
        let waveform = tight
            .try_voltage_waveform_named("p")
            .expect("p is retained");
        let mut compared = 0usize;
        for (time, value) in tight.time.iter().zip(waveform).skip(1) {
            // The hold interval `((j-1)·NT, j·NT]` holding this time.
            let boundary = (time / NT - 1.0e-9).ceil() as usize;
            let expected = reference[&boundary];
            assert!(
                (value - expected).abs() <= 1.0e-12 * expected.abs(),
                "at t={time:e} s the tight run holds {value:e}, the default run {expected:e}"
            );
            compared += 1;
        }
        assert!(
            compared > reference.len(),
            "the tight run must accept points the default run did not ({compared} against {})",
            reference.len()
        );
    }
}

// ---------------------------------------------------------------------------
// Generated devices
// ---------------------------------------------------------------------------

#[cfg(all(
    feature = "veriloga-model-diode-cmc",
    feature = "veriloga-builtins-noise"
))]
mod generated {
    use super::*;

    /// Test 5: a generated device's grouped shot noise reaches the transient.
    ///
    /// `DIODE_CMC`, given a 1 mm² junction so it conducts tens of µA, is
    /// forward biased by an ideal source and its cathode is held at ground by
    /// a 0 V sensing source, so both ends of its junction
    /// are AC grounds: every ampere of its shot-noise current flows through
    /// the sensing source, whatever the junction's own resistance and
    /// capacitance. The sensed current's variance is therefore the density
    /// `2qI` times the band `fmax`, the `2qI·R²·fmax` of a unit
    /// transresistance. The run is 16 µs rather than the suite's usual 2 µs:
    /// 15900 independent held samples make the variance estimate's relative
    /// standard error `sqrt(2/15900)` = 1.1%, so ±5% is a 4.5σ interval.
    #[test]
    fn generated_grouped_noise_reaches_the_transient() {
        const NT: f64 = 1.0e-9;
        const FMAX: f64 = 5.0e8;
        let netlist = Netlist::parse(
            "* generated grouped shot noise\n\
             V1 a 0 0.75\n\
             X1 a k DIODE_CMC AB=1e-6\n\
             Vsense k 0 0\n\
             .tran 1n 16u NOISEFMAX=500meg NOISESEED=7\n\
             .end\n",
        )
        .expect("the deck parses");
        let result = engine()
            .run_tran(&netlist, 16.0e-6, 1.0e-9)
            .unwrap_or_else(|error| panic!("the deck must run: {error}"));
        let current = result
            .try_branch_current_waveform_named("Vsense")
            .expect("the sensing source's current is retained");
        let bias = current[0].abs();
        assert!(bias > 1.0e-6, "the diode must conduct: {bias:e} A");
        let samples: Vec<f64> = result
            .time
            .iter()
            .zip(current)
            .filter(|(time, _)| {
                let boundary = (*time / NT).round();
                boundary > 100.0 && (*time - boundary * NT).abs() <= 1.0e-6 * NT
            })
            .map(|(_, value)| *value)
            .collect();
        assert!(
            samples.len() >= 15_800,
            "found {} held samples",
            samples.len()
        );
        let centre = samples.iter().sum::<f64>() / samples.len() as f64;
        let variance =
            samples.iter().map(|v| (v - centre).powi(2)).sum::<f64>() / samples.len() as f64;
        let charge = 1.602_176_634e-19;
        let expected = 2.0 * charge * bias * FMAX;
        let ratio = variance / expected;
        println!("σ²/(2qI·fmax) = {ratio} at I = {bias:e} A");
        assert!(
            (0.95..=1.05).contains(&ratio),
            "the sensed shot-noise variance is {ratio} of 2qI·fmax"
        );
    }
}
