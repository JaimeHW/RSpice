//! Dissipative lines must return the same equilibrium power as their real
//! driving-point impedance and the same port covariance as their admittance.

use rspice_core::engine::Engine;
use rspice_core::netlist::Netlist;
use rspice_core::{Complex64, NoAbort};

const K: f64 = 1.380649e-23;
const T: f64 = 300.15;
const FOUR_KT: f64 = 4.0 * K * T;

#[test]
fn periodic_line_mixer_folds_the_physical_sideband_frequencies() {
    let engine = Engine::default();
    for (params, r, l, g, c) in [
        ("R=50 G=0.02", 50.0, 0.0, 0.02, 0.0),
        ("R=50 C=1n", 50.0, 0.0, 0.0, 1e-9),
        ("R=5 L=1u C=1n", 5.0, 1e-6, 0.0, 1e-9),
    ] {
        let netlist = Netlist::parse(&format!(
            "line and ideal voltage mixer
Rs a 0 50
O1 a 0 out 0 line
.model line LTRA {params} LEN=1
Rl out 0 50
Vm mix 0 SIN(0 1 10meg)
B1 probe 0 V=V(out)*V(mix)
.end"
        ))
        .unwrap();
        let offsets = [1e4, 2e6];
        let equilibrium = |hz: f64| {
            let omega = std::f64::consts::TAU * hz;
            let z = Complex64::new(r, omega * l);
            let y = Complex64::new(g, omega * c);
            let gamma = (z * y).sqrt();
            let y0 = (y / z).sqrt();
            let diagonal = y0 / gamma.tanh() + 0.02;
            let cross = -y0 / gamma.sinh();
            // Both ports are terminated in 50 ohms, all components at T.
            FOUR_KT * (diagonal / (diagonal * diagonal - cross * cross)).re
        };
        for (node, bands) in [("out", 0), ("out", 2), ("probe", 2)] {
            let result = engine
                .run_pnoise(&netlist, 1e7, &offsets, node, None, None, bands)
                .unwrap();
            assert_eq!(
                result
                    .contributors
                    .iter()
                    .filter(|(name, _)| name.eq_ignore_ascii_case("O1"))
                    .count(),
                1
            );
            for (index, &offset) in offsets.iter().enumerate() {
                let expected = if node == "out" {
                    equilibrium(offset)
                } else {
                    0.25 * (equilibrium(offset - 1e7) + equilibrium(offset + 1e7))
                };
                let actual = result.output_noise[index];
                assert!(
                    (actual / expected - 1.0).abs() < 1e-8,
                    "{params}, {node}, {offset}, {bands} bands: {actual} vs {expected}"
                );
            }
        }
    }
}

#[test]
fn matched_rg_line_balances_thermal_noise_and_reports_one_contributor() {
    let engine = Engine::default();
    for dtemp in [0.0, 100.0] {
        let netlist = Netlist::parse(&format!(
            "matched RG line
V1 in 0 AC 1
Rs in a 50 DTEMP={dtemp}
O1 a 0 out 0 line
.model line LTRA R=50 G=0.02 LEN=1
Rl out 0 50
.end"
        ))
        .unwrap();
        let results = engine
            .run_noise_named_with_input_source_and_abort(
                &netlist,
                "out",
                None,
                "V1",
                &[1e3, 2e3],
                T,
                &NoAbort,
            )
            .unwrap();
        let attenuation_sq = (-2.0_f64).exp();
        let expected_line = FOUR_KT * 12.5 * (1.0 - attenuation_sq);
        let expected = FOUR_KT * 25.0 + 4.0 * K * dtemp * 12.5 * attenuation_sq;
        for result in results {
            let mut line = result
                .contributions
                .iter()
                .filter(|item| item.identity.device.eq_ignore_ascii_case("O1"));
            let value = line.next().unwrap().output_contribution;
            assert!(line.next().is_none());
            assert!((value / expected_line - 1.0).abs() < 1e-11);
            assert!((result.output_noise_density / expected - 1.0).abs() < 1e-11);
        }
    }
}

#[test]
fn shorted_line_ports_observe_the_full_hermitian_norton_covariance() {
    let engine = Engine::default();
    for (params, r, l, g, c) in [
        ("R=50 G=0.02", 50.0, 0.0, 0.02, 0.0),
        ("R=50 C=1n", 50.0, 0.0, 0.0, 1e-9),
        ("R=5 L=1u C=1n", 5.0, 1e-6, 0.0, 1e-9),
    ] {
        let netlist = Netlist::parse(&format!(
            "uniform line with both ports shorted
V1 a 0 0
V2 b 0 0
O1 a 0 b 0 line
.model line LTRA {params} LEN=1
.end"
        ))
        .unwrap();
        let results = engine
            .run_port_noise_correlation_with_abort(
                &netlist,
                &["V1".into(), "V2".into()],
                &[1e3, 1e6, 1e7],
                T,
                &NoAbort,
            )
            .unwrap();
        for result in results {
            let omega = std::f64::consts::TAU * result.frequency;
            let z = Complex64::new(r, omega * l);
            let y = Complex64::new(g, omega * c);
            let gamma = (z * y).sqrt();
            let y0 = (y / z).sqrt();
            let diagonal = FOUR_KT * (y0 / gamma.tanh()).re;
            let cross = FOUR_KT * (-y0 / gamma.sinh()).re;
            for (i, row) in result.current_correlation.iter().enumerate() {
                for (j, &value) in row.iter().enumerate() {
                    let expected = if i == j { diagonal } else { cross };
                    assert!(
                        (value - expected).norm() < 1e-9 * diagonal,
                        "{params}, {omega}, [{i}][{j}]: {value} vs {expected}"
                    );
                }
            }
        }
    }
}
