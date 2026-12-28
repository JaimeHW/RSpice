//! `idt()` in the periodic analyses, beside `sdt()` and held to closed forms,
//! and every other element that integrates without an answer from the circuit.
//!
//! A transient integrates an `idt()` on a private node. A periodic analysis
//! has to take it as the integral it is, or its constant is lost. The integral
//! of any other element has no equation for its constant either: it keeps what
//! a transient starts it from.

use rspice_core::Complex64;
use rspice_core::abort_signal::NoAbort;
use rspice_core::analysis::pac::{PacConfig, PacSweepType};
use rspice_core::analysis::quasi_periodic::QuasiPeriodicLinearMethod;
use rspice_core::analysis::{HbConfig, PssConfig};
use rspice_core::constants::{K_BOLTZMANN, TEMP_REFERENCE};
use rspice_core::engine::{
    Engine, PeriodicDcOperatingPointSeed, QpacOutput, QpacRequest, QpssConfig, QpssOperatingPoint,
    SimulationError,
};
use rspice_core::netlist::Netlist;
use std::f64::consts::{SQRT_2, TAU};

const F0: f64 = 1e3;
const POINTS: usize = 256;
/// Where the small-signal and noise analyses are read.
const OFFSET: f64 = 130.0;

/// How a deck writes the integral of `x` that starts from `start`.
#[derive(Clone, Copy, Debug)]
enum Call {
    Idt,
    /// Without a modulus `idtmod()` is `idt()`.
    Idtmod,
    Sdt,
}

const CALLS: [Call; 3] = [Call::Idt, Call::Idtmod, Call::Sdt];

impl Call {
    fn of(self, x: &str, start: f64) -> String {
        match self {
            Self::Idt if start == 0.0 => format!("idt({x})"),
            Self::Idt => format!("idt({x},{start:e})"),
            Self::Idtmod => format!("idtmod({x},{start:e},0,0)"),
            Self::Sdt => format!("({start:e}+sdt({x}))"),
        }
    }
}

/// A steady state `mean + Re(tone·exp(jωt))` at node `name`, which takes
/// `stages` integrals one after the other.
struct Steady {
    name: &'static str,
    mean: f64,
    tone: Complex64,
    stages: usize,
}

/// Every shape of integral, on `V(a) = 0.5 + 0.1 sin ωt` and
/// `V(b) = 0.1 cos ωt`.
fn shapes(call: Call) -> String {
    let free = call.of("V(a)-0.5", 0.0);
    let inner = call.of("V(b)", 0.0);
    format!(
        "V1 a 0 SIN(0.5 0.1 1k) AC 1\nV2 b 0 SIN(0 0.1 1k 0 0 90)\n\
         B1 free 0 V=2+1000*{free}\nR1 free 0 1k\n\
         B2 loop 0 V=1000*{}\nR2 loop 0 1k\n\
         B3 nested 0 V=(2*pi*1k)^2*{}\nR3 nested 0 1k\n\
         B4 start 0 V=1000*{}\nR4 start 0 1k\n\
         B5 zero 0 V=2+1000*{}\nR5 zero 0 1k\n\
         B6 pair 0 V=2+1000*{free}+1000*{inner}\nR6 pair 0 1k\n\
         B7 0 current I=1m*(2+1000*{free})\nR7 current 0 1k\n\
         .subckt Stage in out\nBint out 0 V=2+1000*{}\nR1 out 0 1k\n.ends\n\
         X1 a inside Stage\n",
        call.of("V(a)-V(loop)", 0.0),
        call.of(&inner, 0.0),
        call.of("V(a)-0.5", 0.25e-3),
        call.of("0*V(a)", 0.0),
        call.of("V(in)-0.5", 0.0),
    )
}

fn steady_shapes() -> Vec<Steady> {
    // 1000·∫0.1 sin ωt = g(1 - cos ωt)
    let g = 100.0 / (TAU * F0);
    let lag = 1e3 / Complex64::new(1e3, TAU * F0);
    let steady = |name, mean, tone, stages| Steady {
        name,
        mean,
        tone,
        stages,
    };
    let cosine = Complex64::new(-g, 0.0);
    vec![
        steady("free", 2.0 + g, cosine, 1),
        steady("loop", 0.5, lag * Complex64::new(0.0, -0.1), 1),
        steady("nested", 0.1, Complex64::new(-0.1, 0.0), 2),
        steady("start", 0.25 + g, cosine, 1),
        steady("zero", 2.0, Complex64::ZERO, 1),
        steady("pair", 2.0 + g, Complex64::new(-g, -g), 2),
        steady("current", 2.0 + g, cosine, 1),
        steady("inside", 2.0 + g, cosine, 1),
    ]
}

impl Steady {
    fn at(&self, time: f64) -> f64 {
        self.mean + (self.tone * Complex64::from_polar(1.0, TAU * F0 * time)).re
    }

    /// The largest error of the trapezoidal rule at steps of `step`: it takes
    /// a sinusoid's integral for `(ωh)²/12` less than it is, and the integral
    /// swings over twice its amplitude.
    fn trapezoidal_error(&self, step: f64) -> f64 {
        let relative = (TAU * F0 * step).powi(2) / 12.0;
        2.0 * self.stages as f64 * relative * self.tone.norm()
    }
}

fn parse(body: &str) -> Netlist {
    Netlist::parse(&format!("Periodic idt\n{body}.end\n")).unwrap()
}

fn pss() -> PssConfig {
    let mut config = PssConfig::new(F0)
        .with_points_per_period(POINTS)
        .with_tstab_periods(0)
        .with_tolerance(1e-9);
    config.abstol = 1e-12;
    config
}

fn hb() -> HbConfig {
    let mut config = HbConfig::new(F0).with_harmonics(3);
    config.tolerance = 1e-10;
    config.abstol = 1e-14;
    config
}

fn pac(input: &str, output: &str) -> PacConfig {
    PacConfig::new()
        .with_fundamental(F0)
        .with_sweep(OFFSET, OFFSET, 1)
        .with_sweep_type(PacSweepType::Linear)
        .with_sidebands(-1, 1)
        .with_input_source(input)
        .with_output_node(output)
}

fn index(names: &[String], name: &str) -> usize {
    names
        .iter()
        .position(|own| own.eq_ignore_ascii_case(name))
        .unwrap_or_else(|| panic!("no '{name}' in {names:?}"))
}

fn no_private_names<'a>(names: impl IntoIterator<Item = &'a String>) {
    for name in names {
        assert!(!name.contains("__"), "'{name}' is no signal of the deck");
    }
}

fn dc_seed(engine: &Engine, netlist: &Netlist) -> PeriodicDcOperatingPointSeed {
    let dc = engine.run_dc_op(netlist).unwrap();
    let solution = (dc.node_voltages.iter().skip(1))
        .chain(&dc.branch_currents)
        .copied()
        .collect();
    let nodes = dc.node_names.into_iter().skip(1).collect();
    PeriodicDcOperatingPointSeed::try_new(nodes, dc.branch_names, solution).unwrap()
}

#[test]
fn pss_keeps_the_constant_of_every_idt() {
    let engine = Engine::default();
    for call in CALLS {
        let netlist = parse(&shapes(call));
        let seed = dc_seed(&engine, &netlist);
        for analysis in [
            engine.run_pss(&netlist, pss()).unwrap(),
            engine
                .run_pss_with_dc_seed_and_abort(&netlist, pss(), &seed, &NoAbort)
                .unwrap(),
        ] {
            let result = &analysis.result;
            no_private_names(result.node_names.iter().chain(&result.branch_names));
            for shape in steady_shapes() {
                let wave = &result.waveforms[index(&result.node_names, shape.name)].values;
                let bound = shape.trapezoidal_error((POINTS as f64 * F0).recip()) + 1e-8;
                for (&time, &value) in result.time.iter().zip(wave) {
                    let expected = shape.at(time);
                    assert!(
                        (value - expected).abs() < bound,
                        "{call:?} {} at {time}: {value} vs {expected}",
                        shape.name
                    );
                }
            }
        }
    }
}

#[test]
fn hb_keeps_the_constant_of_every_idt() {
    let engine = Engine::default();
    for call in CALLS {
        for options in ["", ".options hbint tahb=0\n", ".options hbint tahb=1\n"] {
            let netlist = parse(&(shapes(call) + options));
            let mut runs = vec![engine.run_hb(&netlist, hb()).unwrap()];
            if options.is_empty() {
                let seed = dc_seed(&engine, &netlist);
                runs.push(
                    engine
                        .run_hb_with_dc_seed_and_abort(&netlist, hb(), &seed, &NoAbort)
                        .unwrap(),
                );
            }
            for run in runs {
                let voltages = &run.result.spectral_voltages;
                let names: Vec<String> = voltages.iter().map(|row| row.node_name.clone()).collect();
                no_private_names(&names);
                no_private_names(
                    run.result
                        .mna_branch_currents
                        .iter()
                        .map(|b| &b.device_name),
                );
                for shape in steady_shapes() {
                    let row = &voltages[index(&names, shape.name)].coefficients;
                    let expected = [Complex64::new(shape.mean, 0.0), shape.tone];
                    for (harmonic, expected) in expected.into_iter().enumerate() {
                        assert!(
                            (row[harmonic] - expected).norm() < 1e-9,
                            "{call:?} {options} {} harmonic {harmonic}: {} vs {expected}",
                            shape.name,
                            row[harmonic]
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn two_tones_keep_the_constant_of_every_idt() {
    let engine = Engine::default();
    let tones = [F0, SQRT_2 * F0];
    let omegas = tones.map(|tone| TAU * tone);
    for call in CALLS {
        let inner = call.of("V(b)", 0.0);
        let netlist = parse(&format!(
            "V1 a m SIN(0.5 0.1 {:e}) AC 1\nV2 m 0 SIN(0 0.1 {:e})\n\
             V3 b 0 SIN(0 0.1 {:e} 0 0 90)\n\
             B1 free 0 V=2+1000*{}\nR1 free 0 1k\n\
             B2 loop 0 V=1000*{}\nR2 loop 0 1k\n\
             B3 nested 0 V=(2*pi*1k)^2*{}\nR3 nested 0 1k\n\
             B4 start 0 V=1000*{}\nR4 start 0 1k\n\
             B5 zero 0 V=2+1000*{}\nR5 zero 0 1k\n",
            tones[0],
            tones[1],
            tones[0],
            call.of("V(a)-0.5", 0.0),
            call.of("V(a)-V(loop)", 0.0),
            call.of(&inner, 0.0),
            call.of("V(a)-0.5", 0.25e-3),
            call.of("0*V(a)", 0.0),
        ));
        let mut config = QpssConfig::new(tones.to_vec(), vec![1, 1]);
        config.solver.relative_tolerance = 1e-10;
        config.solver.current_absolute_tolerance = 1e-14;
        let seed = dc_seed(&engine, &netlist);
        let point = engine
            .run_qpss_with_dc_seed_and_abort(&netlist, config.clone(), &seed, &NoAbort)
            .unwrap();
        assert_eq!(
            point.spectra().len(),
            engine.run_qpss(&netlist, config).unwrap().spectra().len()
        );
        no_private_names(point.node_names().iter().chain(point.branch_names()));
        let grid = engine
            .validate_qpss_operating_point_with_abort(&netlist, &point, &NoAbort)
            .unwrap();
        let place = |lattice: &[i32]| grid.index_of(lattice).unwrap();
        // The amplitude at each tone of 1000·∫0.1 sin ωt, less its sign.
        let swing = omegas.map(|omega| 100.0 / omega);
        let lag = omegas.map(|omega| 1e3 / Complex64::new(1e3, omega) * Complex64::new(0.0, -0.1));
        let cosine = swing.map(|swing| Complex64::new(-swing, 0.0));
        let zero = Complex64::ZERO;
        for (name, mean, amplitudes) in [
            ("free", 2.0 + swing[0] + swing[1], cosine),
            ("loop", 0.5, lag),
            ("nested", 0.1, [Complex64::new(-0.1, 0.0), zero]),
            ("start", 0.25 + swing[0] + swing[1], cosine),
            ("zero", 2.0, [zero; 2]),
        ] {
            let row = &point.spectra()[index(point.node_names(), name)];
            for (lattice, expected) in [
                ([0, 0], Complex64::new(mean, 0.0)),
                ([1, 0], amplitudes[0] / 2.0),
                ([0, 1], amplitudes[1] / 2.0),
                ([1, 1], zero),
            ] {
                let value = row[place(&lattice)];
                assert!(
                    (value - expected).norm() < 1e-9,
                    "{call:?} {name} at {lattice:?}: {value} vs {expected}"
                );
            }
        }
        // The small-signal answer around it is that of an integrator.
        let request = QpacRequest {
            offsets_hz: vec![OFFSET],
            input_source: "V1".into(),
            input_lattice: vec![0, 0],
            output: QpacOutput::Named {
                node: "free".into(),
                reference: "0".into(),
                lattice: vec![0, 0],
            },
            magnitude: 1.0,
            phase_degrees: 0.0,
            solver: Default::default(),
        };
        let response = engine
            .run_qpac_from_qpss_with_abort(&netlist, request, &point, &NoAbort)
            .unwrap()
            .output_response[0];
        let expected = 1e3 / Complex64::new(0.0, TAU * OFFSET);
        assert!((response - expected).norm() < 1e-9 * expected.norm());
    }
}

/// `u = 0.7 + 0.2 sin ωt` solves `u' = 1000(V(a) - u²)`, so `V(square) = u²`
/// whichever way the source reads its one integral twice.
#[test]
fn an_idt_that_is_read_twice_is_one_integral() {
    let engine = Engine::default();
    let (mean, swing) = (0.7, 0.2);
    for call in CALLS {
        let integral = call.of("V(a)-V(square)", 0.0);
        for (function, law) in [
            (".func sq(x)={x*x}\n", format!("sq(1+1000*{integral})")),
            ("", format!("(1+1000*{integral})*(1+1000*{integral})")),
        ] {
            let netlist = parse(&format!(
                "{function}Ba a 0 V=({mean}+{swing}*sin(2*pi*1k*time))^2\
                 +{swing}*2*pi*cos(2*pi*1k*time)\nRa a 0 1k\n\
                 B1 square 0 V={law}\nR1 square 0 1k\n"
            ));
            let balance = engine.run_hb(&netlist, hb()).unwrap();
            assert_eq!(balance.operating_point.integral_spectra().len(), 1);
            let row = (balance.result.spectral_voltages.iter())
                .find(|row| row.node_name.eq_ignore_ascii_case("square"))
                .unwrap();
            for (harmonic, expected) in [
                Complex64::new(mean * mean + swing * swing / 2.0, 0.0),
                Complex64::new(0.0, -2.0 * mean * swing),
                Complex64::new(-swing * swing / 2.0, 0.0),
            ]
            .into_iter()
            .enumerate()
            {
                let value = row.coefficients[harmonic];
                assert!(
                    (value - expected).norm() < 1e-9,
                    "{call:?} {law} harmonic {harmonic}: {value} vs {expected}"
                );
            }
            let result = engine.run_pss(&netlist, pss()).unwrap().result;
            let wave = &result.waveforms[index(&result.node_names, "square")].values;
            // The rule's error in the integral, twice over, times the slope
            // of the square at its highest.
            let relative = (TAU / POINTS as f64).powi(2) / 12.0;
            let bound = 2.0 * (mean + swing) * 2.0 * swing * relative;
            for (&time, &value) in result.time.iter().zip(wave) {
                let expected = (mean + swing * (TAU * F0 * time).sin()).powi(2);
                assert!(
                    (value - expected).abs() < bound,
                    "{call:?} {law} at {time}: {value} vs {expected}"
                );
            }
        }
    }
}

#[test]
fn small_signal_analyses_around_a_periodic_state_integrate_an_idt() {
    let engine = Engine::default();
    for call in CALLS {
        // Rn's noise is all there is at n, and only B8 reads it.
        let netlist = parse(&format!(
            "{}Rn n 0 1k\nB8 noisy 0 V=1000*{}\nR8 noisy 0 1k\n",
            shapes(call),
            call.of("V(n)", 0.0)
        ));
        let shooting = engine
            .run_pss_operating_point_with_abort(&netlist, pss(), &NoAbort)
            .unwrap();
        let balance = engine.run_hb(&netlist, hb()).unwrap().operating_point;
        let s = Complex64::new(0.0, TAU * OFFSET);
        for (name, expected) in [("free", 1e3 / s), ("loop", 1e3 / (1e3 + s))] {
            for (label, analysis) in [
                (
                    "PSS",
                    engine.run_pac_from_pss_with_abort(
                        &netlist,
                        pac("V1", name),
                        &shooting,
                        &NoAbort,
                    ),
                ),
                (
                    "HB",
                    engine.run_pac_from_hb_with_abort(
                        &netlist,
                        pac("V1", name),
                        &balance,
                        &NoAbort,
                    ),
                ),
            ] {
                let gain = analysis
                    .unwrap()
                    .result
                    .conversion_matrix
                    .get(0, 0, 0)
                    .unwrap();
                assert!(
                    (gain - expected).norm() < 1e-7 * expected.norm(),
                    "{call:?} {label} {name}: {gain} vs {expected}"
                );
            }
        }
        let expected = 4.0 * K_BOLTZMANN * TEMP_REFERENCE * 1e3 * (1e3 / s).norm_sqr();
        for (label, noise) in [
            (
                "PSS",
                engine.run_pnoise_from_pss_with_abort(
                    &netlist,
                    &[OFFSET],
                    "noisy",
                    None,
                    None,
                    1,
                    &shooting,
                    &NoAbort,
                ),
            ),
            (
                "HB",
                engine.run_pnoise_from_hb_with_abort(
                    &netlist,
                    &[OFFSET],
                    "noisy",
                    None,
                    None,
                    1,
                    &balance,
                    &NoAbort,
                ),
            ),
        ] {
            let density = noise.unwrap().output_noise[0];
            assert!(
                (density - expected).abs() < 1e-7 * expected,
                "{call:?} {label}: {density:e} vs {expected:e}"
            );
        }
    }
}

#[test]
fn a_transient_goes_on_from_the_integral_of_a_periodic_state() {
    let engine = Engine::default();
    let step = 1e-6;
    for call in CALLS {
        let netlist = parse(&format!(
            "{}Vmod mod 0 PWL(0 .1 .1m .1 .2m .2)\nRmod mod 0 1k\n",
            shapes(call)
        ));
        let (_, state) = engine
            .run_pss_with_frozen_source_continuation_state_abort(
                &netlist,
                pss().with_points_per_period(1000),
                &["Vmod".into()],
                &NoAbort,
            )
            .unwrap_or_else(|error| panic!("{call:?}: {error}"));
        let (shooting, _) = engine
            .run_tran_from_pss_state_with_abort(&netlist, &state, 1.5e-3, step, &NoAbort)
            .unwrap();
        let envelope = engine
            .run_envelope_with_abort(&netlist, hb(), &["Vmod".into()], 1.5e-3, step, &NoAbort)
            .unwrap();
        for (label, transient) in [("PSS", &shooting), ("HB", envelope.continued_transient())] {
            for shape in steady_shapes() {
                let wave = transient.try_voltage_waveform_named(shape.name).unwrap();
                // Two periods' worth of the rule's error, the orbit's own and
                // the transient's.
                let bound = 2.0 * shape.trapezoidal_error(step) + 1e-8;
                for (&time, &value) in transient.time.iter().zip(wave) {
                    let expected = shape.at(time);
                    assert!(
                        (value - expected).abs() < bound,
                        "{call:?} {label} {} at {time}: {value} vs {expected}",
                        shape.name
                    );
                }
            }
        }
    }
}

/// What each periodic analysis says of a B1 with the output `law`.
fn refusals(law: &str) -> [(&'static str, String); 4] {
    let engine = Engine::default();
    let netlist = parse(&format!(
        "V1 a 0 SIN(0.5 0.1 1k)\nB1 out 0 V={law}\nR1 out 0 1k\n"
    ));
    let refusal = |error: SimulationError| error.to_string();
    let qpss = QpssConfig::new(vec![F0, SQRT_2 * F0], vec![1, 1]);
    [
        ("PSS", refusal(engine.run_pss(&netlist, pss()).unwrap_err())),
        ("HB", refusal(engine.run_hb(&netlist, hb()).unwrap_err())),
        (
            "QPSS",
            refusal(engine.run_qpss(&netlist, qpss).unwrap_err()),
        ),
        (
            "PSS continuation",
            refusal(
                engine
                    .run_pss_with_continuation_state_abort(&netlist, pss(), &NoAbort)
                    .unwrap_err(),
            ),
        ),
    ]
}

#[test]
fn an_idt_that_grows_stops_a_periodic_analysis() {
    for call in CALLS {
        for (label, refusal) in refusals(&format!("1000*{}", call.of("V(a)", 0.0))) {
            assert!(
                refusal.contains("B1") && !refusal.contains("__"),
                "{call:?} {label}: {refusal}"
            );
        }
    }
}

#[test]
fn an_idt_with_a_reset_stops_a_periodic_analysis() {
    for (label, refusal) in refusals("1000*idt(V(a)-0.5,0,V(a)>0.55)") {
        assert!(
            refusal.contains("behavioral source 'B1' calls idt() with a reset argument"),
            "{label}: {refusal}"
        );
    }
}

/// Event shooting carries every node voltage over the period, the private
/// node of an `idt()` among them.
#[test]
fn event_shooting_keeps_the_constant_of_an_idt_and_its_node_to_itself() {
    let netlist = parse(
        "V1 a 0 SIN(0.5 0.1 1k)\nV2 supply 0 1\nS1 supply switched a 0 sw\n\
         R1 switched 0 1k\n.model sw sw(vt=0.52 vh=0.01 ron=1 roff=1meg)\n\
         B1 free 0 V=2+1000*idt(V(a)-0.5)\nR2 free 0 1k\n",
    );
    let engine = Engine::default();
    let seed = dc_seed(&engine, &netlist);
    let point = engine
        .run_pss_operating_point_with_abort(&netlist, pss(), &NoAbort)
        .unwrap();
    let request = pac("V1", "free");
    let reltol = request.reltol;
    let response = engine
        .run_pac_from_pss_with_abort(&netlist, request, &point, &NoAbort)
        .unwrap()
        .result;
    no_private_names(response.node_names.iter().chain(&response.branch_names));
    let gain = response.conversion_matrix.get(0, 0, 0).unwrap();
    let expected = 1e3 / Complex64::new(0.0, TAU * OFFSET);
    // The analysis refines its mesh until the answer is settled to RELTOL.
    assert!((gain - expected).norm() < reltol * expected.norm());
    let row = index(&response.node_names, "free");
    assert_eq!(
        response.get_sideband_data(0, 0).unwrap().node_voltages[row],
        gain
    );
    let shape = &steady_shapes()[0];
    for analysis in [
        engine.run_pss(&netlist, pss()).unwrap(),
        engine
            .run_pss_with_dc_seed_and_abort(&netlist, pss(), &seed, &NoAbort)
            .unwrap(),
    ] {
        let result = &analysis.result;
        no_private_names(result.node_names.iter().chain(&result.branch_names));
        let wave = &result.waveforms[index(&result.node_names, shape.name)].values;
        let bound = shape.trapezoidal_error((POINTS as f64 * F0).recip()) + 1e-8;
        for (&time, &value) in result.time.iter().zip(wave) {
            let expected = shape.at(time);
            assert!(
                (value - expected).abs() < bound,
                "at {time}: {value} vs {expected}"
            );
        }
    }
}

const STEP: f64 = 1.0 / (POINTS as f64 * F0);

/// The drive of [`shapes`] and a load on `out`.
const DRIVE: &str = "V1 a 0 SIN(0.5 0.1 1k)\nR1 a 0 1k\nRout out 0 1k\n";

/// `start + 1000·∫0.1 sin ωt`, from zero on.
fn free_integral(start: f64) -> Steady {
    let swing = 100.0 / (TAU * F0);
    Steady {
        name: "out",
        mean: start + swing,
        tone: Complex64::new(-swing, 0.0),
        stages: 1,
    }
}

/// The error of an element's first step of a period, which is backward Euler,
/// beside the trapezoidal rule's. The circuit takes it back at `rate`, over as
/// many periods as that needs, or never where the rate is zero.
fn element_error(shape: &Steady, rate: f64) -> f64 {
    let first_step = (TAU * F0 * STEP).powi(2) / 2.0 * shape.tone.norm();
    let periods = if rate > 0.0 {
        (1.0 - (-rate / F0).exp()).recip()
    } else {
        1.0
    };
    periods * (first_step + shape.trapezoidal_error(STEP)) + 1e-8
}

/// Hold both periodic analyses of `body` to `shape`, the shooting waveform
/// within `bound`.
fn assert_steady(body: &str, shape: &Steady, bound: f64) {
    let engine = Engine::default();
    let netlist = parse(body);
    let balance = engine
        .run_hb(&netlist, hb())
        .unwrap_or_else(|error| panic!("{error}\n{body}"));
    let row = (balance.result.spectral_voltages.iter())
        .find(|row| row.node_name.eq_ignore_ascii_case(shape.name))
        .unwrap();
    let expected = [Complex64::new(shape.mean, 0.0), shape.tone, Complex64::ZERO];
    for (harmonic, expected) in expected.into_iter().enumerate() {
        let value = row.coefficients[harmonic];
        assert!(
            (value - expected).norm() < 1e-8,
            "harmonic {harmonic}: {value} vs {expected}\n{body}"
        );
    }
    let result = engine
        .run_pss(&netlist, pss())
        .unwrap_or_else(|error| panic!("{error}\n{body}"))
        .result;
    let wave = &result.waveforms[index(&result.node_names, shape.name)].values;
    for (&time, &value) in result.time.iter().zip(wave) {
        let expected = shape.at(time);
        assert!(
            (value - expected).abs() < bound,
            "at {time}: {value} vs {expected}\n{body}"
        );
    }
}

const INTEGRATOR: &str =
    "gain=1000 out_lower_limit=-1e6 out_upper_limit=1e6 limit_range=1e-9 out_ic=2";

#[test]
fn a_code_model_integrator_keeps_its_start() {
    let shape = free_integral(2.0);
    assert_steady(
        &format!("{DRIVE}A1 a out im\n.model im int(in_offset=-0.5 {INTEGRATOR})\n"),
        &shape,
        element_error(&shape, 0.0),
    );
}

#[test]
fn a_laplace_source_with_a_pole_at_zero_keeps_its_start() {
    let shape = free_integral(0.0);
    for source in [
        "E1 out 0 LAPLACE {V(a)-0.5} {1000/s}",
        "G1 0 out LAPLACE {V(a)-0.5} {1/s}",
    ] {
        assert_steady(
            &format!("{DRIVE}{source}\n"),
            &shape,
            element_error(&shape, 0.0),
        );
    }
}

#[test]
fn an_s_xfer_with_a_pole_at_zero_keeps_its_start() {
    let shape = free_integral(2.0);
    assert_steady(
        &format!(
            "{DRIVE}A1 a out sx\n.model sx s_xfer(in_offset=-0.5 gain=1 num_coeff=[1000] \
             den_coeff=[1 0] int_ic=[2m])\n"
        ),
        &shape,
        element_error(&shape, 0.0),
    );
}

/// `1000·∫(0.1 sin ωt)³` is `(2/3 - 3/4 cos ωt + 1/12 cos 3ωt)/ω`. What feeds
/// the integral moves with the input, but only sources set the input.
#[test]
fn an_integral_of_a_nonlinear_function_of_sources_keeps_its_start() {
    let engine = Engine::default();
    let omega = TAU * F0;
    let cube = "(V(a)-0.5)^3";
    for element in [
        format!("E1 out 0 LAPLACE {{{cube}}} {{1000/s}}\n"),
        format!("B1 0 kept I=1m*{cube}\nC1 kept 0 1u\nE1 out 0 kept 0 1\n"),
        format!("B1 out 0 V=1000*sdt({cube})\n"),
    ] {
        let netlist = parse(&format!("{DRIVE}{element}"));
        let balance = engine
            .run_hb(&netlist, hb())
            .unwrap_or_else(|error| panic!("{error}\n{element}"));
        let row = (balance.result.spectral_voltages.iter())
            .find(|row| row.node_name.eq_ignore_ascii_case("out"))
            .unwrap();
        for (value, expected) in (row.coefficients.iter()).zip([2.0 / 3.0, -0.75, 0.0, 1.0 / 12.0])
        {
            assert!(
                (value - expected / omega).norm() < 1e-8,
                "{value} vs {expected}/ω\n{element}"
            );
        }
        let result = engine
            .run_pss(&netlist, pss())
            .unwrap_or_else(|error| panic!("{error}\n{element}"))
            .result;
        let wave = &result.waveforms[index(&result.node_names, "out")].values;
        // Each line's share of the errors in `element_error`.
        let bound = (omega * STEP).powi(2) * (0.5 + 1.0 / 6.0) * (0.75 + 9.0 / 12.0) / omega;
        for (&time, &value) in result.time.iter().zip(wave) {
            let angle = omega * time;
            let expected = (2.0 / 3.0 - 0.75 * angle.cos() + (3.0 * angle).cos() / 12.0) / omega;
            assert!(
                (value - expected).abs() < bound + 1e-8,
                "at {time}: {value} vs {expected}\n{element}"
            );
        }
    }
}

/// The voltage of a `ddt()` is no state where nothing but sources sets its
/// operand.
#[test]
fn a_ddt_that_only_sources_set_repeats() {
    let shape = Steady {
        name: "out",
        mean: 2.0,
        tone: Complex64::new(0.1e-3 * TAU * F0, 0.0),
        stages: 1,
    };
    // The rate over the first step is that half a step before its end, and the
    // voltage lags its operand by two thousandths of a step.
    let lag = 2e-3 * TAU * F0 * STEP * shape.tone.norm();
    assert_steady(
        &format!("{DRIVE}B1 out 0 V=2+1m*ddt(V(a))\n"),
        &shape,
        element_error(&shape, 0.0) + lag,
    );
}

/// `u = 0.7 + 0.2 sin ωt` solves `u' = 1000(V(a) - u(u + 1))`. Each factor is
/// an integral of its own, and only their starts say that they differ by one.
#[test]
fn two_integrals_of_one_input_keep_the_difference_of_their_starts() {
    let (mean, swing) = (0.7, 0.2);
    let engine = Engine::default();
    for call in CALLS {
        let netlist = parse(&format!(
            "Ba a 0 V=({mean}+{swing}*sin(2*pi*1k*time))*({mean}+1+{swing}*sin(2*pi*1k*time))\
             +{swing}*2*pi*cos(2*pi*1k*time)\nRa a 0 1k\n\
             B1 out 0 V=(1+1000*{})*(2+500*{})\nR1 out 0 1k\n",
            call.of("V(a)-V(out)", 0.0),
            call.of("2*(V(a)-V(out))", 0.0),
        ));
        let balance = engine.run_hb(&netlist, hb()).unwrap();
        let row = (balance.result.spectral_voltages.iter())
            .find(|row| row.node_name.eq_ignore_ascii_case("out"))
            .unwrap();
        for (harmonic, expected) in [
            Complex64::new(mean * (mean + 1.0) + swing * swing / 2.0, 0.0),
            Complex64::new(0.0, -(2.0 * mean + 1.0) * swing),
            Complex64::new(-swing * swing / 2.0, 0.0),
        ]
        .into_iter()
        .enumerate()
        {
            let value = row.coefficients[harmonic];
            assert!(
                (value - expected).norm() < 1e-9,
                "{call:?} harmonic {harmonic}: {value} vs {expected}"
            );
        }
        let result = engine.run_pss(&netlist, pss()).unwrap().result;
        let wave = &result.waveforms[index(&result.node_names, "out")].values;
        // The rule's error in the integral times the slope of the product.
        let relative = (TAU / POINTS as f64).powi(2) / 12.0;
        let bound = (2.0 * (mean + swing) + 1.0) * 2.0 * swing * relative;
        for (&time, &value) in result.time.iter().zip(wave) {
            let own = mean + swing * (TAU * F0 * time).sin();
            assert!(
                (value - own * (own + 1.0)).abs() < bound,
                "{call:?} at {time}: {value}"
            );
        }
    }
}

/// The circuit sets the mean of these, and their starts do not matter.
#[test]
fn an_element_that_integrates_in_a_loop_takes_the_mean_of_the_loop() {
    let lag = 1e3 / Complex64::new(1e3, TAU * F0);
    let shape = Steady {
        name: "out",
        mean: 0.5,
        tone: lag * Complex64::new(0.0, -0.1),
        stages: 1,
    };
    for element in [
        "E1 out 0 LAPLACE {V(e)} {1000/s}\n".to_owned(),
        "A1 e out sx\n.model sx s_xfer(gain=1 num_coeff=[1000] den_coeff=[1 0] int_ic=[2])\n"
            .to_owned(),
        format!("A1 e out im\n.model im int({INTEGRATOR})\n"),
    ] {
        assert_steady(
            &format!("{DRIVE}Be e 0 V=V(a)-V(out)\nRe e 0 1k\n{element}"),
            &shape,
            element_error(&shape, 1e3),
        );
    }
}

#[test]
fn a_capacitor_that_nothing_discharges_keeps_its_charge() {
    let shape = free_integral(0.0);
    assert_steady(
        "I1 0 out SIN(0 0.1m 1k)\nC1 out 0 1u\n",
        &shape,
        element_error(&shape, 0.0),
    );
}

/// Nothing answers the phase of an `idtmod()` either, and each keeps to its
/// own start. The last integral reads the phase.
#[test]
fn a_charge_keeps_its_start_beside_a_phase() {
    for (start, element) in [
        (
            2.0,
            format!("A1 a out im\n.model im int(in_offset=-0.5 {INTEGRATOR})"),
        ),
        (0.0, "E1 out 0 LAPLACE {V(a)-0.5} {1000/s}".to_owned()),
        (
            0.0,
            "I1 0 cap SIN(0 0.1m 1k)\nC1 cap 0 1u\nE1 out 0 cap 0 1".to_owned(),
        ),
        (0.0, "E1 out 0 LAPLACE {0.1*V(turn)} {1000/s}".to_owned()),
    ] {
        let shape = free_integral(start);
        let body =
            format!("{DRIVE}B1 turn 0 V=sin(2*pi*idtmod(1k,0,1))\nR2 turn 0 1k\n{element}\n");
        assert_steady(&body, &shape, element_error(&shape, 0.0));
    }
}

/// `V(out) = 1000·∫V(a,c)` over a winding is the flux of the winding, and so
/// has no mean, whichever node of the winding is held and by what.
#[test]
fn an_integral_across_a_winding_follows_its_flux() {
    let of = |omega: f64| {
        let s = Complex64::new(0.0, omega);
        let (own, mutual, load) = (s * 10e-3, s * 9e-3, 100.0);
        let answer = 1.0 + own / load;
        let primary = Complex64::new(0.0, -1.0) / (1.0 + own - mutual * mutual / (load * answer));
        1e3 * mutual * primary / answer / s
    };
    let shape = Steady {
        name: "out",
        mean: 0.0,
        tone: of(TAU * F0),
        stages: 1,
    };
    for hold in ["", "Rg a 0 1k\n", "Rg c 0 1\n", "Vg a 0 0\n", "Vg c 0 0\n"] {
        assert_steady(
            &format!(
                "V1 in 0 SIN(0 1 1k)\nRs in p 1\nL1 p 0 10m\nL2 a c 10m\nK1 L1 L2 0.9\n\
                 R1 a c 100\nB1 q c V=1000*sdt(V(a,c))\nR2 q c 1k\nR3 q x 1k\nC3 x c 100n\n\
                 E1 out 0 q c 1\nRout out 0 1k\n{hold}"
            ),
            &shape,
            // The slow mode of the two windings, 10 mH with 1 ohm.
            element_error(&shape, 99.0),
        );
    }
}

/// `∫V(f)` of a filter that starts at rest is `∫V(in) - RC·V(f)`.
#[test]
fn an_integral_of_a_filtered_input_counts_from_the_rest_of_the_filter() {
    let omega = TAU * F0;
    let filtered = Complex64::new(0.0, -1.0) / Complex64::new(1.0, omega * 1e-3);
    let shape = Steady {
        name: "out",
        mean: 1e3 / omega,
        tone: 1e3 * filtered / Complex64::new(0.0, omega),
        stages: 2,
    };
    let filter = Steady {
        name: "f",
        mean: 0.0,
        tone: filtered,
        stages: 1,
    };
    for element in [
        "B1 out 0 V=1000*sdt(V(f))\n".to_owned(),
        "B1 out 0 V=1000*idt(V(f))\n".to_owned(),
        format!(
            "A1 f out im\n.model im int({})\n",
            INTEGRATOR.replace("out_ic=2", "out_ic=0")
        ),
    ] {
        assert_steady(
            &format!("V1 a 0 SIN(0 1 1k)\nRf a f 1k\nCf f 0 1u\nRout out 0 1k\n{element}"),
            &shape,
            // 1000/s of an error that decays at 1000/s is that error.
            element_error(&filter, 1e3) + element_error(&shape, 0.0),
        );
    }
}

/// The second of two tones that share no period.
const SECOND: f64 = SQRT_2 * F0;

/// The amplitudes of two tones, the second half as strong as the first, that
/// something answers with `of(ω)` for each unit of `sin ωt`.
fn two_tones(amplitude: f64, of: impl Fn(f64) -> Complex64) -> [Complex64; 2] {
    [amplitude * of(TAU * F0), amplitude / 2.0 * of(TAU * SECOND)]
}

/// Hold a quasi-periodic analysis of `body` to the mean and the tones of
/// `V(out)`, whichever way its equations are solved, and give its orbit.
fn assert_two_tones(body: &str, mean: f64, tones: [Complex64; 2]) -> (Netlist, QpssOperatingPoint) {
    let engine = Engine::default();
    let netlist = parse(body);
    let mut config = QpssConfig::new(vec![F0, SECOND], vec![1, 1]);
    config.solver.relative_tolerance = 1e-10;
    config.solver.current_absolute_tolerance = 1e-14;
    let mut orbit = None;
    for method in [
        QuasiPeriodicLinearMethod::Krylov,
        QuasiPeriodicLinearMethod::Direct,
    ] {
        config.solver.linear.method = method;
        let point = engine
            .run_qpss(&netlist, config.clone())
            .unwrap_or_else(|error| panic!("{method:?}: {error}\n{body}"));
        let grid = engine
            .validate_qpss_operating_point_with_abort(&netlist, &point, &NoAbort)
            .unwrap();
        let row = &point.spectra()[index(point.node_names(), "out")];
        for (lattice, expected) in [
            ([0, 0], Complex64::new(mean, 0.0)),
            ([1, 0], tones[0] / 2.0),
            ([0, 1], tones[1] / 2.0),
            ([1, 1], Complex64::ZERO),
        ] {
            let value = row[grid.index_of(&lattice).unwrap()];
            assert!(
                (value - expected).norm() < 1e-9,
                "{method:?} at {lattice:?}: {value} vs {expected}\n{body}"
            );
        }
        orbit = Some(point);
    }
    (netlist, orbit.unwrap())
}

/// The drive of [`shapes`] with a second tone, and a load on `out`.
fn two_tone_drive() -> String {
    format!(
        "V1 a m SIN(0.5 0.1 1k) AC 1\nV2 m 0 SIN(0 0.05 {SECOND:e})\nR1 a 0 1k\nRout out 0 1k\n"
    )
}

/// Two tones never come back to where they started. What nothing settles keeps
/// the value that a transient starts from all the same, where both are at the
/// phase they state.
#[test]
fn a_free_charge_keeps_its_start_under_two_tones() {
    let drive = two_tone_drive();
    let tones = two_tones(100.0, |omega| Complex64::new(-1.0 / omega, 0.0));
    let swing = -(tones[0] + tones[1]).re;
    for (start, element) in [
        (
            2.0,
            format!("A1 a out im\n.model im int(in_offset=-0.5 {INTEGRATOR})\n"),
        ),
        (0.0, "E1 out 0 LAPLACE {V(a)-0.5} {1000/s}\n".into()),
        (0.0, "G1 0 out LAPLACE {V(a)-0.5} {1/s}\n".into()),
        (
            2.0,
            "A1 a out sx\n.model sx s_xfer(in_offset=-0.5 gain=1 num_coeff=[1000] \
             den_coeff=[1 0] int_ic=[2m])\n"
                .into(),
        ),
        (
            0.0,
            "G1 0 cap a half 1m\nVh half 0 0.5\nC1 cap 0 1u\nE1 out 0 cap 0 1\n".into(),
        ),
    ] {
        let (netlist, point) = assert_two_tones(&format!("{drive}{element}"), start + swing, tones);
        // The answer to a small signal around it is that of an integrator.
        let request = QpacRequest {
            offsets_hz: vec![OFFSET],
            input_source: "V1".into(),
            input_lattice: vec![0, 0],
            output: QpacOutput::Named {
                node: "out".into(),
                reference: "0".into(),
                lattice: vec![0, 0],
            },
            magnitude: 1.0,
            phase_degrees: 0.0,
            solver: Default::default(),
        };
        let response = Engine::default()
            .run_qpac_from_qpss_with_abort(&netlist, request, &point, &NoAbort)
            .unwrap()
            .output_response[0];
        let expected = 1e3 / Complex64::new(0.0, TAU * OFFSET);
        assert!((response - expected).norm() < 1e-9 * expected.norm());
    }
}

/// A winding across ideal sources keeps the flux of a transient's start.
#[test]
fn a_winding_across_sources_keeps_its_flux_under_two_tones() {
    let tones = two_tones(1.0, |omega| Complex64::new(-1.0 / (1e-3 * omega), 0.0));
    // A transient starts from the operating point, where nothing flows.
    let start = -(tones[0] + tones[1]).re;
    assert_two_tones(
        &format!(
            "V1 a m SIN(0 1 1k)\nV2 m 0 SIN(0 0.5 {SECOND:e})\nVm a w 0\nL1 w 0 1m\n\
             R1 a 0 1k\nH1 out 0 Vm 1\nRout out 0 1k\n"
        ),
        start,
        tones,
    );
}

/// `∫V(f)` of a filter that starts at rest is `∫V(in) - RC·V(f)`, so what is
/// kept is that sum, and not the integral.
#[test]
fn an_integral_of_a_filtered_input_counts_from_rest_under_two_tones() {
    let tones = two_tones(1.0, |omega| {
        let filtered = Complex64::new(0.0, -1.0) / Complex64::new(1.0, omega * 1e-3);
        1e3 * filtered / Complex64::new(0.0, omega)
    });
    let mean = 1e3 / (TAU * F0) + 0.5e3 / (TAU * SECOND);
    for element in [
        "B1 out 0 V=1000*sdt(V(f))\n".to_owned(),
        "B1 out 0 V=1000*idt(V(f))\n".to_owned(),
        "E1 out 0 LAPLACE {V(f)} {1000/s}\n".to_owned(),
        format!(
            "A1 f out im\n.model im int({})\n",
            INTEGRATOR.replace("out_ic=2", "out_ic=0")
        ),
    ] {
        assert_two_tones(
            &format!(
                "V1 a m SIN(0 1 1k)\nV2 m 0 SIN(0 0.5 {SECOND:e})\nRf a f 1k\nCf f 0 1u\n\
                 Rout out 0 1k\n{element}"
            ),
            mean,
            tones,
        );
    }
}

/// The circuit sets the mean of these, and their starts do not matter.
#[test]
fn a_loop_sets_the_mean_of_its_integral_under_two_tones() {
    let drive = two_tone_drive();
    let tones = two_tones(0.1, |omega| {
        Complex64::new(0.0, -1e3) / Complex64::new(1e3, omega)
    });
    for element in [
        "E1 out 0 LAPLACE {V(e)} {1000/s}\n".to_owned(),
        "A1 e out sx\n.model sx s_xfer(gain=1 num_coeff=[1000] den_coeff=[1 0] int_ic=[2])\n"
            .to_owned(),
        format!("A1 e out im\n.model im int({INTEGRATOR})\n"),
    ] {
        assert_two_tones(
            &format!("{drive}Be e 0 V=V(a)-V(out)\nRe e 0 1k\n{element}"),
            0.5,
            tones,
        );
    }
}

/// Sources that do not cancel where a transient starts leave no current that a
/// winding across them has there, an integral that runs into its limit keeps no
/// start, and one behind diodes that conduct over a part of the orbit ends where
/// the way there leaves it. None has an answer, and each is named.
#[test]
fn a_charge_without_a_start_to_keep_is_refused_under_two_tones() {
    let drive = two_tone_drive();
    for (body, name) in [
        (
            format!(
                "V1 a m SIN(0 1 1k 0 0 90)\nV2 m 0 SIN(0 0.5 {SECOND:e})\nL1 a 0 1m\nR1 a 0 1k\n"
            ),
            "the flux of 'L1'",
        ),
        (
            format!(
                "{drive}A1 a out im\n.model im int(in_offset=-0.5 gain=1000 out_lower_limit=-5 \
                 out_upper_limit=2.01 limit_range=1e-4 out_ic=2)\n"
            ),
            "the integral in 'A1'",
        ),
        (
            format!(
                "V1 a m SIN(0 0.3 1k)\nV2 m 0 SIN(0 0.2 {SECOND:e})\nR1 a n 60\nC1 n 0 10n\n\
                 D1 n 0 dm\nD2 0 n dm\n.model dm d(is=1e-12)\nB1 q 0 V=V(n)\nR2 q 0 1k\n\
                 A1 q out im\n.model im int(gain=1000 out_lower_limit=-1e6 \
                 out_upper_limit=1e6 limit_range=1e-9 out_ic=2)\n"
            ),
            "the integral in 'A1'",
        ),
    ] {
        let tones = QpssConfig::new(vec![F0, SECOND], vec![1, 1]);
        let refusal = Engine::default()
            .run_qpss(&parse(&body), tones)
            .unwrap_err()
            .to_string();
        assert!(
            refusal.contains(&format!("nothing in the circuit settles {name}")),
            "{refusal}\n{body}"
        );
    }
}

/// `u = 0.7 + 0.2 sin ω₁t + 0.1 sin ω₂t` solves `u' = 1000(V(a) - u(u + 1))`.
/// Each factor is an integral of its own, and only their starts say that they
/// differ by one.
#[test]
fn two_integrals_of_one_input_keep_their_difference_under_two_tones() {
    let own = format!("(0.7+0.2*sin(2*pi*1k*time)+0.1*sin(2*pi*{SECOND:e}*time))");
    let rate = format!(
        "2*pi*(0.2*cos(2*pi*1k*time)+{:e}*cos(2*pi*{SECOND:e}*time))",
        0.1 * SQRT_2
    );
    let engine = Engine::default();
    for call in CALLS {
        let netlist = parse(&format!(
            "Ba a 0 V={own}*({own}+1)+{rate}\nRa a 0 1k\n\
             B1 out 0 V=(1+1000*{})*(2+500*{})\nR1 out 0 1k\n",
            call.of("V(a)-V(out)", 0.0),
            call.of("2*(V(a)-V(out))", 0.0),
        ));
        let mut config = QpssConfig::new(vec![F0, SECOND], vec![2, 2]);
        config.solver.relative_tolerance = 1e-10;
        config.solver.current_absolute_tolerance = 1e-14;
        let point = engine
            .run_qpss(&netlist, config)
            .unwrap_or_else(|error| panic!("{call:?}: {error}"));
        let grid = engine
            .validate_qpss_operating_point_with_abort(&netlist, &point, &NoAbort)
            .unwrap();
        let row = &point.spectra()[index(point.node_names(), "out")];
        for (lattice, expected) in [
            ([0, 0], Complex64::new(0.7 * 1.7 + 0.02 + 0.005, 0.0)),
            ([1, 0], Complex64::new(0.0, -2.4 * 0.1)),
            ([0, 1], Complex64::new(0.0, -2.4 * 0.05)),
            ([1, 1], Complex64::new(-0.01, 0.0)),
            ([2, 0], Complex64::new(-0.01, 0.0)),
        ] {
            let value = row[grid.index_of(&lattice).unwrap()];
            assert!(
                (value - expected).norm() < 1e-9,
                "{call:?} at {lattice:?}: {value} vs {expected}"
            );
        }
    }
}

/// A mean in what feeds a charge that nothing drains leaves no steady state.
/// Every analysis names the element as its author knows it.
#[test]
fn an_element_that_integrates_a_mean_is_refused_by_name() {
    let engine = Engine::default();
    for (element, name) in [
        (
            format!("A1 a out im\n.model im int(in_offset=-0.4 {INTEGRATOR})\n"),
            "A1",
        ),
        (
            // Zero where the period starts, so that there is an operating point.
            "E1 out 0 LAPLACE {-(V(a)-0.5)^2} {1000/s}\n".to_owned(),
            "E1",
        ),
        (
            "I1 0 cap SIN(1u 1m 1k)\nC1 cap 0 1u\nE1 out 0 cap 0 1\n".to_owned(),
            "cap",
        ),
    ] {
        let netlist = parse(&format!("{DRIVE}{element}"));
        let balance = engine.run_hb(&netlist, hb()).unwrap_err().to_string();
        let shooting = engine.run_pss(&netlist, pss()).unwrap_err().to_string();
        let tones = QpssConfig::new(vec![F0, SECOND], vec![2, 1]);
        let phases = engine.run_qpss(&netlist, tones).unwrap_err().to_string();
        for refusal in [balance, shooting, phases] {
            assert!(
                refusal.to_lowercase().contains(&name.to_lowercase()) && !refusal.contains("__"),
                "{refusal}\n{element}"
            );
        }
    }
    // The charge is the integral's, not the sources', however large its gain.
    let netlist = parse(&format!(
        "{DRIVE}V2 b a SIN(0.2 0.05 2k)\nE1 out 0 LAPLACE {{V(b)-0.6}} {{-6e6/s}}\n"
    ));
    let refusal = engine.run_hb(&netlist, hb()).unwrap_err().to_string();
    assert!(
        refusal.contains("the integral in 'E1' does not repeat: "),
        "{refusal}"
    );
}
