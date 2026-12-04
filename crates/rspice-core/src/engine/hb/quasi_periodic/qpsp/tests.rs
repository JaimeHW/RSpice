use super::*;
use crate::analysis::HbConfig;
use crate::analysis::pac::{PacConfig, PacSweepType};
use crate::analysis::quasi_periodic::QuasiPeriodicLinearMethod;
use crate::analysis::s_param::network_quality_with_abort;
use crate::config::SimulationConfig;
use crate::engine::PspAnalysisResult;
use crate::netlist::AnalysisCommand;
use std::f64::consts::{SQRT_2, TAU};

mod noise;

const F1: Value = 1e6;
const F2: Value = SQRT_2 * 1e6;

fn steady(
    deck: &str,
    harmonics: [usize; 2],
    mixing: Option<usize>,
) -> (Netlist, Engine, QpssOperatingPoint) {
    let netlist = Netlist::parse(deck).unwrap();
    let engine = Engine::new(SimulationConfig::default());
    let mut config = QpssConfig::new(vec![F1, F2], harmonics.to_vec());
    config.grid.max_mixing_order = mixing;
    config.solver.relative_tolerance = 1e-11;
    config.solver.current_absolute_tolerance = 1e-15;
    config.solver.voltage_absolute_tolerance = 1e-12;
    let point = engine.run_qpss(&netlist, config).unwrap();
    (netlist, engine, point)
}

fn request(offsets: &[Value], lattices: QpspLattices) -> QpspRequest {
    QpspRequest {
        offsets_hz: offsets.to_vec(),
        ports: Vec::new(),
        lattices,
        solver: QuasiPeriodicAcConfig::default(),
        mixed_mode: false,
        noise_correlations: false,
        noise_reference: None,
    }
}

fn listed(tuples: &[[i32; 2]]) -> QpspLattices {
    QpspLattices::Listed(tuples.iter().map(|tuple| tuple.to_vec()).collect())
}

fn qpsp(
    netlist: &Netlist,
    engine: &Engine,
    point: &QpssOperatingPoint,
    request: QpspRequest,
) -> QpspAnalysisResult {
    let result = engine
        .run_qpsp_from_qpss_with_abort(netlist, request, point, &NoAbort)
        .unwrap();
    result
        .validate_retained_payload_with_abort(&crate::ResourceLimits::default(), &NoAbort)
        .unwrap();
    result
}

fn refusal(
    netlist: &Netlist,
    engine: &Engine,
    point: &QpssOperatingPoint,
    request: QpspRequest,
) -> String {
    engine
        .run_qpsp_from_qpss_with_abort(netlist, request, point, &NoAbort)
        .unwrap_err()
        .to_string()
        .strip_prefix("Circuit error: ")
        .expect("a circuit refusal")
        .to_owned()
}

/// The frequency sideband `tuple` sits at, above `offset`.
fn sideband_frequency(offset: Value, tuple: &[i32]) -> Value {
    offset + Value::from(tuple[0]) * F1 + Value::from(tuple[1]) * F2
}

fn pumps() -> String {
    format!("V1 c1 0 SIN(0 1 {F1})\nV2 c2 0 SIN(0 1 {F2})\n")
}

/// At zero drive every sideband is the unpumped circuit at its own
/// frequency, so the diagonal sideband blocks are `.SP` there (conjugated
/// below zero) and every conversion term vanishes.
fn assert_zero_drive_is_sp_at_each_sideband(deck: &str, tolerance: Value) {
    let (netlist, engine, point) = steady(deck, [1, 1], None);
    let offset = 0.37e6;
    let result = qpsp(
        &netlist,
        &engine,
        &point,
        request(&[offset], QpspLattices::All),
    );
    assert_eq!(result.lattices.len(), 9);
    assert_eq!(result.ports.len(), 2);
    for (output_band, tuple) in result.lattices.iter().enumerate() {
        let frequency = sideband_frequency(offset, tuple);
        let sp = engine
            .run_sp_over_grid_with_abort(&netlist, &[frequency.abs()], false, &NoAbort)
            .unwrap()
            .scattering
            .data[0]
            .clone();
        for output in 0..2 {
            for input in 0..2 {
                for input_band in 0..result.lattices.len() {
                    let value = result.coefficient(0, output, output_band, input, input_band);
                    if input_band != output_band {
                        assert!(value.norm() < 1e-12, "{tuple:?} S{output}{input}: {value}");
                        continue;
                    }
                    let mut expected = sp.get(output + 1, input + 1);
                    if frequency < 0.0 {
                        expected = expected.conj();
                    }
                    assert!(
                        (value - expected).norm() < tolerance,
                        "{tuple:?} S{}{}: {value} against .SP {expected}",
                        output + 1,
                        input + 1
                    );
                }
            }
        }
        let forward = result.coefficient(0, 1, output_band, 0, output_band);
        let reverse = result.coefficient(0, 0, output_band, 1, output_band);
        assert!((forward - reverse).norm() <= 1e-12 * forward.norm().max(1.0));
    }
}

#[test]
fn at_zero_drive_each_sideband_scatters_as_sp_at_its_own_frequency() {
    assert_zero_drive_is_sp_at_each_sideband(
        "zero-drive RLC two-port
P1 a 0 portnum=1 z0=50
R1 a b 30
L1 b c 1u
C1 c 0 2n
R2 b d 75
C2 d 0 300p
P2 d 0 portnum=2 z0=50
.end
",
        1e-9,
    );
    assert_zero_drive_is_sp_at_each_sideband(
        "zero-drive biased diode
P1 a 0 portnum=1 z0=50
CIN a x 10n
VB vb 0 5
RB vb x 10k
D1 x 0 DM
C1 x b 20p
RL b 0 100
P2 b 0 portnum=2 z0=50
.model DM D(IS=1e-14 CJO=5p)
.options reltol=1e-9 vntol=1e-12 abstol=1e-15
.end
",
        1e-6,
    );
}

/// Hbsp on the same circuit, its sidebands at `offset + k·F1`.
fn hbsp(deck: &str, harmonics: usize, sidebands: i32, offset: Value) -> PspAnalysisResult {
    let netlist = Netlist::parse(deck).unwrap();
    let engine = Engine::default();
    let point = engine
        .run_hb(
            &netlist,
            HbConfig::new(F1)
                .with_harmonics(harmonics)
                .with_oversample(4)
                .with_tolerance(1e-12),
        )
        .unwrap();
    engine
        .prepare_psp_from_hb_with_abort(
            &netlist,
            PacConfig::new()
                .with_sweep(offset, offset, 1)
                .with_sweep_type(PacSweepType::Linear)
                .with_sidebands(-sidebands, sidebands),
            &point.operating_point,
            &NoAbort,
        )
        .unwrap()
        .run_with_abort(&NoAbort)
        .unwrap()
}

/// QPSP with a silent second tone against Hbsp, sideband for sideband, on
/// sidebands `-reported..=reported` of the driven tone.
fn assert_one_tone_matches_hbsp(
    deck: &str,
    solved: usize,
    reported: i32,
    tolerance: impl Fn(Complex64) -> Value,
) -> QpspAnalysisResult {
    let offset = 0.13e6;
    let periodic = hbsp(deck, 2 * solved, solved as i32, offset);
    let hb_bands = 2 * solved + 1;
    let tuples = (-reported..=reported).map(|k| [k, 0]).collect::<Vec<_>>();
    let (netlist, engine, point) = steady(deck, [solved, 1], None);
    let result = qpsp(
        &netlist,
        &engine,
        &point,
        request(&[offset], listed(&tuples)),
    );
    for output in 0..2 {
        for input in 0..2 {
            for (output_band, k) in (-reported..=reported).enumerate() {
                for (input_band, m) in (-reported..=reported).enumerate() {
                    let expected = periodic.data[0].get(
                        output * hb_bands + (k + solved as i32) as usize + 1,
                        input * hb_bands + (m + solved as i32) as usize + 1,
                    );
                    let value = result.coefficient(0, output, output_band, input, input_band);
                    assert!(
                        (value - expected).norm() < tolerance(expected),
                        "S{}{}[k={k},m={m}]: {value} against Hbsp {expected}",
                        output + 1,
                        input + 1
                    );
                }
            }
        }
    }
    // The silent tone couples nothing: no wave crosses between its sidebands.
    let all = qpsp(
        &netlist,
        &engine,
        &point,
        request(&[offset], QpspLattices::All),
    );
    for output in 0..2 {
        for input in 0..2 {
            for (output_band, k) in all.lattices.iter().enumerate() {
                for (input_band, m) in all.lattices.iter().enumerate() {
                    if k[1] != m[1] {
                        let value = all.coefficient(0, output, output_band, input, input_band);
                        assert!(value.norm() < 1e-12, "{k:?} from {m:?}: {value}");
                    }
                }
            }
        }
    }
    result
}

#[test]
fn with_one_tone_driven_qpsp_scatters_as_hbsp_does() {
    // An ideal multiplier is exact in both solves.
    let multiplier = format!(
        "one-LO multiplier
P1 a 0 portnum=1 z0=50
RA a 0 50
V1 c1 0 SIN(0 1 {F1})
B1 0 b I=0.01*V(a)*V(c1)
RB b 0 50
P2 b 0 portnum=2 z0=50
.end
"
    );
    let result = assert_one_tone_matches_hbsp(&multiplier, 2, 2, |_| 1e-10);
    // Half the drive reaches node a; the upper sideband takes -j/2 of the
    // carrier and the lower +j/2, into 25 ohms.
    let zero = result.lattice_index(&[0, 0]).unwrap();
    for (tuple, expected) in [([1, 0], -0.125), ([-1, 0], 0.125)] {
        let band = result.lattice_index(&tuple).unwrap();
        let value = result.coefficient(0, 1, band, 0, zero);
        assert!(
            (value - Complex64::new(0.0, expected)).norm() < 1e-10,
            "{value}"
        );
    }
    // A weakly pumped diode: each solve truncates at twice the reported
    // sidebands, so the two differ only by their truncation and tolerances.
    assert_one_tone_matches_hbsp(
        &format!(
            "weakly pumped diode mixer
P1 rf 0 portnum=1 z0=50
CRF rf x 1n
VLO lo 0 SIN(0.65 0.05 {F1})
RLO lo x 200
D1 x if DM
RIF if 0 100
P2 if 0 portnum=2 z0=50
.model DM D(IS=1e-14 CJO=1p)
.end
"
        ),
        4,
        2,
        |expected| 1e-7 + 1e-6 * expected.norm(),
    );
}

#[test]
fn an_ideal_two_carrier_multiplier_converts_by_the_carrier_products() {
    let deck = format!(
        "two-LO multiplier
P1 a 0 portnum=1 z0=50
RA a 0 50
{}B1 0 b I=0.01*V(a)*V(c1)*V(c2)
RB b 0 50
P2 b 0 portnum=2 z0=50
.end
",
        pumps()
    );
    let (netlist, engine, point) = steady(&deck, [1, 1], None);
    let result = qpsp(
        &netlist,
        &engine,
        &point,
        request(&[0.0, 0.21e6], QpspLattices::All),
    );
    assert_eq!(result.lattices.len(), 9);
    // Half the drive reaches node a. Each carrier gives -j/2 of itself to its
    // upper sideband and +j/2 to its lower, and the current lands on 25 ohms.
    let carrier = |k: i32| match k {
        1 => Complex64::new(0.0, -0.5),
        -1 => Complex64::new(0.0, 0.5),
        _ => Complex64::ZERO,
    };
    for offset in 0..2 {
        for (output_band, k) in result.lattices.iter().enumerate() {
            for (input_band, m) in result.lattices.iter().enumerate() {
                let conversion = 0.01 * 0.5 * 50.0 * carrier(k[0] - m[0]) * carrier(k[1] - m[1]);
                for output in 0..2 {
                    for input in 0..2 {
                        let expected = if (output, input) == (1, 0) {
                            conversion
                        } else {
                            Complex64::ZERO
                        };
                        let value =
                            result.coefficient(offset, output, output_band, input, input_band);
                        assert!(
                            (value - expected).norm() < 1e-10,
                            "S{}{}[k={k:?},m={m:?}]: {value}, expected {expected}",
                            output + 1,
                            input + 1
                        );
                    }
                }
            }
        }
    }
    let zero = result.lattice_index(&[0, 0]).unwrap();
    for (tuple, expected) in [
        ([1, 1], -0.0625),
        ([1, -1], 0.0625),
        ([-1, 1], 0.0625),
        ([-1, -1], -0.0625),
    ] {
        let band = result.lattice_index(&tuple).unwrap();
        assert!((result.coefficient(1, 1, band, 0, zero) - expected).norm() < 1e-10);
    }
}

const T_SERIES: [Value; 2] = [20.0, 30.0];

fn pumped_conductance(theta: [Value; 2]) -> Value {
    0.02 * (1.0 + 0.3 * theta[0].sin()) * (1.0 + 0.2 * theta[1].sin())
}

fn pumped_t_deck(ports: &str) -> String {
    format!(
        "pumped resistive T
{ports}R1 p m {}
R2 m q {}
{}BG m 0 I=V(m)*0.02*(1+0.3*V(c1))*(1+0.2*V(c2))
.end
",
        T_SERIES[0],
        T_SERIES[1],
        pumps()
    )
}

const MATCHED_PORTS: &str = "P1 p 0 portnum=1 z0=50\nP2 q 0 portnum=2 z0=50\n";

/// The memoryless T's instantaneous scattering matrix in 50 ohms, row-major.
fn t_scattering(theta: [Value; 2]) -> [Value; 4] {
    let shunt = 1.0 / pumped_conductance(theta);
    let z0 = 50.0;
    let (a, d) = (T_SERIES[0] + shunt + z0, T_SERIES[1] + shunt + z0);
    let det = a * d - shunt * shunt;
    [
        1.0 - 2.0 * z0 * d / det,
        2.0 * z0 * shunt / det,
        2.0 * z0 * shunt / det,
        1.0 - 2.0 * z0 * a / det,
    ]
}

/// The time-varying scattering matrix's Fourier coefficient at `n`, by
/// 64 × 64 quadrature over both carrier phases.
fn t_coefficient(n: [i32; 2]) -> [Complex64; 4] {
    let points = 64;
    let mut sum = [Complex64::ZERO; 4];
    for i in 0..points {
        for j in 0..points {
            let theta = [
                TAU * i as Value / points as Value,
                TAU * j as Value / points as Value,
            ];
            let phase = Complex64::from_polar(
                1.0,
                -(Value::from(n[0]) * theta[0] + Value::from(n[1]) * theta[1]),
            );
            for (total, value) in sum.iter_mut().zip(t_scattering(theta)) {
                *total += phase * value;
            }
        }
    }
    sum.map(|total| total / (points * points) as Value)
}

#[test]
fn a_pumped_memoryless_network_scatters_by_the_fourier_series_of_its_s_matrix() {
    let (netlist, engine, point) = steady(&pumped_t_deck(MATCHED_PORTS), [4, 4], Some(4));
    let tuples = [[0, 0], [1, 0], [0, 1], [1, 1], [1, -1], [-1, 0]];
    let result = qpsp(
        &netlist,
        &engine,
        &point,
        request(&[0.29e6], listed(&tuples)),
    );
    for (output_band, k) in tuples.iter().enumerate() {
        for (input_band, m) in tuples.iter().enumerate() {
            let expected = t_coefficient([k[0] - m[0], k[1] - m[1]]);
            for output in 0..2 {
                for input in 0..2 {
                    let value = result.coefficient(0, output, output_band, input, input_band);
                    let expected = expected[output * 2 + input];
                    assert!(
                        (value - expected).norm() < 1e-7,
                        "S{}{}[k={k:?},m={m:?}]: {value} against {expected}",
                        output + 1,
                        input + 1
                    );
                }
            }
        }
    }
    // Every sideband pair is reciprocal, and the whole lattice is passive.
    let all = qpsp(
        &netlist,
        &engine,
        &point,
        request(&[0.29e6], QpspLattices::All),
    );
    let bands = all.lattices.len();
    for output_band in 0..bands {
        for input_band in 0..bands {
            let forward = all.coefficient(0, 1, output_band, 0, input_band);
            let reverse = all.coefficient(0, 0, output_band, 1, input_band);
            assert!(
                (forward - reverse).norm() < 1e-9,
                "{:?} from {:?}: {forward} against {reverse}",
                all.lattices[output_band],
                all.lattices[input_band]
            );
        }
    }
    let rows = all.scattering[0]
        .chunks(all.channels())
        .map(<[Complex64]>::to_vec)
        .collect::<Vec<_>>();
    let quality = network_quality_with_abort(&rows, 1e-9, &NoAbort).unwrap();
    assert!(
        quality.largest_singular_value <= 1.0 + 1e-9,
        "{}",
        quality.largest_singular_value
    );
}

#[test]
fn a_pumped_network_with_memory_stays_passive_across_the_lattice() {
    let deck = format!(
        "pumped RC
P1 p 0 portnum=1 z0=50
BS p m I=(V(p)-V(m))*0.02*(1+0.5*V(c1))*(1+0.4*V(c2))
C1 m 0 2n
R2 m q 30
{}P2 q 0 portnum=2 z0=50
.end
",
        pumps()
    );
    let (netlist, engine, point) = steady(&deck, [3, 3], Some(3));
    let result = qpsp(
        &netlist,
        &engine,
        &point,
        request(&[0.0, 0.29e6, 0.71e6], QpspLattices::All),
    );
    for matrix in &result.scattering {
        let rows = matrix
            .chunks(result.channels())
            .map(<[Complex64]>::to_vec)
            .collect::<Vec<_>>();
        let quality = network_quality_with_abort(&rows, 1e-9, &NoAbort).unwrap();
        assert!(
            quality.largest_singular_value <= 1.0 + 1e-9,
            "{}",
            quality.largest_singular_value
        );
        assert!(quality.largest_singular_value > 0.1);
    }
}

#[test]
fn ports_terminated_off_their_reference_report_the_matched_matrix() {
    let tuples = [[0, 0], [1, 0], [1, 1]];
    let run = |ports: &str| {
        let (netlist, engine, point) = steady(&pumped_t_deck(ports), [3, 3], Some(3));
        qpsp(
            &netlist,
            &engine,
            &point,
            request(&[0.29e6], listed(&tuples)),
        )
    };
    let matched = run("P1 p 0 portnum=1 z0=50\nP2 q 0 portnum=2 z0=75\n");
    let multiplied = run(".subckt generator a b params: number=1 reference=50
P1 a b portnum={number} z0={reference}
.ends
X1 p 0 generator M=2 number=1 reference=50
X2 q 0 generator M=0.5 number=2 reference=75
");
    assert_eq!(
        multiplied
            .ports
            .iter()
            .map(|port| port.z0)
            .collect::<Vec<_>>(),
        [50.0, 75.0]
    );
    for (left, right) in matched.scattering[0].iter().zip(&multiplied.scattering[0]) {
        assert!((left - right).norm() < 1e-9, "{left} against {right}");
    }
}

#[test]
fn qpsp_refuses_what_it_cannot_run_with_what_to_change() {
    let deck = format!(
        "two-LO multiplier
P1 a 0 portnum=1 z0=50
RA a 0 50
{}B1 0 b I=0.01*V(a)*V(c1)*V(c2)
RB b 0 50
P2 b 0 portnum=2 z0=50
.end
",
        pumps()
    );
    let (netlist, engine, point) = steady(&deck, [1, 1], None);
    let mut undeclared = request(&[1e3], QpspLattices::Zero);
    undeclared.ports = vec![2, 3];
    for (request, expected) in [
        (
            undeclared,
            "QPSP: port 3 does not exist; the circuit declares ports 1 and 2. List declared \
             ports in PORTS=, or add a port element with portnum=3 to the circuit",
        ),
        (
            request(&[1e3], listed(&[[2, 0]])),
            "QPSP: sideband (2,0) lies outside the harmonics the .QPSS before it keeps \
             (HARMS=(1,1)); raise them on the .QPSS card or remove the sideband",
        ),
        (
            request(&[1e3], QpspLattices::Listed(vec![vec![1, 0, 0]])),
            "QPSP: sideband (1,0,0) has 3 coordinates, but the .QPSS before it has 2 tones; \
             give each sideband one coordinate per tone",
        ),
        (
            request(&[1e3], listed(&[[1, 0], [0, 0], [1, 0]])),
            "QPSP: sideband (1,0) is listed twice in LATTICES=; list each sideband once",
        ),
        (
            request(&[1e3, 1e3], QpspLattices::Zero),
            "QPSP: the sweep frequencies must be strictly increasing; sort them and remove \
             repeats",
        ),
    ] {
        assert_eq!(refusal(&netlist, &engine, &point, request), expected);
    }
    let negative = refusal(
        &netlist,
        &engine,
        &point,
        request(&[-1.0], QpspLattices::Zero),
    );
    let ac = crate::engine::ac::validate_ac_frequencies(&[-1.0])
        .unwrap_err()
        .to_string();
    assert_eq!(format!("Circuit error: {negative}"), ac);

    let (netlist, engine, point) = steady(&deck, [1, 1], Some(1));
    assert_eq!(
        refusal(
            &netlist,
            &engine,
            &point,
            request(&[1e3], listed(&[[1, 1]]))
        ),
        "QPSP: sideband (1,1) lies outside the harmonics the .QPSS before it keeps \
         (HARMS=(1,1), MAXMIXING=1); raise them on the .QPSS card or remove the sideband"
    );

    let (netlist, engine, point) = steady(
        &format!("no ports\nR1 a 0 50\n{}.end\n", pumps()),
        [1, 1],
        None,
    );
    assert_eq!(
        refusal(
            &netlist,
            &engine,
            &point,
            request(&[1e3], QpspLattices::Zero)
        ),
        "QPSP: the circuit has no ports; add a port element (P with portnum= and z0=) to the \
         circuit, so its termination is part of the steady state .QPSS solves"
    );

    let text = format!(
        "Modulated oscillator\nCx x 0 1\nCy y 0 1\nBx 0 x I={{(1-v(x)^2-v(y)^2)*v(x)-(1+.1*sqrt(2)*cos(sqrt(2)*time))*v(y)}}\nBy 0 y I={{(1-v(x)^2-v(y)^2)*v(y)+(1+.1*sqrt(2)*cos(sqrt(2)*time))*v(x)}}\n.QPSS {} {} HARMS=(2,3) POINTS=(13,25) RELTOL=1e-8 OSCTONE=1 OSCNODE=x OSCAMPLITUDE=.8 OSCMINAMPLITUDE=.01 OSCFREQSTEP=.15 OSCTUPLE=(1,0) OSCSEED=(y,.8,-90)\n.end\n",
        1.2 / TAU,
        SQRT_2 / TAU
    );
    let netlist = Netlist::parse(&text).unwrap();
    let AnalysisCommand::Qpss(card) = &netlist.analyses[0] else {
        panic!("QPSS card expected")
    };
    let engine = Engine::new(SimulationConfig::default());
    let point = engine
        .run_qpss(&netlist, QpssConfig::from_qpss_card(card).unwrap())
        .unwrap();
    // Port noise and mixed mode change nothing: the steady state is refused.
    let mut noisy = request(&[0.0], QpspLattices::Zero);
    noisy.mixed_mode = true;
    noisy.noise_correlations = true;
    noisy.noise_reference = Some(QpspNoiseReference::default());
    assert_eq!(
        refusal(&netlist, &engine, &point, noisy),
        "QPSP: the .QPSS before it has a free-running tone (OSCTONE=), and QPSP runs only on \
         a driven steady state; drive that tone with a source and remove OSCTONE="
    );
    assert_eq!(
        refusal(
            &netlist,
            &engine,
            &point,
            request(&[0.0], QpspLattices::Zero)
        ),
        "QPSP: the .QPSS before it has a free-running tone (OSCTONE=), and QPSP runs only on \
         a driven steady state; drive that tone with a source and remove OSCTONE="
    );
}

#[test]
fn a_qpsp_card_resolves_its_sweep_as_sp_does_and_writes_back_the_same_request() {
    let parse = |line: &str| {
        let netlist = Netlist::parse(&format!("card\nR1 a 0 50\n{line}\n.end\n")).unwrap();
        let AnalysisCommand::Qpsp(card) = &netlist.analyses[0] else {
            panic!("QPSP card expected")
        };
        card.as_ref().clone()
    };
    let card = parse(
        ".QPSP DEC 5 1k 1MEG PORTS=(2,1) LATTICES=((0,0),(1,-1)) SOLVER=DIRECT LINEARTOL=1e-11",
    );
    let request = QpspRequest::from_qpsp_card(&card).unwrap();
    let limits = crate::ResourceLimits::default();
    assert_eq!(
        request.offsets_hz,
        crate::engine::sp::card_frequency_grid(
            crate::netlist::FreqVariation::Dec,
            5,
            1e3,
            1e6,
            limits.max_result_values,
            &NoAbort
        )
        .unwrap()
    );
    assert_eq!(request.ports, [2, 1]);
    assert_eq!(
        request.solver.linear.method,
        QuasiPeriodicLinearMethod::Direct
    );
    assert_eq!(request.solver.linear.relative_tolerance, 1e-11);
    for request in [
        request,
        QpspRequest::from_qpsp_card(&parse(".QPSP LIST=(0,250,1e5) LATTICES=ALL")).unwrap(),
        QpspRequest::from_qpsp_card(&parse(".QPSP LIN 3 0 2MEG")).unwrap(),
        QpspRequest::from_qpsp_card(&parse(
            ".QPSP LIN 2 1k 2k MIXEDMODE=YES DONOISE=YES NOISEIN=1 NOISEOUT=3 \
             NOISEOUTLATTICE=(1,-1) IMAGELATTICE=(-1,1) TREF=300 TUNUSED=0",
        ))
        .unwrap(),
        QpspRequest::from_qpsp_card(&parse(".QPSP LIN 2 1k 2k DONOISE=YES")).unwrap(),
    ] {
        let written = request.to_spice().unwrap();
        assert_eq!(
            QpspRequest::from_qpsp_card(&parse(&written)).unwrap(),
            request,
            "{written}"
        );
        let saved = serde_json::to_value(&request).unwrap();
        assert_eq!(
            serde_json::from_value::<QpspRequest>(saved).unwrap(),
            request
        );
    }
    let mut small = limits;
    small.max_result_values = 4;
    let refused =
        QpspRequest::from_qpsp_card_with_abort(&parse(".QPSP DEC 5 1k 1MEG"), &small, &NoAbort)
            .unwrap_err()
            .to_string();
    let sp = crate::engine::sp::card_frequency_grid(
        crate::netlist::FreqVariation::Dec,
        5,
        1e3,
        1e6,
        4,
        &NoAbort,
    )
    .unwrap_err()
    .to_string();
    assert_eq!(refused, sp);
}

/// Solving every drive against one per-offset build gives exactly what
/// solving each drive alone gives.
#[test]
fn drives_solved_together_match_each_drive_solved_alone() {
    let deck = format!(
        "pumped diode
P1 a 0 portnum=1 z0=50
VB vb 0 0.62
RB vb x 100
CA a x 2n
D1 x 0 DM
{}BM x 0 I=1e-3*V(c1)*V(c2)*V(x)
P2 x 0 portnum=2 z0=50
.model DM D(IS=1e-14 CJO=2p)
.end
",
        pumps()
    );
    let (netlist, engine, point) = steady(&deck, [2, 2], None);
    let grid = engine
        .validate_qpss_operating_point_with_abort(&netlist, &point, &NoAbort)
        .unwrap();
    let circuit = engine
        .build_circuit_with_rf_ports(&netlist, &[], &NoAbort)
        .unwrap()
        .circuit;
    let orbit = point.complete_spectra();
    let unknowns = orbit.len();
    let node = |name: &str| {
        point
            .node_names()
            .iter()
            .position(|node| node.eq_ignore_ascii_case(name))
            .unwrap()
    };
    // Current injections into the pumped nodes, one sideband or several.
    let drives = vec![
        vec![(node("x"), grid.dc_index(), Complex64::new(1e-3, 0.0))],
        vec![
            (node("a"), 3, Complex64::new(5e-4, -2e-3)),
            (node("x"), grid.len() - 1, Complex64::new(-1e-3, 2.5e-4)),
        ],
        vec![(node("x"), grid.len() / 3, Complex64::new(0.0, 1e-3))],
    ];
    let offsets = [0.0, 0.13e6, 0.41e6];
    let limits = crate::ResourceLimits::default();
    for method in [
        QuasiPeriodicLinearMethod::Direct,
        QuasiPeriodicLinearMethod::Krylov,
    ] {
        let mut config = QuasiPeriodicAcConfig::default();
        config.linear.method = method;
        let mut together = Vec::new();
        engine
            .qpss_circuit_solver(&circuit, &grid, true)
            .unwrap()
            .visit_quasi_periodic_ac_drives_from_orbit_with_abort(
                grid.clone(),
                &config,
                orbit,
                &offsets,
                &drives,
                &limits,
                &NoAbort,
                |offset, drive, solution| {
                    together.push((offset, drive, solution.clone()));
                    Ok(())
                },
            )
            .unwrap();
        assert_eq!(together.len(), offsets.len() * drives.len());
        for (drive_index, drive) in drives.iter().enumerate() {
            let mut sources = vec![vec![Complex64::ZERO; grid.len()]; unknowns];
            for &(row, index, value) in drive {
                sources[row][index] += value;
            }
            let alone = engine
                .qpss_circuit_solver(&circuit, &grid, true)
                .unwrap()
                .solve_quasi_periodic_ac_from_orbit_with_abort(
                    grid.clone(),
                    &config,
                    orbit,
                    None,
                    &offsets,
                    &sources,
                    &limits,
                    &NoAbort,
                )
                .unwrap();
            for (offset_index, single) in alone.iter().enumerate() {
                let (_, _, batched) = together
                    .iter()
                    .find(|(offset, drive, _)| (*offset, *drive) == (offset_index, drive_index))
                    .unwrap();
                assert_eq!(batched.offset_hz, single.offset_hz);
                for (left, right) in batched
                    .spectra
                    .iter()
                    .flatten()
                    .zip(single.spectra.iter().flatten())
                {
                    assert!(
                        (left - right).norm() <= 1e-12,
                        "{method:?}, drive {drive_index}, offset {offset_index}: {left} against {right}"
                    );
                }
            }
        }
    }
}
