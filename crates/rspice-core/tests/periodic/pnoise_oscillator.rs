//! Oscillator phase noise (Demir PPV) against the closed-form RLC result.
//!
//! For a high-Q parallel-RLC negative-resistance oscillator whose only
//! modeled noise source is the tank resistor, the adjoint unity Floquet
//! mode of the (weakly perturbed) symmetric LC orbit is exactly
//! v1(t) = (cos(w0 t), Z0 sin(w0 t)) / (A w0), which satisfies Demir's
//! normalization v1^T(t) ds/dt = 1 identically. Projecting the tank-node
//! current source b = (1/C, 0) gives
//!
//!   c = (1/T) integral (S_i/2) cos^2(w0 t) / (A w0 C)^2 dt
//!     = S_i / (4 A^2 w0^2 C^2),       S_i = 4 k T / R,
//!
//! where S_i is one-sided and the diffusion uses two-sided S_i/2
//! (TCAS-I 2000, Eqs. 7, 24, 44). The carrier-normalized sideband (Eq. 41)
//! L(f_m) = f0^2 c / (pi^2 f0^4 c^2 + f_m^2) falls at exactly
//! -20 dB/decade in the white region. The gate pins c, the absolute level,
//! and the slope.

use rspice_core::NoAbort;
use rspice_core::analysis::PssConfig;
use rspice_core::engine::{Engine, PnoiseOutputVoltage, SimulationConfig};
use rspice_core::netlist::Netlist;

const K_B: f64 = 1.380649e-23;
const T_REF: f64 = 400.15;

/// The single-ended output `V(node)`.
fn at(node: &str) -> PnoiseOutputVoltage<'_> {
    PnoiseOutputVoltage {
        node,
        reference: None,
    }
}

#[test]
fn expression_capacitor_oscillator_noise_matches_radial_phase_diffusion() {
    // Each B current multiplies the radial vector field by its capacitor's
    // actual C(x,noise). This leaves a unit-circle oscillator with a known PPV,
    // while exercising terminal/control derivatives and physical IC branches.
    // A noise voltage also modulates C; its v'*dC/dnoise contribution must
    // cancel the same modulation of the B current's deterministic component.
    check_capacitor_radial_noise(
        "(1+.2*v(x)*v(x)+.3*v(nx))",
        "(1+.15*v(y)*v(y)+.25*v(nx))",
        1.0,
        0,
    );
}

#[test]
fn mutually_controlled_capacitor_oscillator_noise_matches_radial_phase_diffusion() {
    for (initial_x, stabilization) in [(0.1, 25), (1.0, 0)] {
        check_capacitor_radial_noise(
            "(1+.2*v(x)*v(x)+.3*v(y)*v(y))",
            "(1+.15*v(x)*v(x))",
            initial_x,
            stabilization,
        );
    }
}

fn check_capacitor_radial_noise(cx: &str, cy: &str, initial_x: f64, stabilization: usize) {
    use rspice_core::NoAbort;
    use rspice_core::config::{ExpressionDialect, SpiceDialect};
    use rspice_core::netlist::NetlistParseOptions;
    let netlist = Netlist::parse_with_options(
        &format!(
            "Radial capacitance noise\n\
        cx x 0 C={{1m*{cx}}} IC={initial_x}\ncy y 0 C={{1m*{cy}}} IC=0\n\
        bx x 0 I={{-{cx}*((1-v(x)*v(x)-v(y)*v(y))*v(x)/10-v(y)+v(nx))}}\n\
        by y 0 I={{-{cy}*((1-v(x)*v(x)-v(y)*v(y))*v(y)/10+v(x)+1k*i(vsense))}}\n\
        rnx nx 0 1k\nrny ny 0 1k\nvsense ny 0 0\n.options temp=127\n.end\n"
        ),
        NetlistParseOptions {
            expression_dialect: ExpressionDialect::Xyce,
            ..Default::default()
        },
    )
    .unwrap();
    let engine = Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce))
        .resolved_for_netlist(&netlist);
    let config = PssConfig::autonomous()
        .with_period_guess(std::f64::consts::TAU / 1e3)
        .with_oscillator_node("x")
        .with_tstab_periods(stabilization)
        .with_points_per_period(256)
        .with_tolerance(1e-8);
    let point = engine
        .run_pss_operating_point_with_abort(&netlist, config.clone(), &NoAbort)
        .unwrap();
    let orbit = &point.analysis().result;
    let coordinate = |name: &str| {
        &orbit.waveforms[orbit
            .node_names
            .iter()
            .position(|node| node.eq_ignore_ascii_case(name))
            .unwrap()]
        .values
    };
    assert!((point.analysis().period * 1e3 / std::f64::consts::TAU - 1.0).abs() < 1e-3);
    for (&x, &y) in coordinate("x").iter().zip(coordinate("y")) {
        assert!((x * x + y * y - 1.0).abs() < 2e-3, "orbit ({x}, {y})");
    }
    let offsets = [10.0, 100.0];
    let result = engine
        .run_pnoise_oscillator_from_pss_with_abort(
            &netlist,
            config,
            &offsets,
            at("x"),
            &point,
            &NoAbort,
        )
        .unwrap();
    let expected = 2.0 * K_B * T_REF * 1e3;
    assert!(
        (result.diffusion_constant / expected - 1.0).abs() < 0.02,
        "c={} vs {expected}",
        result.diffusion_constant
    );
    for name in ["rnx", "rny"] {
        let contribution = result
            .phase_noise_contributors
            .iter()
            .find(|(device, _)| device.eq_ignore_ascii_case(name))
            .unwrap();
        for (index, &offset) in offsets.iter().enumerate() {
            let expected_psd = expected / (point.analysis().period * offset).powi(2);
            assert!(
                (contribution.1[index] / expected_psd - 1.0).abs() < 0.02,
                "{name}: {} vs {expected_psd}",
                contribution.1[index]
            );
        }
    }
    assert!((result.phase_error_psd[0] / result.phase_error_psd[1] - 100.0).abs() < 1e-9);
}

#[test]
fn integral_oscillator_noise_matches_radial_phase_diffusion() {
    use rspice_core::abort_signal::NoAbort;
    // x' = w*((1-r^2)*x/10-y+eta_x),
    // y' = w*((1-r^2)*y/10+x+eta_y). On the unit circle the
    // normalized adjoint is (-sin,cos)/w. Independent equal voltage
    // noise S_v on each axis therefore gives c = (S_v/2)*(1/2+1/2).
    // One input uses a voltage; the other senses a shorted resistor's
    // branch current, scaled by R to give the same voltage-noise PSD.
    for (rate, physical_y) in [(1e3, false), (1e9, false), (1e3, true)] {
        let y_equation = if physical_y {
            format!(
                "cy y 0 {}\nby y 0 i=-((1-v(x)*v(x)-v(y)*v(y))*v(y)/10+v(x)+1k*i(vsense))",
                1.0 / rate
            )
        } else {
            format!("by y 0 v={rate}*sdt((1-v(x)*v(x)-v(y)*v(y))*v(y)/10+v(x)+1k*i(vsense))")
        };
        let netlist = Netlist::parse(&format!(
            "Radial integral noise\n\
            bx x 0 v=.1+{rate}*sdt((1-v(x)*v(x)-v(y)*v(y))*v(x)/10-v(y)+v(nx))\n\
            {y_equation}\nrnx nx 0 1k\nrny ny 0 1k\nvsense ny 0 0\n.options temp=127\n.end\n",
        ))
        .unwrap();
        let engine = Engine::default().resolved_for_netlist(&netlist);
        let mut config = PssConfig::autonomous()
            .with_period_guess(std::f64::consts::TAU / rate)
            .with_oscillator_node("x")
            .with_tstab_periods(25)
            .with_points_per_period(256)
            .with_tolerance(1e-8);
        config.abstol = 1e-10 / rate;
        let point = engine
            .run_pss_operating_point_with_abort(&netlist, config.clone(), &NoAbort)
            .unwrap();
        let offsets = [rate / 100.0, rate / 10.0];
        let result = engine
            .run_pnoise_oscillator_from_pss_with_abort(
                &netlist,
                config,
                &offsets,
                at("x"),
                &point,
                &NoAbort,
            )
            .unwrap_or_else(|error| panic!("rate={rate}, physical_y={physical_y}: {error}"));
        let expected = 2.0 * K_B * T_REF * 1e3;
        assert!(
            (result.diffusion_constant / expected - 1.0).abs() < 0.02,
            "rate={rate}, physical_y={physical_y}: c={} vs {expected}",
            result.diffusion_constant
        );
        for name in ["rnx", "rny"] {
            let contribution = result
                .phase_noise_contributors
                .iter()
                .find(|(device, _)| device.eq_ignore_ascii_case(name))
                .unwrap();
            for (index, &offset) in offsets.iter().enumerate() {
                let expected_psd = expected / (point.analysis().period * offset).powi(2);
                assert!(
                    (contribution.1[index] / expected_psd - 1.0).abs() < 0.02,
                    "rate={rate}, physical_y={physical_y}, {name}: {} vs {expected_psd}",
                    contribution.1[index]
                );
            }
        }
        assert!((result.phase_error_psd[0] / result.phase_error_psd[1] - 100.0).abs() < 1e-9);
    }
}

#[test]
fn oscillator_flat_flicker_matches_doubling_thermal_noise() {
    let run = |kf: f64, dtemp: f64, ef: f64| {
        let deck = format!(
            "* thermal oscillator
L1 osc 0 1u
C1 osc 0 1u
R1 osc 0 RM 1k DTEMP={dtemp}
.model RM R(KF={kf:e} AF=0 EF={ef})
B1 osc 0 I=-0.051*v(osc)+0.025*v(osc)*v(osc)*v(osc)
I1 0 osc PULSE(0 1 10u 10n 10n 1u 1)
.end"
        );
        let netlist = Netlist::parse(&deck).unwrap();
        let engine = Engine::new(SimulationConfig::default());
        let config = PssConfig::autonomous()
            .with_period_guess(6.3e-6)
            .with_tstab_periods(30)
            .with_tolerance(1e-6)
            .with_max_iterations(60);
        let point = engine
            .run_pss_operating_point_with_abort(&netlist, config.clone(), &NoAbort)
            .unwrap();
        let mut result = engine
            .run_pnoise_oscillator_from_pss_with_abort(
                &netlist,
                config,
                &[1e3, 1e4],
                at("osc"),
                &point,
                &NoAbort,
            )
            .unwrap();
        result.integrate_band().unwrap();
        result
    };
    let thermal = 4.0 * K_B * 300.15 / 1e3;
    let baseline = run(0.0, 0.0, 0.0);
    for doubled in [run(thermal, 0.0, 0.0), run(0.0, 300.15, 0.0)] {
        let gain_db = doubled.phase_noise_dbc[0] - baseline.phase_noise_dbc[0];
        assert!(
            (gain_db - 10.0 * 2.0_f64.log10()).abs() < 0.01,
            "{gain_db} dB"
        );
        assert!((doubled.diffusion_constant / baseline.diffusion_constant - 2.0).abs() < 1e-6);
        let ratio =
            doubled.integrated_phase_noise.unwrap() / baseline.integrated_phase_noise.unwrap();
        assert!((ratio - 2.0_f64.sqrt()).abs() < 1e-6);
        assert_eq!(doubled.phase_noise_contributors.len(), 1);
        for (device, total) in doubled.phase_noise_contributors[0]
            .1
            .iter()
            .zip(&doubled.phase_error_psd)
        {
            assert!((device / total - 1.0).abs() < 1e-10);
        }
    }
    // The signed PPV of this weakly nonlinear tank is nearly a sinusoid.
    // Give the 1/f source the same density as thermal noise at the carrier.
    // Its first two sidebands contribute half each, even when its mean
    // projection vanishes. Allow for the tank's higher harmonics.
    let carrier = baseline.period.recip();
    let colored = run(thermal * carrier, 0.0, 1.0);
    for (i, &offset) in colored.frequencies.iter().enumerate() {
        let expected = 0.5 * carrier * ((carrier - offset).recip() + (carrier + offset).recip());
        let extra = colored.phase_error_psd[i] / baseline.phase_error_psd[i] - 1.0;
        assert!(
            (extra / expected - 1.0).abs() < 0.01,
            "{offset}: {extra} vs {expected}"
        );
    }
}

#[test]
fn rlc_oscillator_phase_noise_matches_the_demir_constant() {
    // L = C = 1u (Z0 = 1 ohm, f0 = 159.155 kHz), tank R = 1k. The cubic
    // b-source restores the net -0.05 S small-signal startup conductance,
    // so the orbit keeps the van der Pol amplitude A = sqrt(4*0.05/0.075).
    let deck = "\
* noisy negative-resistance lc oscillator
l1 osc 0 1u
c1 osc 0 1u
b1 osc 0 i=-0.051*v(osc)+0.025*v(osc)*v(osc)*v(osc)
i1 0 osc pulse(0 1 10u 10n 10n 1u 1)
.options rshunt=1k temp=127
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let engine = Engine::new(SimulationConfig::default());
    let config = PssConfig::autonomous()
        .with_period_guess(6.3e-6)
        .with_tstab_periods(30)
        .with_tolerance(1e-6)
        .with_max_iterations(60);

    let offsets = [1.0e3, 1.0e4, 1.0e5];
    let point = engine
        .run_pss_operating_point_with_abort(&netlist, config.clone(), &NoAbort)
        .expect("the oscillator orbit solves");
    let mut result = engine
        .run_pnoise_oscillator_from_pss_with_abort(
            &netlist,
            config,
            &offsets,
            at("osc"),
            &point,
            &NoAbort,
        )
        .expect("oscillator pnoise completes");

    assert!(!result.phase_noise_contributors.is_empty());
    for index in 0..offsets.len() {
        let sum: f64 = result
            .phase_noise_contributors
            .iter()
            .map(|(_, values)| values[index])
            .sum();
        let expected = result.phase_error_psd[index];
        assert!((sum / expected - 1.0).abs() < 1e-12);
        let phase_expected =
            2.0 * result.diffusion_constant / (result.period * offsets[index]).powi(2);
        assert!((expected / phase_expected - 1.0).abs() < 1e-12);
    }
    assert_eq!(result.integrated_phase_noise, None);
    result.integrate_band().unwrap();
    assert!(result.integrated_phase_noise.unwrap() > 0.0);

    // Analytic diffusion constant for the tank-resistor source.
    let (l, c_tank, r): (f64, f64, f64) = (1.0e-6, 1.0e-6, 1.0e3);
    let w0 = 1.0 / (l * c_tank).sqrt();
    let f0 = w0 / (2.0 * std::f64::consts::PI);
    let a2 = 4.0 * (0.051 - 1.0 / r) / (3.0 * 0.025); // describing function
    let s_i = 4.0 * K_B * T_REF / r;
    let c_expected = s_i / (4.0 * a2 * w0 * w0 * c_tank * c_tank);

    assert!(
        (result.diffusion_constant - c_expected).abs() < 0.05 * c_expected,
        "diffusion constant must match the closed-form adjoint projection: \
         got {:.4e}, want {:.4e}",
        result.diffusion_constant,
        c_expected
    );

    // Absolute level in the white (-20 dB/dec) region: L = f0^2 c / f_m^2.
    for (i, &fm) in offsets.iter().enumerate() {
        // Current noise times the cycle-averaged squared phase sensitivity
        // (1 / (2 A^2 C^2)), followed by the phase integrator 1/(2 pi f)^2.
        let phase_expected =
            s_i / (2.0 * a2 * c_tank.powi(2) * (std::f64::consts::TAU * fm).powi(2));
        assert!((result.phase_error_psd[i] / phase_expected - 1.0).abs() < 0.05);
        let expected_dbc = 10.0 * (f0 * f0 * c_expected / (fm * fm)).log10();
        assert!(
            (result.phase_noise_dbc[i] - expected_dbc).abs() < 1.0,
            "L({fm:.0e}) must sit within 1 dB of the analytic Lorentzian: \
             got {:.2} dBc/Hz, want {expected_dbc:.2} dBc/Hz",
            result.phase_noise_dbc[i]
        );
    }

    // Slope: each decade of offset must drop 20 dB (within 0.5 dB).
    let slope1 = result.phase_noise_dbc[0] - result.phase_noise_dbc[1];
    let slope2 = result.phase_noise_dbc[1] - result.phase_noise_dbc[2];
    assert!(
        (slope1 - 20.0).abs() < 0.5 && (slope2 - 20.0).abs() < 0.5,
        "white-region slope must be -20 dB/decade: got {slope1:.2}, {slope2:.2}"
    );
}

#[test]
fn deck_pnoise_around_an_autonomous_pss_card_reports_phase_noise() {
    use rspice_core::abort_signal::NoAbort;
    use rspice_core::netlist::AnalysisCommand;
    // Demir theory: an autonomous carrier yields phase noise, not a driven
    // output density, falling 20 dB per decade in the white region.
    let netlist = Netlist::parse(
        "autonomous carrier pnoise\nL1 osc 0 1u\nC1 osc 0 1u\nR1 osc 0 1k\n\
         B1 osc 0 I=-0.051*v(osc)+0.025*v(osc)*v(osc)*v(osc)\nI1 0 osc PULSE(0 1 10u 10n 10n 1u 1)\n\
         .PSS AUTONOMOUS=TRUE PERIODGUESS=6.3u TSTABPERIODS=30 MAXITER=60 DAMPING=0.8 MAXPERIODCHANGE=0.05\n\
         .PNOISE DEC 1 1k 100k OUT=V(osc)\n.end\n",
    )
    .expect("deck parses");
    let pss_card = netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::Pss(card) => Some(card),
            _ => None,
        })
        .expect(".PSS card present");
    let pnoise_card = netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::Pnoise(card) => Some(card),
            _ => None,
        })
        .expect(".PNOISE card present");
    let engine = Engine::default().resolved_for_netlist(&netlist);
    let pss = engine
        .run_pss_operating_point_with_abort(&netlist, PssConfig::from(pss_card.as_ref()), &NoAbort)
        .expect("autonomous PSS converges");
    let noise = engine
        .run_pnoise_card_from_pss_with_abort(&netlist, pnoise_card, &pss, &NoAbort)
        .expect("PNOISE completes");
    let rspice_core::engine::PeriodicNoiseResult::Oscillator { result, .. } = noise else {
        panic!("an autonomous carrier must report phase noise, got {noise:?}");
    };
    let carrier = 1.0 / result.period;
    assert!(
        (carrier / 159.155e3 - 1.0).abs() < 5e-3,
        "carrier {carrier} Hz"
    );
    assert!(result.diffusion_constant > 0.0);
    assert!(result.corner_hz > 0.0);
    assert_eq!(result.phase_noise_dbc.len(), 3);
    for pair in result.phase_noise_dbc.windows(2) {
        let step = pair[1] - pair[0];
        assert!((step + 20.0).abs() < 0.5, "decade step {step} dB");
    }
}

/// An oscillator's output noise is its carrier's power spread by L(f_m).
///
/// Demir's Eq. (35) gives the spectrum around the fundamental as the line
/// power |X_1|^2 times the unit-area Lorentzian L. A one-sided spectrum
/// doubles both, so the single-sideband density at f0 + f_m is `P1 * L(f_m)`
/// with `P1 = 2 |X_1|^2`. P1 is read here from the orbit by a quadrature of
/// the test's own, for a single-ended output, a differential one against an
/// inverted copy of the tank, and one whose reference is ground.
#[test]
fn oscillator_output_noise_is_the_carrier_power_times_the_phase_noise() {
    use rspice_core::abort_signal::NoAbort;
    use rspice_core::engine::PeriodicNoiseResult;
    use rspice_core::netlist::AnalysisCommand;
    let netlist = Netlist::parse(
        "oscillator output noise\nL1 osc 0 1u\nC1 osc 0 1u\nR1 osc 0 1k\n\
         B1 osc 0 I=-0.051*v(osc)+0.025*v(osc)*v(osc)*v(osc)\nI1 0 osc PULSE(0 1 10u 10n 10n 1u 1)\n\
         E1 inv 0 osc 0 -1\n\
         .PSS AUTONOMOUS=TRUE PERIODGUESS=6.3u TSTABPERIODS=30 MAXITER=60 DAMPING=0.8 MAXPERIODCHANGE=0.05\n\
         .PNOISE DEC 1 1k 100k OUT=V(osc)\n.PNOISE DEC 1 1k 100k OUT=V(osc,inv)\n\
         .PNOISE DEC 1 1k 100k OUT=V(osc,0)\n.end\n",
    )
    .expect("deck parses");
    let pss_card = netlist
        .analyses
        .iter()
        .find_map(|analysis| match analysis {
            AnalysisCommand::Pss(card) => Some(card),
            _ => None,
        })
        .expect(".PSS card present");
    let engine = Engine::default().resolved_for_netlist(&netlist);
    let pss = engine
        .run_pss_operating_point_with_abort(&netlist, PssConfig::from(pss_card.as_ref()), &NoAbort)
        .expect("autonomous PSS converges");
    let orbit = &pss.analysis().result;
    let waveform = |name: &str| {
        let index = orbit
            .node_names
            .iter()
            .position(|node| node.eq_ignore_ascii_case(name))
            .unwrap();
        orbit.waveforms[index].values.clone()
    };
    // 2 |X_1|^2, X_1 = (1/T) integral v(t) exp(-j w0 t) dt by the trapezoidal
    // rule on the orbit's own grid.
    let carrier_power = |values: &[f64]| {
        let (mut real, mut imaginary) = (0.0, 0.0);
        for (times, levels) in orbit.time.windows(2).zip(values.windows(2)) {
            let width = times[1] - times[0];
            for (&time, &level) in times.iter().zip(levels) {
                let phase = std::f64::consts::TAU * (time - orbit.time[0]) / orbit.period;
                real += 0.5 * width * level * phase.cos();
                imaginary -= 0.5 * width * level * phase.sin();
            }
        }
        let (real, imaginary) = (real / orbit.period, imaginary / orbit.period);
        2.0 * (real * real + imaginary * imaginary)
    };
    let tank = waveform("osc");
    let difference: Vec<f64> = tank
        .iter()
        .zip(waveform("inv"))
        .map(|(osc, inv)| osc - inv)
        .collect();
    let (single, differential) = (carrier_power(&tank), carrier_power(&difference));
    // Van der Pol: A^2 = 4 (0.051 - 1/1k) / (3 * 0.025), so P1 = A^2 / 2.
    assert!(
        (single / (2.0 * 0.050 / 0.075) - 1.0).abs() < 0.05,
        "the tank's carrier power is {single} V²"
    );
    assert!((differential / single - 4.0).abs() < 1e-9);

    let cards = netlist
        .analyses
        .iter()
        .filter_map(|analysis| match analysis {
            AnalysisCommand::Pnoise(card) => Some(card),
            _ => None,
        });
    let mut measured = 0;
    for (card, expected) in cards.zip([single, differential, single]) {
        let noise = engine
            .run_pnoise_card_from_pss_with_abort(&netlist, card, &pss, &NoAbort)
            .expect("PNOISE completes");
        let PeriodicNoiseResult::Oscillator { output, result } = noise else {
            panic!("an autonomous carrier reports phase noise, got {noise:?}");
        };
        assert!(
            (result.output_carrier_power / expected - 1.0).abs() < 1e-9,
            "{output}: {} V² against {expected} V² read from the orbit",
            result.output_carrier_power
        );
        assert_eq!(result.output_noise.len(), result.frequencies.len());
        for (density, level) in result.output_noise.iter().zip(&result.phase_noise_dbc) {
            let ratio = density / 10.0_f64.powf(level / 10.0);
            assert!(
                (ratio / expected - 1.0).abs() < 1e-9,
                "{output}: S_out / L is {ratio} V², the carrier power is {expected} V²"
            );
        }
        measured += 1;
    }
    assert_eq!(measured, 3);
}

#[test]
fn oscillator_phase_noise_honors_quiet_resistors() {
    let deck = "\
* quiet tank resistor must not generate noise
l1 osc 0 1u
c1 osc 0 1u
r1 osc 0 1k noisy=0
b1 osc 0 i=-0.051*v(osc)+0.025*v(osc)*v(osc)*v(osc)
i1 0 osc pulse(0 1 10u 10n 10n 1u 1)
.end
";
    let netlist = Netlist::parse(deck).expect("deck parses");
    let config = PssConfig::autonomous()
        .with_period_guess(6.3e-6)
        .with_tstab_periods(30)
        .with_tolerance(1e-6)
        .with_max_iterations(60);

    let engine = Engine::default();
    let point = engine
        .run_pss_operating_point_with_abort(&netlist, config.clone(), &NoAbort)
        .expect("the oscillator orbit solves");
    let error = engine
        .run_pnoise_oscillator_from_pss_with_abort(
            &netlist,
            config,
            &[1.0e3],
            at("osc"),
            &point,
            &NoAbort,
        )
        .expect_err("a quiet resistor must be excluded from oscillator noise");
    assert!(
        error.to_string().contains("no modeled noise sources"),
        "unexpected error: {error}"
    );
}

#[test]
fn autonomous_sampled_pnoise_preserves_phase_diffusion() {
    use rspice_core::abort_signal::NoAbort;
    use rspice_core::engine::{
        PeriodicNoiseRequest, PeriodicNoiseSampling, PeriodicNoiseSidebands,
    };
    let netlist = Netlist::parse("Sampled LC oscillator\nl1 osc 0 1u\nc1 osc 0 1u\ngneg osc 0 osc 0 -0.051\nd1 osc 0 limiter\nd2 0 osc limiter\n.model limiter d(is=1p n=1)\ni1 0 osc pulse(0 1 10u 10n 10n 1u 1)\n.options rshunt=1k temp=127\n.pnoise lin 3 1e-16 1e-15 out=osc sampling=delay refout=osc periods=1 maxsideband=64 integratednoise=yes\n.end\n").unwrap();
    let engine = Engine::default().resolved_for_netlist(&netlist);
    let pss = engine
        .run_pss_operating_point_with_abort(
            &netlist,
            PssConfig::autonomous()
                .with_period_guess(6.3e-6)
                .with_tstab_periods(30)
                .with_harmonics(128)
                .with_tolerance(1e-6)
                .with_max_iterations(60),
            &NoAbort,
        )
        .unwrap();
    let offsets = [1e-16, 1e-15, 1.0, 10.0];
    let sampling = PeriodicNoiseSampling::Edge {
        edge: Default::default(),
    };
    let result = engine
        .run_pnoise_from_pss_request_with_abort(
            &netlist,
            &PeriodicNoiseRequest {
                offsets: &offsets,
                output_node: "osc",
                output_ref: None,
                input_source: None,
                max_sideband: 64,
                sidebands: PeriodicNoiseSidebands::default(),
                sampling: Some(&sampling),
            },
            &pss,
            &NoAbort,
        )
        .unwrap();
    let phase = engine
        .run_pnoise_oscillator_from_pss_with_abort(
            &netlist,
            pss.config().clone(),
            &offsets,
            at("osc"),
            &pss,
            &NoAbort,
        )
        .unwrap();
    let diffusion = phase.diffusion_constant;
    for (&offset, &density) in offsets.iter().zip(&result.output_noise) {
        let expected = 2.0 * diffusion / (std::f64::consts::TAU * offset).powi(2);
        assert!(
            (density / expected - 1.0).abs() < 0.05,
            "{offset} Hz: {density:e} vs {expected:e}"
        );
    }
    assert!((result.output_noise[0] / result.output_noise[1] - 100.0).abs() < 0.1);
    let rspice_core::netlist::AnalysisCommand::Pnoise(card) = &netlist.analyses[0] else {
        panic!()
    };
    let delay = engine
        .run_pnoise_card_from_pss_with_abort(&netlist, card, &pss, &NoAbort)
        .unwrap();
    let rspice_core::engine::PeriodicNoiseResult::Driven {
        result: delay_result,
        ..
    } = delay
    else {
        panic!("sampled autonomous noise must retain timing density")
    };
    assert!(delay_result.integrated_output_noise.unwrap() > 0.0);
    let expected_delay = 2.0 * diffusion * pss.analysis().result.period.powi(2);
    for density in delay_result.output_noise {
        assert!(
            (density / expected_delay - 1.0).abs() < 0.05,
            "close-in period jitter: {density:e} vs {expected_delay:e}"
        );
    }
}

#[test]
fn autonomous_sampled_pnoise_retains_timing_through_memoryless_line_ports() {
    use rspice_core::abort_signal::NoAbort;
    use rspice_core::engine::{
        PeriodicNoiseRequest, PeriodicNoiseSampling, PeriodicNoiseSidebands,
    };
    // A zero-length line has physical port-current unknowns but no delay
    // history. It is supported by shooting PSS. An ideal buffer and quiet
    // matched termination leave the tank's edge timing unchanged.
    let netlist = Netlist::parse(
        "Buffered oscillator timing\n\
        l1 osc 0 1u\nc1 osc 0 1u\nr1 osc 0 1k\n\
        gneg osc 0 osc 0 -0.051\nd1 osc 0 limiter\nd2 0 osc limiter\n\
        .model limiter d(is=1p n=1)\ni1 0 osc pulse(0 1 10u 10n 10n 1u 1)\n\
        ebuf drive 0 osc 0 1\nrs drive near 50 noisy=0\n\
        o1 near 0 far 0 line\n.model line ltra r=0.05 c=20p len=0\n\
        rl far 0 50 noisy=0\n\
        .options temp=127\n.end\n",
    )
    .unwrap();
    let engine = Engine::default().resolved_for_netlist(&netlist);
    let pss = engine
        .run_pss_operating_point_with_abort(
            &netlist,
            PssConfig::autonomous()
                .with_period_guess(6.3e-6)
                .with_tstab_periods(30)
                .with_harmonics(128)
                .with_tolerance(1e-6)
                .with_max_iterations(60),
            &NoAbort,
        )
        .unwrap();
    let offsets = [1e-16, 1.0, 100.0];
    let sampling = PeriodicNoiseSampling::Edge {
        edge: Default::default(),
    };
    let run = |node| {
        engine
            .run_pnoise_from_pss_request_with_abort(
                &netlist,
                &PeriodicNoiseRequest {
                    offsets: &offsets,
                    output_node: node,
                    output_ref: None,
                    input_source: None,
                    max_sideband: 24,
                    sidebands: PeriodicNoiseSidebands::default(),
                    sampling: Some(&sampling),
                },
                &pss,
                &NoAbort,
            )
            .unwrap()
    };
    let tank = run("osc");
    let delayed = run("far");
    for (expected, actual) in tank.output_noise.iter().zip(delayed.output_noise) {
        assert!(actual.is_finite() && actual > 0.0);
        assert!(
            (actual / expected - 1.0).abs() < 0.005,
            "matched line changed edge timing density: {actual:e} vs {expected:e}"
        );
    }
}

#[test]
fn autonomous_sampled_pnoise_behavioral_limiter_matches_independent_ppv() {
    use rspice_core::abort_signal::NoAbort;
    use rspice_core::engine::{
        PeriodicNoiseRequest, PeriodicNoiseSampling, PeriodicNoiseSidebands,
    };
    let netlist = Netlist::parse(
        "Behavioral LC oscillator\n\
        l1 osc 0 1u\nc1 osc 0 1u\nr1 osc 0 1k\n\
        b1 osc 0 i=-0.051*v(osc)+0.025*v(osc)*v(osc)*v(osc)\n\
        bkick 0 osc i=spice_pulse(0,1,10u,10n,10n,1u,1)\n.end\n",
    )
    .unwrap();
    let engine = Engine::default();
    let pss = engine
        .run_pss_operating_point_with_abort(
            &netlist,
            PssConfig::autonomous()
                .with_period_guess(6.3e-6)
                .with_tstab_periods(30)
                .with_harmonics(64)
                .with_tolerance(1e-6)
                .with_max_iterations(60),
            &NoAbort,
        )
        .unwrap();
    let offsets = [1e-16, 1e-15, 10.0];
    let sampling = PeriodicNoiseSampling::Edge {
        edge: Default::default(),
    };
    let sampled = engine
        .run_pnoise_from_pss_request_with_abort(
            &netlist,
            &PeriodicNoiseRequest {
                offsets: &offsets,
                output_node: "osc",
                output_ref: None,
                input_source: None,
                max_sideband: 24,
                sidebands: PeriodicNoiseSidebands::default(),
                sampling: Some(&sampling),
            },
            &pss,
            &NoAbort,
        )
        .unwrap();
    let phase = engine
        .run_pnoise_oscillator_from_pss_with_abort(
            &netlist,
            pss.config().clone(),
            &offsets,
            at("osc"),
            &pss,
            &NoAbort,
        )
        .unwrap();
    for (&offset, density) in offsets.iter().zip(sampled.output_noise) {
        let expected = 2.0 * phase.diffusion_constant / (std::f64::consts::TAU * offset).powi(2);
        assert!(
            (density / expected - 1.0).abs() < 0.05,
            "{offset}: {density:e} vs {expected:e}"
        );
    }
}
