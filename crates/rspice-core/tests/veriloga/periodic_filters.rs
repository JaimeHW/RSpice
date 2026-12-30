//! Verilog-A `laplace_*` and `zi_*` filters in a shooting periodic steady state and the
//! small-signal analyses around it, against closed forms.

use num_complex::Complex64;
use rspice_core::analysis::PssConfig;
use rspice_core::analysis::pac::{PacConfig, PacSweepType};
use rspice_core::analysis::stb::{StbConfig, StbSweepType};
use rspice_core::engine::{
    Engine, PeriodicNoiseRequest, PeriodicNoiseSidebands, PssOperatingPoint, SimulationConfig,
};
use rspice_core::netlist::StbCarrier;
use rspice_core::{Netlist, NoAbort};
use std::f64::consts::TAU;
use std::sync::atomic::{AtomicU64, Ordering};

/// The drive's fundamental.
const F0: f64 = 1.0e3;
/// The drive: a mean and a sine.
const MEAN: f64 = 0.5;
const SINE: f64 = 0.1;
/// What the orbit's states, and each small-signal answer, are certified
/// within: the default relative tolerance and the absolute one of a voltage.
const RELTOL: f64 = 1.0e-3;
const VNTOL: f64 = 1.0e-6;

/// A circuit with one module in a file of its own, which goes with it, and its
/// orbit.
struct Orbit {
    path: std::path::PathBuf,
    engine: Engine,
    netlist: Netlist,
    point: PssOperatingPoint,
    deck: String,
}

impl Orbit {
    /// `body` with the module `source`, driven at `a` by `V1` through `Rs`.
    fn of(body: &str, source: &str) -> Self {
        Self::solved(body, source).unwrap_or_else(|(error, deck)| panic!("{error}\n{deck}"))
    }

    /// [`Orbit::of`], or why there is none and the deck.
    fn solved(body: &str, source: &str) -> Result<Self, (String, String)> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "rspice-periodic-filter-{}-{}.va",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let module = format!("`include \"disciplines.vams\"\n{source}");
        std::fs::write(&path, module).expect("write the module");
        let deck = format!(
            "filter\nV1 in 0 SIN({MEAN} {SINE} 1k)\nRs in a 10k\nRl c 0 1k noisy=0\n{body}\n\
             .hdl \"{}\"\n.end\n",
            path.to_string_lossy().replace('\\', "/")
        );
        let netlist = Netlist::parse(&deck).unwrap_or_else(|error| panic!("{error}\n{deck}"));
        let engine = Engine::new(SimulationConfig::default());
        let config = PssConfig::new(F0).with_harmonics(8);
        match engine.run_pss_operating_point_with_abort(&netlist, config, &NoAbort) {
            Ok(point) => Ok(Self {
                path,
                engine,
                netlist,
                point,
                deck,
            }),
            Err(error) => {
                let _ = std::fs::remove_file(&path);
                Err((error.to_string(), deck))
            }
        }
    }

    /// The mean and the first `harmonics` amplitudes of V(c), each of
    /// `e^(jkω₀t)`'s real part.
    fn harmonics(&self, harmonics: usize) -> Vec<Complex64> {
        let orbit = &self.point.analysis().result;
        let node = orbit
            .node_names
            .iter()
            .position(|name| name.eq_ignore_ascii_case("c"))
            .expect("V(c) is solved");
        let values = &orbit.waveforms[node].values;
        let end = *orbit.time.last().expect("a period");
        (0..=harmonics)
            .map(|k| {
                let turned = |index: usize| {
                    let angle = -TAU * k as f64 * F0 * orbit.time[index];
                    Complex64::from_polar(values[index], angle)
                };
                let area: Complex64 = (1..orbit.time.len())
                    .map(|index| {
                        let step = orbit.time[index] - orbit.time[index - 1];
                        0.5 * step * (turned(index) + turned(index - 1))
                    })
                    .sum();
                area / (end - orbit.time[0]) * if k == 0 { 1.0 } else { 2.0 }
            })
            .collect()
    }

    /// V(c) at each sideband from −1 to 1 for a unit sine of `V1` at each of
    /// `frequencies`, which are evenly apart.
    fn transfers(&self, frequencies: &[f64]) -> Vec<[Complex64; 3]> {
        let (first, last) = (frequencies[0], frequencies[frequencies.len() - 1]);
        let config = PacConfig::new()
            .with_sweep(first, last, frequencies.len())
            .with_sweep_type(PacSweepType::Linear)
            .with_sidebands(-1, 1)
            .with_input_source("V1")
            .with_output_node("c");
        let pac = self
            .engine
            .run_pac_from_pss_with_abort(&self.netlist, config, &self.point, &NoAbort)
            .unwrap_or_else(|error| panic!("{error}\n{}", self.deck));
        (0..frequencies.len())
            .map(|index| {
                [-1, 0, 1].map(|sideband| {
                    let matrix = &pac.result.conversion_matrix;
                    matrix
                        .get(index, sideband, 0)
                        .expect("the sideband is there")
                })
            })
            .collect()
    }

    /// The density of V(c)'s noise at each of `frequencies`.
    fn noise(&self, frequencies: &[f64]) -> Vec<f64> {
        let request = PeriodicNoiseRequest {
            sampling: None,
            offsets: frequencies,
            output_node: "c",
            output_ref: None,
            input_source: None,
            max_sideband: 4,
            sidebands: PeriodicNoiseSidebands {
                input: 0,
                output: 0,
            },
        };
        self.engine
            .run_pnoise_from_pss_request_with_abort(&self.netlist, &request, &self.point, &NoAbort)
            .unwrap_or_else(|error| panic!("{error}\n{}", self.deck))
            .output_noise
    }

    /// The loop gain `probe` breaks at each of `frequencies`.
    fn loop_gains(&self, probe: &str, frequencies: &[f64]) -> Vec<Complex64> {
        frequencies
            .iter()
            .map(|&frequency| {
                let mut config = StbConfig::new()
                    .with_sweep(frequency, frequency, 1)
                    .with_sweep_type(StbSweepType::Linear)
                    .with_probe(probe);
                config.carrier = StbCarrier::Shooting;
                self.engine
                    .run_stb_from_pss_with_abort(&self.netlist, config, &self.point, &NoAbort)
                    .unwrap_or_else(|error| panic!("{error}\n{}", self.deck))
                    .loop_gains[0]
            })
            .collect()
    }
}

impl Drop for Orbit {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// A module from `a` to `c` whose output is `behaviour`.
fn module(behaviour: &str) -> String {
    format!(
        "module shape(a, c);\n\
         inout a, c;\n\
         electrical a, c;\n\
         parameter integer on = 1;\n\
         real y;\n\
         analog begin\n{behaviour}\nend\n\
         endmodule\n"
    )
}

/// `num(s)/den(s)`, coefficients in rising powers.
fn ratio(num: &[f64], den: &[f64], s: Complex64) -> Complex64 {
    let value = |coefficients: &[f64]| {
        coefficients
            .iter()
            .rev()
            .fold(Complex64::new(0.0, 0.0), |sum, c| sum * s + c)
    };
    value(num) / value(den)
}

/// The coefficients as a Verilog-A array.
fn array(coefficients: &[f64]) -> String {
    let terms: Vec<_> = coefficients.iter().map(|c| format!("{c:e}")).collect();
    format!("{{{}}}", terms.join(", "))
}

/// `1 + s/(Qω) + (s/ω)²`, for a corner at `frequency` hertz.
fn quadratic(frequency: f64, quality: f64) -> [f64; 3] {
    let w = TAU * frequency;
    [1.0, 1.0 / (quality * w), 1.0 / (w * w)]
}

/// The orbit's V(c) is the drive through `transfer`, and nothing else. A
/// waveform within `ε` of the exact one at every instant has a mean within
/// `ε` and an amplitude within `2ε`, and `ε` is what the orbit is certified
/// within, of the output's peak.
fn assert_orbit(label: &str, orbit: &Orbit, transfer: impl Fn(Complex64) -> Complex64) {
    let mean = transfer(Complex64::new(0.0, 0.0)) * MEAN;
    // A sine is the real part of −j·e^(jωt).
    let first = transfer(Complex64::new(0.0, TAU * F0)) * Complex64::new(0.0, -SINE);
    let within = RELTOL * (mean.norm() + first.norm()) + VNTOL;
    let zero = Complex64::new(0.0, 0.0);
    for (k, (got, want)) in orbit
        .harmonics(4)
        .into_iter()
        .zip([mean, first, zero, zero, zero])
        .enumerate()
    {
        let allowed = if k == 0 { within } else { 2.0 * within };
        assert!(
            (got - want).norm() <= allowed,
            "{label}, harmonic {k}: {got} against {want}, beyond {allowed:e}\n{}",
            orbit.deck
        );
    }
}

/// `got` is `want` to what a small-signal answer is certified to.
fn assert_answer(label: &str, got: Complex64, want: Complex64) {
    let allowed = RELTOL * want.norm() + VNTOL;
    assert!(
        (got - want).norm() <= allowed,
        "{label}: {got} against {want}, beyond {allowed:e}"
    );
}

/// One pole, two of quality 30 beside the fundamental, a notch at it, one
/// that passes its input's fast part a hundredfold, five of a Butterworth
/// low-pass, two at a gigahertz, and one that settles in two hundred
/// periods: each a filter of the drive, and shooting waits for none of them.
/// The same transfers answer periodic AC beside the drive's frequency, and
/// carry the noise of the resistor before the module.
#[test]
fn a_filters_orbit_and_small_signals_are_its_transfer() {
    let [_, q, w2] = quadratic(F0, 0.5);
    let butterworth = {
        let w: f64 = TAU * 4.0e3;
        let c = [
            1.0,
            3.236_067_977_499_79,
            5.236_067_977_499_79,
            5.236_067_977_499_79,
            3.236_067_977_499_79,
            1.0,
        ];
        let mut scale = 1.0;
        c.map(|c| {
            let term = c * scale;
            scale /= w;
            term
        })
    };
    let shapes: [(&str, &[f64], &[f64]); 7] = [
        ("one pole", &[1.0], &[1.0, 1.0e-4]),
        ("quality 30", &[1.0], &quadratic(1.05e3, 30.0)),
        ("notch", &[1.0, 0.0, w2], &[1.0, q, w2]),
        ("lead", &[1.0, 1.0e-3], &[1.0, 1.0e-5]),
        ("butterworth", &[1.0], &butterworth),
        ("gigahertz", &[1.0], &quadratic(1.0e9, 0.7)),
        ("slow", &[1.0], &[1.0, 0.2]),
    ];
    let frequencies = [100.0, 1.2e3, 2.3e3];
    // The resistor before the module, which draws no current.
    let thermal = 4.0 * 1.380_649e-23 * 300.15 * 10.0e3;
    for (label, num, den) in shapes {
        let source = module(&format!(
            "V(c) <+ laplace_nd(V(a), {}, {});",
            array(num),
            array(den)
        ));
        let orbit = Orbit::of("X1 a c shape", &source);
        let transfer = |s: Complex64| ratio(num, den, s);
        assert_orbit(label, &orbit, transfer);
        let answers = orbit.transfers(&frequencies);
        let noise = orbit.noise(&frequencies);
        for (index, frequency) in frequencies.into_iter().enumerate() {
            let want = transfer(Complex64::new(0.0, TAU * frequency));
            let label = format!("{label} at {frequency} Hz");
            assert_answer(&label, answers[index][1], want);
            for converted in [answers[index][0], answers[index][2]] {
                assert_answer(&label, converted, Complex64::new(0.0, 0.0));
            }
            let want = thermal * want.norm_sqr();
            assert!(
                (noise[index] - want).abs() <= 2.0 * RELTOL * want,
                "{label}: noise {} against {want}",
                noise[index]
            );
        }
    }
}

/// Where a filter stands changes nothing about how the period carries it: a
/// loop closed inside the module or through the circuit, one filter in
/// another's input, its output's rate, its input's rate, two instances in a
/// row, three in parallel, one a parameter runs and one it leaves out, and
/// roots in place of coefficients.
#[test]
fn a_filter_is_carried_wherever_it_stands() {
    let pole = |s: Complex64| 1.0 / (1.0 + s * 1.0e-4);
    let lead = |s: Complex64| (1.0 + s * 1.0e-3) / (1.0 + s * 1.0e-5);
    let root = {
        let (w, q) = (TAU * 1.05e3, 30.0);
        Complex64::new(-0.5 / q, (1.0 - 0.25 / (q * q)).sqrt()) * w
    };
    type Transfer = Box<dyn Fn(Complex64) -> Complex64>;
    let one = "X1 a c shape";
    let shapes: [(&str, &str, String, Transfer); 10] = [
        (
            "loop in the module",
            one,
            "V(c) <+ 10*laplace_nd(V(a)-V(c), {1}, {1, 1e-4});".into(),
            Box::new(move |s| 10.0 * pole(s) / (1.0 + 10.0 * pole(s))),
        ),
        (
            "loop that passes its input at once",
            one,
            "V(c) <+ 2*laplace_nd(V(a)-V(c), {1, 1e-3}, {1, 1e-5});".into(),
            Box::new(move |s| 2.0 * lead(s) / (1.0 + 2.0 * lead(s))),
        ),
        (
            "nested",
            one,
            "V(c) <+ laplace_nd(laplace_nd(V(a), {1}, {1, 1e-4}), {1, 1e-3}, {1, 1e-5});".into(),
            Box::new(move |s| lead(s) * pole(s)),
        ),
        (
            "rate of the output",
            one,
            "V(c) <+ 1e-4*ddt(laplace_nd(V(a), {1}, {1, 1e-4}));".into(),
            Box::new(move |s| 1.0e-4 * s * pole(s)),
        ),
        (
            // The trapezoidal method has the rate of a driven node alternate.
            "rate in the input",
            "X1 a c shape\n.options method=gear",
            "V(c) <+ laplace_nd(1e-4*ddt(V(a)), {1}, {1, 1e-4});".into(),
            Box::new(move |s| 1.0e-4 * s * pole(s)),
        ),
        (
            "two in a row",
            "X1 a b shape\nX2 b c shape\nRb b 0 1k",
            "V(c) <+ laplace_nd(V(a), {1}, {1, 1e-4});".into(),
            Box::new(move |s| pole(s) * pole(s)),
        ),
        (
            // Three times 1 mA/V into 1 kΩ and three times 1 mS.
            "three in parallel",
            "X1 a c shape m=3",
            "I(c) <+ 1m*V(c) - 1m*laplace_nd(V(a), {1}, {1, 1e-4});".into(),
            Box::new(move |s| 0.75 * pole(s)),
        ),
        (
            "switched on",
            one,
            "if (on) y = laplace_nd(V(a), {1}, {1, 1e-4}); else y = 0.5*V(a);\nV(c) <+ y;".into(),
            Box::new(pole),
        ),
        (
            "switched off",
            "X1 a c shape on=0",
            "if (on) y = laplace_nd(V(a), {1}, {1, 1e-4}); else y = 0.5*V(a);\nV(c) <+ y;".into(),
            Box::new(|_| Complex64::new(0.5, 0.0)),
        ),
        (
            "roots",
            one,
            format!(
                "V(c) <+ laplace_zp(V(a), {{-3e3, 0}}, {{{re:e}, {im:e}, {re:e}, {minus:e}}});",
                re = root.re,
                im = root.im,
                minus = -root.im
            ),
            Box::new(move |s| (1.0 + s / 3.0e3) / ((1.0 - s / root) * (1.0 - s / root.conj()))),
        ),
    ];
    for (label, body, behaviour, transfer) in shapes {
        let orbit = Orbit::of(body, &module(&behaviour));
        assert_orbit(label, &orbit, &transfer);
        let frequencies = [100.0, 2.3e3];
        for (frequency, got) in frequencies.into_iter().zip(orbit.transfers(&frequencies)) {
            let want = transfer(Complex64::new(0.0, TAU * frequency));
            let got = got[1];
            assert_answer(&format!("{label} at {frequency} Hz"), got, want);
        }
    }
}

/// A filter's output that multiplies the drive converts a signal by both of
/// its harmonics, and the filter acts on what was converted before it: with
/// `y = v·H[v]` around `v = m + a·sin(ω₀t)`, a signal at `f` appears there
/// as `m·(H(0) + H(f))`, and beside it as `(a/2)·(H(±f₀) + H(f))` turned by a
/// quarter period.
#[test]
fn a_filter_beside_its_input_converts_by_its_own_transfer() {
    let source = module("V(c) <+ V(a)*laplace_nd(V(a), {1, 1e-3}, {1, 1e-4});");
    let orbit = Orbit::of("X1 a c shape", &source);
    let transfer = |frequency: f64| {
        ratio(
            &[1.0, 1.0e-3],
            &[1.0, 1.0e-4],
            Complex64::new(0.0, TAU * frequency),
        )
    };
    let frequencies = [100.0, 700.0];
    for (frequency, got) in frequencies.into_iter().zip(orbit.transfers(&frequencies)) {
        let here = transfer(frequency);
        // sin(ω₀t) = (e^(jω₀t) − e^(−jω₀t))/2j.
        let half = Complex64::new(0.0, -0.5 * SINE);
        let want = [
            -half * (transfer(-F0) + here),
            MEAN * (transfer(0.0) + here),
            half * (transfer(F0) + here),
        ];
        for (sideband, (got, want)) in (-1..=1).zip(got.into_iter().zip(want)) {
            assert_answer(&format!("sideband {sideband} at {frequency} Hz"), got, want);
        }
    }
}

/// Noise in a filter's input leaves through the filter, with the resistor's
/// that it adds to.
#[test]
fn noise_in_a_filters_input_leaves_through_it() {
    let source = module("V(c) <+ laplace_nd(V(a) + white_noise(4e-16), {1}, {1, 1e-4});");
    let orbit = Orbit::of("X1 a c shape", &source);
    let frequencies = [100.0, 2.3e3];
    let thermal = 4.0 * 1.380_649e-23 * 300.15 * 10.0e3;
    for (frequency, got) in frequencies.into_iter().zip(orbit.noise(&frequencies)) {
        let passed = ratio(&[1.0], &[1.0, 1.0e-4], Complex64::new(0.0, TAU * frequency));
        let want = (4.0e-16 + thermal) * passed.norm_sqr();
        assert!(
            (got - want).abs() <= 2.0 * RELTOL * want,
            "noise at {frequency} Hz: {got} against {want}"
        );
    }
}

/// The loop gain a probe breaks is the filter's transfer times the gain
/// around it: ten through the module, and half through the two resistors that
/// add its output to the drive.
#[test]
fn a_loop_through_a_filter_has_its_transfer_for_gain() {
    let source = module("V(c) <+ -10*laplace_nd(V(a), {1}, {1, 1e-4});");
    let orbit = Orbit::of("X1 a c shape\nVp c d 0\nRf d a 10k", &source);
    let gain = |s: Complex64| 5.0 / (1.0 + s * 1.0e-4);
    assert_orbit("loop", &orbit, |s| -gain(s) / (1.0 + gain(s)));
    let frequencies = [200.0, 1.7e3, 9.0e3];
    let gains = orbit.loop_gains("Vp", &frequencies);
    for (frequency, got) in frequencies.into_iter().zip(gains) {
        let want = gain(Complex64::new(0.0, TAU * frequency));
        assert_answer(&format!("loop gain at {frequency} Hz"), got, want);
    }
}

/// A `zi_*` filter's coefficients in powers of `z⁻¹`, how many samples it
/// takes a period, its first, and how long its output is on the way to each.
struct Sampler<'a> {
    num: &'a [f64],
    den: &'a [f64],
    samples: usize,
    first: f64,
    transition: f64,
}

impl Sampler<'_> {
    fn interval(&self) -> f64 {
        1.0 / (F0 * self.samples as f64)
    }

    /// The module that has it between `a` and `c`.
    fn module(&self) -> String {
        module(&format!(
            "y = zi_nd(V(a), {}, {}, {:e}, {:e}, {:e});\nV(c) <+ y;",
            array(self.num),
            array(self.den),
            self.interval(),
            self.transition,
            self.first,
        ))
    }

    /// What it makes of `e^(jωt)` at the frequency `out` radians a second,
    /// which lies a whole number of sampling frequencies from `input`: the
    /// samples through its transfer, each held to the next and reached by a
    /// ramp.
    fn transfer(&self, input: f64, out: f64) -> Complex64 {
        let turn = |angle: f64| Complex64::from_polar(1.0, angle);
        // The mean over the last `span` seconds.
        let mean = |span: f64| {
            let angle = out * span;
            if angle == 0.0 {
                Complex64::new(1.0, 0.0)
            } else {
                (1.0 - turn(-angle)) / Complex64::new(0.0, angle)
            }
        };
        ratio(self.num, self.den, turn(-input * self.interval()))
            * mean(self.interval())
            * mean(self.transition)
            * turn((input - out) * self.first)
    }

    /// The drive's harmonic `k` through it: every harmonic of the drive a
    /// whole number of sampling frequencies below `k`.
    fn harmonic(&self, k: i32) -> Complex64 {
        let w = TAU * F0;
        let sine = Complex64::new(0.0, -0.5 * SINE);
        [(0, Complex64::new(MEAN, 0.0)), (1, sine), (-1, sine.conj())]
            .into_iter()
            .filter(|(from, _)| (k - from) % self.samples as i32 == 0)
            .map(|(from, size)| size * self.transfer(w * f64::from(from), w * f64::from(k)))
            .sum::<Complex64>()
            * if k == 0 { 1.0 } else { 2.0 }
    }
}

/// A pole by jumps and by ramps, four averaged samples, two poles, a first
/// sample beside the period's start, an output that never rests, one sample a
/// period, and a pole that settles in a thousand periods.
const SAMPLERS: [(&str, Sampler<'static>); 8] = [
    (
        "a pole",
        Sampler {
            num: &[0.2],
            den: &[1.0, -0.8],
            samples: 8,
            first: 0.0,
            transition: 0.0,
        },
    ),
    (
        "ramps",
        Sampler {
            num: &[0.2],
            den: &[1.0, -0.8],
            samples: 8,
            first: 0.0,
            transition: 2.5e-5,
        },
    ),
    (
        "average",
        Sampler {
            num: &[0.25; 4],
            den: &[1.0],
            samples: 16,
            first: 0.0,
            transition: 0.0,
        },
    ),
    (
        "two poles",
        Sampler {
            num: &[0.05, 0.1, 0.05],
            den: &[1.0, -1.6, 0.8],
            samples: 10,
            first: 0.0,
            transition: 0.0,
        },
    ),
    (
        "offset",
        Sampler {
            num: &[0.2],
            den: &[1.0, -0.8],
            samples: 10,
            first: 3.0e-5,
            transition: 0.0,
        },
    ),
    (
        "no rest",
        Sampler {
            num: &[0.2],
            den: &[1.0, -0.8],
            samples: 10,
            first: 0.0,
            transition: 1.0e-4,
        },
    ),
    (
        "one sample",
        Sampler {
            num: &[0.2],
            den: &[1.0, -0.8],
            samples: 1,
            first: 1.0e-4,
            transition: 0.0,
        },
    ),
    (
        "slow",
        Sampler {
            num: &[1.0e-4],
            den: &[1.0, -0.9999],
            samples: 10,
            first: 0.0,
            transition: 0.0,
        },
    ),
];

/// A sampled filter's orbit is the drive's samples through its transfer, held.
/// Its answer to a small sine beside the drive is that of the same transfer,
/// at the sideband where the sine is and at those a whole number of sampling
/// frequencies away.
#[test]
fn a_sampled_filter_holds_its_transfer_of_the_samples() {
    for (label, sampler) in SAMPLERS {
        let orbit = Orbit::of("X1 a c shape", &sampler.module());
        let peak = (0..=1).map(|k| sampler.harmonic(k).norm()).sum::<f64>();
        // A waveform within `ε` of the exact one, as in `assert_orbit`.
        let within = RELTOL * peak + VNTOL;
        for (k, got) in orbit.harmonics(9).into_iter().enumerate() {
            let want = sampler.harmonic(k as i32);
            let allowed = if k == 0 { within } else { 2.0 * within };
            assert!(
                (got - want).norm() <= allowed,
                "{label}, harmonic {k}: {got} against {want}, beyond {allowed:e}\n{}",
                orbit.deck
            );
        }
        let frequencies = [100.0, 1.2e3, 2.3e3];
        for (frequency, answers) in frequencies.into_iter().zip(orbit.transfers(&frequencies)) {
            for (sideband, got) in (-1..=1).zip(answers) {
                let input = TAU * frequency;
                let want = if sideband % sampler.samples as i32 == 0 {
                    sampler.transfer(input, input + TAU * F0 * f64::from(sideband))
                } else {
                    Complex64::new(0.0, 0.0)
                };
                assert_answer(
                    &format!("{label} at {frequency} Hz, sideband {sideband}"),
                    got,
                    want,
                );
            }
        }
    }
}

/// A period that holds no whole number of samples is no period of the filter.
#[test]
fn shooting_refuses_a_filter_whose_samples_do_not_repeat_with_the_period() {
    let source = module("y = zi_nd(V(a), {0.2}, {1, -0.8}, 3e-4);\nV(c) <+ y;");
    let Err((refusal, deck)) = Orbit::solved("X1 a c shape", &source) else {
        panic!("a period holds three samples and a third");
    };
    assert!(
        refusal.contains(
            "PSS cannot find a steady state with zi_nd in 'X1' (module 'shape'): it takes a \
             sample every 300 us, and the PSS period of 1 ms is not a whole number of those. Set \
             the fundamental frequency (fund) so that a period holds a whole number of samples, \
             or change the filter's sampling period."
        ),
        "{refusal}\n{deck}"
    );
}
