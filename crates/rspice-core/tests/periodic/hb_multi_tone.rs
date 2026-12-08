//! A multi-tone sine as the drive of harmonic balance and quasi-periodic
//! steady state.
//!
//! Two equal tones `A sin(w1 t) + A sin(w2 t)` into `out = in + a in^3` give,
//! from the cube's expansion, `A + 9/4 a A^3` at each tone and `3/4 a A^3` at
//! the third-order products `2 f1 - f2` and `2 f2 - f1`, every one a quarter
//! turn behind the cosine reference as the sines are. The same circuit driven
//! by two series one-tone SINs is the same drive, so it gives the same
//! spectrum.

use num_complex::Complex64;
use rspice_core::abort_signal::NoAbort;
use rspice_core::analysis::harmonic_balance::HbConfig;
use rspice_core::analysis::pac::{PacConfig, PacResult, PacSweepType};
use rspice_core::analysis::quasi_periodic::QuasiPeriodicGrid;
use rspice_core::engine::{
    Engine, HbAnalysisResult, QpssConfig, QpssOperatingPoint, SimulationConfig, SimulationError,
};
use rspice_core::netlist::{AnalysisCommand, Netlist};

const AMPLITUDE: f64 = 0.1;
const CUBIC: f64 = 2.0;

/// The cubic, driven at `in` by `drive`, with `analysis` on it.
fn cubic(drive: &str, analysis: &str) -> Netlist {
    let deck = format!(
        "two tones into a cubic\n{drive}\nR1 in 0 1k\nB1 0 out I=V(in)+{CUBIC}*V(in)*V(in)*V(in)\nR2 out 0 1\n{analysis}\n.end\n"
    );
    Netlist::parse(&deck).unwrap_or_else(|error| panic!("{deck}\n{error}"))
}

const ONE_SOURCE: &str = "V1 in 0 SIN(0 0.1 1MEG) TONE(0.1 1.01MEG)";
const SERIES_SINS: &str = "V1 in mid SIN(0 0.1 1MEG)\nV2 mid 0 SIN(0 0.1 1.01MEG)";

fn run_hb(netlist: &Netlist) -> Result<HbAnalysisResult, SimulationError> {
    let card = netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::Hb(card) => Some(card),
            _ => None,
        })
        .expect("an .HB card");
    let config = HbConfig::from_hb_card(card, &netlist.options).expect("the card configures");
    Engine::new(SimulationConfig::default()).run_hb_with_abort(netlist, config, &NoAbort)
}

fn spectrum(result: &HbAnalysisResult, node: &str) -> Vec<Complex64> {
    result
        .result
        .spectral_voltages
        .iter()
        .find(|voltage| voltage.node_name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("node {node} present"))
        .coefficients
        .clone()
}

/// The closed-form output phasors: each tone, then `2 f1 - f2` and `2 f2 - f1`.
fn closed_form() -> (Complex64, Complex64) {
    let quarter_turn_behind = Complex64::new(0.0, -1.0);
    let cube = CUBIC * AMPLITUDE.powi(3);
    (
        quarter_turn_behind * (AMPLITUDE + 2.25 * cube),
        quarter_turn_behind * (0.75 * cube),
    )
}

fn assert_close(actual: Complex64, expected: Complex64, what: &str) {
    assert!(
        (actual - expected).norm() <= 1e-9 * AMPLITUDE,
        "{what}: {actual} vs closed form {expected}"
    );
}

/// On the 10 kHz basis the tones are harmonics 100 and 101 and the
/// third-order products 99 and 102.
#[test]
fn two_tones_from_one_source_give_the_closed_form_intermodulation() {
    for analysis in [
        ".HB 1MEG 1.01MEG HARMS=3 SOURCE1=V1 SOURCE2=V1",
        ".HB 1MEG 1.01MEG HARMS=3",
    ] {
        let result = run_hb(&cubic(ONE_SOURCE, analysis)).expect("HB solves");
        assert!(result.converged, "{analysis}");
        assert!((result.fundamental_freq - 1e4).abs() <= 1e-3, "{analysis}");
        let out = spectrum(&result, "out");
        let (tone, product) = closed_form();
        for (harmonic, expected, what) in [
            (100, tone, "f1"),
            (101, tone, "f2"),
            (99, product, "2 f1 - f2"),
            (102, product, "2 f2 - f1"),
        ] {
            assert_close(out[harmonic], expected, &format!("{analysis}: {what}"));
        }
    }
}

#[test]
fn one_two_tone_source_and_two_series_sins_give_the_same_spectrum() {
    let one = run_hb(&cubic(
        ONE_SOURCE,
        ".HB 1MEG 1.01MEG HARMS=3 SOURCE1=V1 SOURCE2=V1",
    ))
    .expect("HB solves");
    let series = run_hb(&cubic(
        SERIES_SINS,
        ".HB 1MEG 1.01MEG HARMS=3 SOURCE1=V1 SOURCE2=V2",
    ))
    .expect("HB solves");
    for node in ["in", "out"] {
        let (one, series) = (spectrum(&one, node), spectrum(&series, node));
        assert_eq!(one.len(), series.len());
        for (harmonic, (one, series)) in one.iter().zip(&series).enumerate() {
            assert!(
                (one - series).norm() <= 1e-12,
                "v({node}) harmonic {harmonic}: one source {one}, series SINs {series}"
            );
        }
    }
}

#[test]
fn a_tone_off_the_harmonic_balance_basis_is_refused_before_solving() {
    for (drive, analysis, refusal) in [
        (
            ONE_SOURCE,
            ".HB 1MEG HARMS=3",
            "V1's tone at 1.01 MHz is neither a fundamental of the harmonic balance (1 MHz) \
             nor a mixing product it keeps; add the tone to the analysis or remove it from V1",
        ),
        (
            "V1 in 0 SIN(0 0.1 1MEG) TONE(0.1 3MEG)",
            ".HB 1MEG HARMS=2",
            "V1's tone at 3 MHz is neither a fundamental of the harmonic balance (1 MHz) \
             nor a mixing product it keeps; add the tone to the analysis or remove it from V1",
        ),
        (
            "V1 in 0 SIN(0 0.1 1MEG) TONE(0.1 1.01MEG) TONE(0.1 1.015MEG)",
            ".HB 1MEG 1.01MEG HARMS=3 SOURCE1=V1 SOURCE2=V1",
            "V1's tone at 1.015 MHz is neither a fundamental of the harmonic balance \
             (1 MHz and 1.01 MHz) nor a mixing product it keeps; add the tone to the analysis \
             or remove it from V1",
        ),
    ] {
        let error = run_hb(&cubic(drive, analysis))
            .expect_err(analysis)
            .to_string();
        assert!(error.contains(refusal), "{drive} / {analysis}: {error}");
    }
}

/// A tone the analysis keeps as a harmonic of its fundamental is no refusal:
/// a 3 MHz tone on a 1 MHz harmonic balance sits on the third harmonic.
#[test]
fn a_tone_on_a_kept_harmonic_drives_it() {
    let result = run_hb(&cubic(
        "V1 in 0 SIN(0 0.1 1MEG) TONE(0.05 3MEG 90)",
        ".HB 1MEG HARMS=9",
    ))
    .expect("HB solves");
    let input = spectrum(&result, "in");
    assert_close(input[1], Complex64::new(0.0, -0.1), "1 MHz");
    assert_close(input[3], Complex64::new(0.05, 0.0), "3 MHz");
}

fn run_qpss(netlist: &Netlist) -> Result<QpssOperatingPoint, SimulationError> {
    let card = netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::Qpss(card) => Some(card.clone()),
            _ => None,
        })
        .expect("a .QPSS card");
    let config = QpssConfig::from_qpss_card(&card).expect("the card configures");
    Engine::new(SimulationConfig::default()).run_qpss_with_abort(netlist, config, &NoAbort)
}

fn node_row(point: &QpssOperatingPoint, node: &str) -> usize {
    point
        .node_names()
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("node {node} in {:?}", point.node_names()))
}

/// Two incommensurate tones, 1 MHz and 1/sqrt(2) MHz, from one source: the
/// quasi-periodic steady state is the series SINs' bin for bin, and its tones
/// and third-order products are the closed form.
#[test]
fn two_incommensurate_tones_from_one_source_match_series_sins_in_qpss() {
    let second = 1e6 / std::f64::consts::SQRT_2;
    let analysis = format!(".QPSS 1MEG {second} HARMS=(3,3) SOLVER=DIRECT RELTOL=1e-10");
    let one = run_qpss(&cubic(
        &format!("V1 in 0 SIN(0 0.1 1MEG) TONE(0.1 {second})"),
        &analysis,
    ))
    .expect("the one-source QPSS converges");
    let series = run_qpss(&cubic(
        &format!("V1 in mid SIN(0 0.1 1MEG)\nV2 mid 0 SIN(0 0.1 {second})"),
        &analysis,
    ))
    .expect("the series-SIN QPSS converges");
    let grid = QuasiPeriodicGrid::new_with_abort(
        one.resolved_grid_config().unwrap(),
        &rspice_core::ResourceLimits::default(),
        &NoAbort,
    )
    .unwrap();
    for node in ["in", "out"] {
        let (row_one, row_series) = (node_row(&one, node), node_row(&series, node));
        let (one, series) = (&one.spectra()[row_one], &series.spectra()[row_series]);
        assert_eq!(one.len(), series.len());
        for (bin, (one, series)) in one.iter().zip(series).enumerate() {
            assert!(
                (one - series).norm() <= 1e-12,
                "v({node}) bin {bin}: one source {one}, series SINs {series}"
            );
        }
    }
    // QPSS keeps two-sided coefficients: a physical peak phasor is twice one.
    let out = &one.spectra()[node_row(&one, "out")];
    let peak = |tuple: [i32; 2]| 2.0 * out[grid.index_of(&tuple).unwrap()];
    let (tone, product) = closed_form();
    assert_close(peak([1, 0]), tone, "f1");
    assert_close(peak([0, 1]), tone, "f2");
    assert_close(peak([2, -1]), product, "2 f1 - f2");
    assert_close(peak([-1, 2]), product, "2 f2 - f1");
}

#[test]
fn a_tone_off_the_quasi_periodic_lattice_is_refused_before_solving() {
    let second = 1e6 / std::f64::consts::SQRT_2;
    let error = run_qpss(&cubic(
        &format!("V1 in 0 SIN(0 0.1 1MEG) TONE(0.1 {second}) TONE(0.1 1.5MEG)"),
        &format!(".QPSS 1MEG {second} HARMS=(3,3) SOLVER=DIRECT"),
    ))
    .expect_err("a tone off the lattice is refused")
    .to_string();
    for part in [
        "V1's tone at 1.5 MHz is neither a fundamental of the quasi-periodic steady state (1 MHz and ",
        "nor a mixing product it keeps; add the tone to the analysis or remove it from V1",
    ] {
        assert!(error.contains(part), "{error}");
    }
}

/// Periodic AC around a steady state pumped by one two-tone source:
/// `out = in (1 + lo^2)` with `lo = A1 sin(w t) + A2 sin(2 w t + phi)` has the
/// time-varying gain `g(t) = 1 + lo^2`, whose Fourier coefficients are the
/// conversion from the input's sideband 0 to each output sideband:
/// `g0 = 1 + (A1^2 + A2^2)/2`, `g1 = A1 A2 e^{j phi}/2`, `g2 = -A1^2/4`,
/// `g3 = -A1 A2 e^{j phi}/2`, `g4 = -A2^2 e^{2j phi}/4`, and `g-n = conj(gn)`.
/// The same pump from two series SINs converts the same.
#[test]
fn periodic_ac_around_a_two_tone_pump_converts_by_the_pumps_fourier_series() {
    let (a1, a2, phi) = (0.5, 0.2, 30.0_f64.to_radians());
    let mixer = |pump: &str| {
        let deck = format!(
            "two-tone pump\n{pump}\nRLO lo 0 1k\nVIN in 0 DC 0 AC 1\nRIN in 0 1k\n\
             B1 out 0 V=V(in)*(1+V(lo)*V(lo))\nROUT out 0 1k\n.end\n"
        );
        Netlist::parse(&deck).unwrap_or_else(|error| panic!("{deck}\n{error}"))
    };
    let pac = |netlist: &Netlist| -> PacResult {
        let engine = Engine::new(SimulationConfig::default());
        let carrier = engine
            .run_hb(
                netlist,
                HbConfig::new(1e6).with_harmonics(8).with_tolerance(1e-10),
            )
            .expect("harmonic balance solves");
        let config = PacConfig::new()
            .with_fundamental(1e6)
            .with_sweep(1e4, 3e5, 3)
            .with_sweep_type(PacSweepType::Linear)
            .with_sidebands(-4, 4)
            .with_input_source("VIN")
            .with_output_node("out")
            .with_tolerances(1e-10, 1e-15);
        engine
            .run_pac_from_hb_with_abort(netlist, config, &carrier.operating_point, &NoAbort)
            .expect("periodic AC on the harmonic-balance steady state")
            .result
    };
    let one = pac(&mixer("VLO lo 0 SIN(0 0.5 1MEG) TONE(0.2 2MEG 30)"));
    let series = pac(&mixer(
        "VLO lo mid SIN(0 0.5 1MEG)\nVLO2 mid 0 SIN(0 0.2 2MEG 0 0 30)",
    ));
    let turn = Complex64::from_polar(1.0, phi);
    let positive = [
        Complex64::new(1.0 + (a1 * a1 + a2 * a2) / 2.0, 0.0),
        a1 * a2 / 2.0 * turn,
        Complex64::new(-a1 * a1 / 4.0, 0.0),
        -a1 * a2 / 2.0 * turn,
        -a2 * a2 / 4.0 * turn * turn,
    ];
    let gain = |n: i32| {
        let coefficient = positive[n.unsigned_abs() as usize];
        if n < 0 {
            coefficient.conj()
        } else {
            coefficient
        }
    };
    for index in 0..one.frequencies.len() {
        for k in -4..=4 {
            let expected = gain(k);
            let (actual, stacked) = (
                one.conversion_matrix.get(index, k, 0).unwrap(),
                series.conversion_matrix.get(index, k, 0).unwrap(),
            );
            assert!(
                (actual - expected).norm() <= 1e-9 * positive[0].norm()
                    && (stacked - expected).norm() <= 1e-9 * positive[0].norm(),
                "sideband {k}: one source {actual}, series SINs {stacked}, closed form {expected}"
            );
        }
    }
}
