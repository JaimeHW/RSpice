//! `idt()` in the periodic analyses, beside `sdt()` and held to closed forms.
//!
//! A transient integrates an `idt()` on a private node. A periodic analysis
//! has to take it as the integral it is, or its constant is lost.

use rspice_core::Complex64;
use rspice_core::abort_signal::NoAbort;
use rspice_core::analysis::pac::{PacConfig, PacSweepType};
use rspice_core::analysis::{HbConfig, PssConfig};
use rspice_core::constants::{K_BOLTZMANN, TEMP_REFERENCE};
use rspice_core::engine::{
    Engine, PeriodicDcOperatingPointSeed, QpacOutput, QpacRequest, QpssConfig, SimulationError,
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
