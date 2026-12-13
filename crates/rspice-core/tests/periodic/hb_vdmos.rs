//! Native VDMOS power devices in harmonic balance: the periodic response and
//! noise beside their stationary analyses, and the orbit beside a settled
//! transient.
use num_complex::Complex64;
use rspice_core::analysis::harmonic_balance::HbConfig;
use rspice_core::analysis::pac::{PacConfig, PacSweepType};
use rspice_core::engine::{Engine, SimulationConfig, SpiceDialect};
use rspice_core::{Netlist, NoAbort};
use std::f64::consts::TAU;

/// A power device with every element the periodic analyses stamp: series
/// drain, source and gate resistances, the Cgdmax/Cgdmin law, the body
/// diode behind RB with depletion and transit-time charge, and flicker noise.
const CARD: &str = ".model pwr VDMOS(Vto=2.5 Kp=30 Lambda=0.01 Rd=12m Rs=3m Rg=1 Cgs=1n \
                    Cgdmax=1n Cgdmin=50p A=0.5 Cjo=500p Is=1e-12 N=1.1 Rb=5m Tt=10n \
                    KF=1e-24 AF=1.2)";

fn engine(dialect: SpiceDialect) -> Engine {
    Engine::new(SimulationConfig {
        spice_dialect: dialect,
        ..Default::default()
    })
}

/// A common-source stage at 0.2 A, its gate swung by `amplitude` at 100 kHz.
fn stage(amplitude: f64) -> Netlist {
    Netlist::parse(&format!(
        "VDMOS stage\nVDD supply 0 15\nVIN in 0 DC 2.62 AC 1 SIN(2.62 {amplitude} 100k)\n\
         RGX in gate 50\nRD supply out 10\nM1 out gate 0 0 pwr\n{CARD}\n.end\n"
    ))
    .unwrap()
}

fn pac(offset: f64) -> PacConfig {
    PacConfig::new()
        .with_fundamental(1e5)
        .with_sweep(offset, offset, 1)
        .with_sweep_type(PacSweepType::Linear)
        .with_sidebands(0, 0)
        .with_input_source("vin")
        .with_output_node("out")
        .with_tolerances(1e-9, 1e-15)
}

/// With the gate at rest, every harmonic but the zeroth vanishes and the
/// periodic response is the stationary one.
#[test]
fn vdmos_periodic_response_matches_its_stationary_ac() {
    for dialect in [
        SpiceDialect::BestAvailable,
        SpiceDialect::Ngspice,
        SpiceDialect::Xyce,
    ] {
        let engine = engine(dialect);
        let deck = stage(0.0);
        for offset in [1.0e3, 3.7e4, 2.0e6] {
            let ac = engine.run_ac(&deck, &[offset]).unwrap();
            let out = ac[0]
                .node_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case("out"))
                .unwrap();
            let expected = ac[0].voltages[out];
            let response = engine
                .run_pac(&deck, pac(offset))
                .unwrap_or_else(|e| panic!("{dialect:?}: {e}"));
            let actual = response.result.conversion_matrix.get(0, 0, 0).unwrap();
            assert!(
                (actual - expected).norm() < 1e-10 + expected.norm() * 3e-6,
                "{dialect:?} {offset} Hz: {actual} vs {expected}"
            );
        }
    }
}

/// With the gate at rest, the periodic noise is the stationary noise,
/// mechanism by mechanism: the series resistances, the channel's thermal
/// and flicker noise and the body diode's.
#[test]
fn vdmos_periodic_noise_matches_its_stationary_noise() {
    let offsets = [1e2, 1e4, 1e6];
    for dialect in [SpiceDialect::BestAvailable, SpiceDialect::Ngspice] {
        let engine = engine(dialect);
        let deck = stage(0.0);
        let reference = engine
            .run_noise_named_with_input_source_and_abort(
                &deck, "out", None, "vin", &offsets, 300.15, &NoAbort,
            )
            .unwrap();
        let hb = engine
            .run_hb(
                &deck,
                HbConfig::new(1e5).with_harmonics(3).with_tolerance(1e-9),
            )
            .unwrap();
        let periodic = engine
            .run_pnoise_from_hb_with_abort(
                &deck,
                &offsets,
                "out",
                None,
                Some("vin"),
                0,
                &hb.operating_point,
                &NoAbort,
            )
            .unwrap();
        for (i, stationary) in reference.iter().enumerate() {
            assert!(
                (periodic.output_noise[i] / stationary.output_noise_density - 1.0).abs() < 3e-5,
                "{dialect:?} f={}: {} vs {}",
                offsets[i],
                periodic.output_noise[i],
                stationary.output_noise_density
            );
            let mut compared = 0;
            for contribution in &stationary.contributions {
                if !contribution.identity.device.eq_ignore_ascii_case("m1") {
                    continue;
                }
                let label = format!("m1:{}", contribution.identity.mechanism.as_ref().unwrap());
                let actual = periodic
                    .contributors
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case(&label))
                    .unwrap_or_else(|| panic!("{dialect:?}: no periodic {label}"))
                    .1[i];
                assert!(
                    (actual - contribution.output_contribution).abs()
                        < 1e-34 + 3e-5 * contribution.output_contribution,
                    "{dialect:?} {label} f={}: {actual} vs {}",
                    offsets[i],
                    contribution.output_contribution
                );
                compared += 1;
            }
            assert!(compared >= 6, "{dialect:?}: {compared} VDMOS mechanisms");
        }
    }
}

fn interpolate(time: &[f64], values: &[f64], at: f64) -> f64 {
    let hi = time.partition_point(|t| *t < at).clamp(1, time.len() - 1);
    let lo = hi - 1;
    values[lo] + (values[hi] - values[lo]) * (at - time[lo]) / (time[hi] - time[lo])
}

/// A gate swung by 50 mV about its bias: harmonic balance's orbit is the
/// settled transient's last period, and the four lead currents sum to
/// nothing.
#[test]
fn vdmos_hb_orbit_matches_the_settled_transient_and_its_leads_balance() {
    let engine = engine(SpiceDialect::BestAvailable);
    let deck = stage(0.05);
    let harmonics = 12;
    let hb = engine
        .run_hb(
            &deck,
            HbConfig::new(1e5)
                .with_harmonics(harmonics)
                .with_tolerance(1e-9),
        )
        .unwrap();
    // The gate settles through 51 Ω into 2 nF, in well under a period.
    let tran = engine.run_tran(&deck, 30e-6, 10e-6 / 1024.0).unwrap();
    for name in ["gate", "out"] {
        let reference = tran.try_voltage_waveform_named(name).unwrap();
        let spectrum = hb
            .result
            .spectral_voltages
            .iter()
            .find(|row| row.node_name.eq_ignore_ascii_case(name))
            .unwrap();
        for i in 0..64 {
            let time = i as f64 / 64.0 / 1e5;
            let actual: f64 = spectrum
                .coefficients
                .iter()
                .enumerate()
                .map(|(k, c)| (c * Complex64::from_polar(1.0, TAU * 1e5 * k as f64 * time)).re)
                .sum();
            let expected = interpolate(&tran.time, reference, 20e-6 + time);
            assert!(
                (actual - expected).abs() < 1e-3,
                "{name} t={time}: {actual} vs {expected}"
            );
        }
    }
    let current = |name: &str, k: usize| {
        hb.device_currents
            .iter()
            .find(|row| row.probe.eq_ignore_ascii_case(name))
            .unwrap_or_else(|| panic!("no {name}"))
            .coefficients[k]
    };
    let vin = hb
        .result
        .mna_branch_currents
        .iter()
        .find(|row| row.device_name.eq_ignore_ascii_case("vin"))
        .unwrap();
    for k in 0..=harmonics {
        let sum: Complex64 = ["@m1[id]", "@m1[ig]", "@m1[is]", "@m1[ib]"]
            .iter()
            .map(|name| current(name, k))
            .sum();
        assert!(sum.norm() < 1e-12, "harmonic {k}: leads sum to {sum}");
        assert!((current("@m1[ig]", k) + vin.coefficients[k]).norm() < 1e-11);
    }
}
