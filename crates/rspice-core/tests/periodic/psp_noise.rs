//! Periodic intrinsic port noise: independent circuit laws and load invariance.
use rspice_core::abort_signal::{CountingAbort, NoAbort};
use rspice_core::analysis::pac::{PacConfig, PacSweepType};
use rspice_core::analysis::s_param::PeriodicPortNoiseReference;
use rspice_core::analysis::{HbConfig, PssConfig};
use rspice_core::engine::{Engine, PspAnalysisResult, SimulationError};
use rspice_core::{Complex64, Netlist};

const KT: f64 = 1.380649e-23 * 300.15;

fn sweep(bands: i32) -> PacConfig {
    PacConfig::new()
        .with_sweep(1e4, 1e4, 1)
        .with_sweep_type(PacSweepType::Linear)
        .with_sidebands(-bands, bands)
}

fn run(deck: &str, bands: i32) -> PspAnalysisResult {
    run_with_harmonics(deck, bands, (2 * bands as usize).max(8))
}

fn run_with_harmonics(deck: &str, bands: i32, harmonics: usize) -> PspAnalysisResult {
    let netlist = Netlist::parse(deck).unwrap();
    let engine = Engine::default();
    let hb = engine
        .run_hb(
            &netlist,
            HbConfig::new(1e6)
                .with_harmonics(harmonics)
                .with_oversample(4),
        )
        .unwrap();
    engine
        .prepare_psp_from_hb_with_noise_and_abort(
            &netlist,
            sweep(bands),
            &hb.operating_point,
            true,
            &NoAbort,
        )
        .unwrap()
        .run_with_abort(&NoAbort)
        .unwrap()
}

#[test]
fn periodic_noise_waves_match_analytic_two_port_rc_and_ignore_physical_load_multiplicity() {
    for multiplicity in [0.5, 1.0, 2.0] {
        let result = run(
            &format!(
                "RC port noise
.subckt source p
P1 p 0 portnum=1 z0=50
.ends
X1 p source M={multiplicity}
P2 q 0 portnum=2 z0=75
Rd p q 100
Cq q 0 2n
.end
"
            ),
            1,
        );
        let point = &result.noise.as_ref().unwrap()[0];
        assert_eq!(point.frequency, 1e4);
        let noise = &point.wave_correlation;
        for row in 0..6 {
            for column in 0..6 {
                let expected = if row % 3 != column % 3 {
                    Complex64::ZERO
                } else {
                    let frequency = 1e4 + (row % 3) as f64 * 1e6 - 1e6;
                    let g = 0.01;
                    let a = 1.0 / 50.0 + g;
                    let d =
                        Complex64::new(1.0 / 75.0 + g, std::f64::consts::TAU * frequency * 2e-9);
                    let determinant = a * d - g * g;
                    let waves = [
                        (d - g) / determinant / 50.0_f64.sqrt(),
                        (g - a) / determinant / 75.0_f64.sqrt(),
                    ];
                    4.0 * KT * g * waves[row / 3] * waves[column / 3].conj()
                };
                assert!(
                    (noise[row][column] - expected).norm() < 2e-12 * KT,
                    "M={multiplicity}, C[{row},{column}]={} expected {expected}",
                    noise[row][column]
                );
                assert_eq!(noise[row][column], noise[column][row].conj());
            }
        }
        assert!(
            noise[1][4].im.abs() > 1e-5 * KT,
            "complex port correlation is observable"
        );
    }
}

#[test]
fn periodic_noise_excludes_external_terminations_and_supports_reversed_port_polarity() {
    for plane in ["p 0", "0 p"] {
        let resistor = run(
            &format!(
                "thermal load
P1 {plane} portnum=1 z0=50
R1 p 0 100
.end
"
            ),
            0,
        );
        let got = resistor.noise.as_ref().unwrap()[0].wave_correlation[0][0];
        assert!((got.re / KT - 8.0 / 9.0).abs() < 1e-12);
        assert_eq!(got.im, 0.0);
        let open = run(
            &format!(
                "noiseless open
P1 {plane} portnum=1 z0=50
.end
"
            ),
            0,
        );
        assert_eq!(
            open.noise.unwrap()[0].wave_correlation[0][0],
            Complex64::ZERO
        );
    }
}

#[test]
fn shooting_and_hb_noise_waves_use_the_same_authenticated_device_catalog() {
    let netlist = Netlist::parse(
        "shooting load
P1 p 0 portnum=1 z0=50
R1 p 0 100
C1 p 0 1n
.options temp=126.85
.end
",
    )
    .unwrap();
    let engine = Engine::default();
    let point = engine
        .run_pss_operating_point_with_abort(
            &netlist,
            PssConfig::new(1e6)
                .with_harmonics(8)
                .with_points_per_period(64)
                .with_tstab_periods(0),
            &NoAbort,
        )
        .unwrap();
    let data = engine
        .prepare_psp_from_pss_with_noise_and_abort(&netlist, sweep(0), &point, true, &NoAbort)
        .unwrap()
        .run_with_abort(&NoAbort)
        .unwrap();
    let got = data.noise.unwrap()[0].wave_correlation[0][0].re;
    let expected = 4.0 * 1.380649e-23 * 400.0
        / 100.0
        / (0.03_f64.powi(2) + (std::f64::consts::TAU * 1e4 * 1e-9).powi(2))
        / 50.0;
    assert!((got / expected - 1.0).abs() < 1e-11);
}

#[test]
fn periodic_switch_noise_correlations_match_independent_time_domain_quadrature() {
    for multiplicity in [1, 2] {
        let result = run(
            &format!(
                "periodic thermal load
.subckt source p
P1 p 0 portnum=1 z0=1k
.ends
X1 out source M={multiplicity}
Vlo ctl 0 SIN(0 1 1Meg)
S1 out 0 ctl 0 SWMOD
.model SWMOD SW VT=0 RON=100 ROFF=10k SMOOTH=1
.end
"
            ),
            12,
        );
        let covariance = &result.noise.as_ref().unwrap()[0].wave_correlation;
        for difference in [-2_i32, -1, 0, 1, 2] {
            let samples = 4096;
            let mut expected = Complex64::ZERO;
            for sample in 0..samples {
                let phase = std::f64::consts::TAU * (sample as f64 + 0.5) / samples as f64;
                let off = 0.5 * (1.0 - phase.sin().tanh());
                let resistance = (100.0_f64.ln() * (1.0 - off) + 10_000.0_f64.ln() * off).exp();
                let intensity = 4.0 * KT * 1000.0 * resistance / (1000.0 + resistance).powi(2);
                expected +=
                    Complex64::from_polar(intensity / samples as f64, -(difference as f64) * phase);
            }
            let got = covariance[(12 + difference) as usize][12];
            assert!(
                (got - expected).norm() < 5e-5 * KT,
                "channel {difference} correlation {got}, quadrature {expected}"
            );
        }
    }
}

/// A multiplied port's resistor is not its reference. What makes up the
/// difference holds at the sidebands a run does not report as well, and
/// makes no noise of its own.
#[test]
fn a_multiplied_port_reports_the_same_waves_and_noise_at_few_sidebands() {
    let reports = [1, 2].map(|multiplicity| {
        run_with_harmonics(
            &format!(
                "switched two-port
.subckt source p
P1 p 0 portnum=1 z0=50
.ends
X1 in source M={multiplicity}
P2 out 0 portnum=2 z0=50
VLO ctl 0 SIN(0 1 1Meg)
S1 in out ctl 0 SWMOD
C1 out 0 1n
.model SWMOD SW VT=0 RON=10 ROFF=100k SMOOTH=0.2
.end
"
            ),
            1,
            32,
        )
    });
    let [matched, multiplied] = &reports;
    assert!(matched.conversion_solve.unwrap().sideband_max > 1);
    let [a, b] = [matched, multiplied].map(|report| &report.noise.as_ref().unwrap()[0]);
    for output in 0..6 {
        for input in 0..6 {
            let [s, t] = [matched, multiplied].map(|r| r.data[0].get(output + 1, input + 1));
            assert!((s - t).norm() < 1e-9, "S[{output},{input}]: {s} != {t}");
            let [c, d] = [a, b].map(|point| point.wave_correlation[output][input]);
            assert!(
                (c - d).norm() < 1e-9 * KT,
                "Cw[{output},{input}]: {c} != {d}"
            );
        }
    }
    // Its resistor's noise stays the port's own, at every sideband.
    for reference in both_termination_rules() {
        let [f, g] = [matched, multiplied].map(|report| noise_parameters(report, &reference));
        for (f, g) in f.into_iter().zip(g) {
            assert!(
                (f - g).norm() < 1e-9 * f.norm(),
                "{reference:?}: {f} != {g}"
            );
        }
    }
}

/// One temperature for every unselected channel, and each port's own.
fn both_termination_rules() -> [PeriodicPortNoiseReference; 2] {
    [false, true].map(|terminations_at_ports| PeriodicPortNoiseReference {
        terminations_at_ports,
        ..Default::default()
    })
}

/// The noise factor, its minimum, the noise resistance and the optimum source
/// reflection at the first offset.
fn noise_parameters(
    report: &PspAnalysisResult,
    reference: &PeriodicPortNoiseReference,
) -> [Complex64; 4] {
    let noise = report
        .derive_noise_parameters_with_abort(
            reference,
            rspice_core::constants::K_BOLTZMANN,
            &NoAbort,
        )
        .unwrap()[0]
        .single_sideband;
    [
        noise.noise_factor.into(),
        noise.minimum_noise_factor.into(),
        noise.noise_resistance.into(),
        noise.optimum_source_reflection,
    ]
}

/// A termination makes noise at every sideband, and a pumped diode converts it
/// into the output from the ones a run does not report too.
#[test]
fn the_noise_parameters_do_not_depend_on_the_reported_sidebands() {
    let netlist = Netlist::parse(
        "pumped diode with a tap
P1 a 0 DC 0 SIN(0 3 1Meg) portnum=1 z0=50 noisetemp=400
P2 b 0 portnum=2 z0=50
P3 tap 0 portnum=3 z0=50 noisetemp=77
D1 a b DM
RB b 0 200
RT tap a 100
.model DM D(IS=1e-14 RS=5 CJO=2p)
.end
",
    )
    .unwrap();
    let engine = Engine::default();
    let pss = engine
        .run_pss_operating_point_with_abort(
            &netlist,
            PssConfig::new(1e6).with_points_per_period(128),
            &NoAbort,
        )
        .unwrap();
    let hb = engine
        .run_hb(
            &netlist,
            HbConfig::new(1e6).with_harmonics(32).with_oversample(4),
        )
        .unwrap()
        .operating_point;
    let around_pss = |bands| {
        engine.prepare_psp_from_pss_with_noise_and_abort(
            &netlist,
            sweep(bands),
            &pss,
            true,
            &NoAbort,
        )
    };
    let around_hb = |bands| {
        engine.prepare_psp_from_hb_with_noise_and_abort(&netlist, sweep(bands), &hb, true, &NoAbort)
    };
    let reltol = sweep(1).reltol;
    for (carrier, reports) in [
        (".pss", [1, 12].map(around_pss)),
        (".hb", [1, 12].map(around_hb)),
    ] {
        let [mut narrow, wide] =
            reports.map(|prepared| prepared.unwrap().run_with_abort(&NoAbort).unwrap());
        assert_eq!(narrow.termination_noise_temperatures_kelvin[0], 400.0);
        // What the narrow report counts beside its scattering is the wide
        // one's scattering from the sidebands between, and what that counts
        // beside its own.
        let [a, b] = [&narrow, &wide].map(|report| &report.noise.as_ref().unwrap()[0]);
        let channel = |index: usize| (index / 3) * 25 + 11 + index % 3;
        for port in 0..3 {
            for output in 0..9 {
                for input in 0..9 {
                    let (row, column) = (channel(output), channel(input));
                    let mut expected = b.unreported_terminations[port][row][column];
                    for band in (0..11).chain(14..25) {
                        let from = port * 25 + band + 1;
                        expected += wide.data[0].get(row + 1, from)
                            * wide.data[0].get(column + 1, from).conj();
                    }
                    let value = a.unreported_terminations[port][output][input];
                    assert!(
                        (value - expected).norm() <= reltol,
                        "{carrier}, port {port} on [{output},{input}]: {value} against {expected}"
                    );
                }
            }
        }
        let counted = both_termination_rules().map(|reference| {
            let [f, g] = [&narrow, &wide].map(|report| noise_parameters(report, &reference));
            for (f, g) in f.into_iter().zip(g) {
                assert!(
                    (f - g).norm() <= reltol * g.norm(),
                    "{carrier}, {reference:?}: {f} at three sidebands, {g} at twenty-five"
                );
            }
            f[0].re
        });
        // The reported channels alone miss far more of it than the tolerance.
        narrow.noise.as_mut().unwrap()[0]
            .unreported_terminations
            .clear();
        for (reference, counted) in both_termination_rules().iter().zip(counted) {
            let truncated = noise_parameters(&narrow, reference)[0].re;
            assert!(
                truncated < (1.0 - 10.0 * reltol) * counted,
                "{carrier}: {truncated} of {counted}"
            );
        }
    }
}

#[test]
fn periodic_noise_cancellation_and_resource_budget_do_not_publish_partial_results() {
    let netlist = Netlist::parse(
        "noise cancellation
P1 p 0 portnum=1 z0=50
R1 p 0 100
.end
",
    )
    .unwrap();
    let engine = Engine::default();
    let point = engine
        .run_hb(&netlist, HbConfig::new(1e6).with_harmonics(8))
        .unwrap();
    let counter = CountingAbort::new(usize::MAX);
    engine
        .prepare_psp_from_hb_with_noise_and_abort(
            &netlist,
            sweep(0),
            &point.operating_point,
            true,
            &NoAbort,
        )
        .unwrap()
        .run_with_abort(&counter)
        .unwrap();
    for threshold in [0, counter.count() / 2, counter.count() - 1] {
        let abort = CountingAbort::new(threshold);
        let error = engine
            .prepare_psp_from_hb_with_noise_and_abort(
                &netlist,
                sweep(0),
                &point.operating_point,
                true,
                &NoAbort,
            )
            .unwrap()
            .run_with_abort(&abort)
            .unwrap_err();
        assert!(matches!(error, SimulationError::Aborted), "{error}");
        assert_eq!(abort.polls_after_abort(), 0);
    }
    let mut config = rspice_core::SimulationConfig::default();
    // Enough for the carrier and S matrix, but not for the noise beside it.
    config.resource_limits.max_result_values = 70;
    let engine = Engine::new(config);
    let point = engine
        .run_hb(&netlist, HbConfig::new(1e6).with_harmonics(8))
        .unwrap();
    engine
        .prepare_psp_from_hb_with_abort(&netlist, sweep(2), &point.operating_point, &NoAbort)
        .unwrap();
    let error = engine
        .prepare_psp_from_hb_with_noise_and_abort(
            &netlist,
            sweep(2),
            &point.operating_point,
            true,
            &NoAbort,
        )
        .err()
        .expect("joint noise and scattering need 150 scalar result values");
    assert!(
        error.to_string().contains("result_values limit exceeded"),
        "{error}"
    );
}
