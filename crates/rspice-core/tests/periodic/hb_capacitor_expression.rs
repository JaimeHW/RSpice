//! Independent carrier and conversion-matrix oracles for variable capacitance.
use rspice_core::abort_signal::NoAbort;
use rspice_core::analysis::pac::{PacConfig, PacSweepType};
use rspice_core::config::ExpressionDialect;
use rspice_core::engine::{Engine, QpssConfig, SimulationConfig, SpiceDialect};
use rspice_core::netlist::{Netlist, NetlistParseOptions};
use rspice_core::{
    Complex64,
    analysis::{HbConfig, PssConfig},
};
use std::f64::consts::TAU;

fn parse(deck: &str) -> Netlist {
    Netlist::parse_with_options(
        deck,
        NetlistParseOptions {
            expression_dialect: ExpressionDialect::Xyce,
            ..Default::default()
        },
    )
    .unwrap()
}

fn engine() -> Engine {
    Engine::new(SimulationConfig::default().with_spice_dialect(SpiceDialect::Xyce))
}

fn deck(options: &str, ic: &str) -> Netlist {
    parse(&format!(
        "Variable capacitor\nVctrl ctrl 0 SIN(0.2 0.1 1k 0 0 90)\n\
        Bdrive 0 out I={{(0.5+0.2*sin(2*pi*1k*time))/1k+100n*(1+0.1*(0.5+0.2*sin(2*pi*1k*time))+0.2*(0.2+0.1*cos(2*pi*1k*time)))*2*pi*1k*0.2*cos(2*pi*1k*time)}}\n\
        R1 out 0 1k\nC1 out 0 C={{100n*(1+0.1*V(out)+0.2*V(ctrl))}} {ic}\n{options}\n.end\n"
    ))
}

fn pac() -> PacConfig {
    PacConfig::new()
        .with_fundamental(1e3)
        .with_sweep(130., 130., 1)
        .with_sweep_type(PacSweepType::Linear)
        .with_sidebands(-2, 2)
        .with_input_source("Vctrl")
        .with_output_node("out")
}

// Direct Fourier equations for δi = C(t)*δv' + C_v*v'(t)*δv
// + C_ctrl*v'(t)*δctrl. The derivative frequency belongs to the input column.
fn response(input: i32) -> Vec<Complex64> {
    sideband_response(input, 2)
}

// The same equations kept to sidebands ±`half`, read at -2..=2. Cut at ±2
// they drop the input's own injection into sideband ±3, which couples back
// into the window's last rows; a time-domain answer keeps every sideband.
fn sideband_response(input: i32, half: i32) -> Vec<Complex64> {
    let size = (2 * half + 1) as usize;
    let mut a = vec![vec![Complex64::ZERO; size + 1]; size];
    for k in -half..=half {
        for m in -half..=half {
            let c = match k - m {
                0 => Complex64::new(1.09e-7, 0.),
                1 => Complex64::new(1e-9, -1e-9),
                -1 => Complex64::new(1e-9, 1e-9),
                _ => Complex64::ZERO,
            };
            a[(k + half) as usize][(m + half) as usize] =
                Complex64::new(if k == m { 1e-3 } else { 0. }, 0.)
                    + Complex64::new(0., TAU * (130. + m as f64 * 1e3)) * c
                    + if (k - m).abs() == 1 {
                        Complex64::new(1e-8 * 0.1 * TAU * 1e3, 0.)
                    } else {
                        Complex64::ZERO
                    };
        }
        if (k - input).abs() == 1 {
            a[(k + half) as usize][size].re = -2e-8 * 0.1 * TAU * 1e3;
        }
    }
    for pivot in 0..size {
        let divisor = a[pivot][pivot];
        for value in a[pivot].iter_mut().skip(pivot) {
            *value /= divisor;
        }
        let pivot_row = a[pivot].clone();
        for (row, values) in a.iter_mut().enumerate().take(size) {
            if row == pivot {
                continue;
            }
            let factor = values[pivot];
            for (value, &entry) in values.iter_mut().zip(&pivot_row).skip(pivot) {
                *value -= factor * entry;
            }
        }
    }
    a[(half - 2) as usize..=(half + 2) as usize]
        .iter()
        .map(|row| row[size])
        .collect()
}

#[test]
fn expression_capacitor_hb_and_retained_pac_match_dynamic_law() {
    for (options, krylov, ic) in [
        ("", false, ""),
        (".options hbint tahb=1", true, ""),
        (".options hbint tahb=1", true, "IC=.5"),
    ] {
        let netlist = deck(options, ic);
        let mut config = HbConfig::new(1e3)
            .with_harmonics(4)
            .with_collocation_points(33);
        config.tolerance = 1e-9;
        config.abstol = 1e-13;
        config.use_krylov = krylov;
        let hb = engine().run_hb(&netlist, config).unwrap();
        let voltage = &hb
            .result
            .spectral_voltages
            .iter()
            .find(|v| v.node_name.eq_ignore_ascii_case("out"))
            .unwrap()
            .coefficients;
        assert!((voltage[0].re - 0.5).abs() < 1e-8);
        assert!((voltage[1] - Complex64::new(0., -0.2)).norm() < 1e-8);
        assert!(voltage[2..].iter().all(|value| value.norm() < 1e-8));
        assert!(
            hb.result
                .mna_branch_currents
                .iter()
                .all(|branch| !branch.device_name.contains("voltage_rate"))
        );
        let capacitor = &hb.result.reactive_spectra[0];
        if !ic.is_empty() {
            let branch = hb
                .result
                .mna_branch_currents
                .iter()
                .find(|row| row.device_name.eq_ignore_ascii_case("C1"))
                .unwrap();
            for (actual, expected) in branch
                .coefficients
                .iter()
                .zip(&capacitor.current_coefficients)
            {
                assert!((actual - expected).norm() < 1e-11);
            }
        }
        assert!((capacitor.current_coefficients[0].re - 2e-9 * 0.1 * TAU * 1e3).abs() < 1e-12);
        assert!((capacitor.current_coefficients[1].re - 1.09e-7 * 0.2 * TAU * 1e3).abs() < 1e-12);
        let result = engine()
            .run_pac_from_hb_with_abort(&netlist, pac(), &hb.operating_point, &NoAbort)
            .unwrap();
        for input in -2..=2 {
            for (row, expected) in response(input).into_iter().enumerate() {
                let actual = result
                    .result
                    .conversion_matrix
                    .get(0, row as i32 - 2, input)
                    .unwrap();
                assert!(
                    (actual - expected).norm() < 1e-8,
                    "{row} {input}: {actual} vs {expected}"
                );
            }
        }
    }
}

#[test]
fn expression_capacitor_retained_shooting_response_matches_dynamic_law() {
    let netlist = deck("", "IC=.5");
    let mut config = PssConfig::new(1e3)
        .with_points_per_period(256)
        .with_tstab_periods(0)
        .with_tolerance(1e-8);
    config.abstol = 1e-12;
    let point = engine()
        .run_pss_operating_point_with_abort(&netlist, config, &NoAbort)
        .unwrap();
    let result = engine()
        .run_pac_from_pss_with_abort(&netlist, pac(), &point, &NoAbort)
        .unwrap();
    for input in -2..=2 {
        for (row, expected) in response(input).into_iter().enumerate() {
            let actual = result
                .result
                .conversion_matrix
                .get(0, row as i32 - 2, input)
                .unwrap();
            assert!(
                (actual - expected).norm() < 3e-5,
                "{row} {input}: {actual} vs {expected}"
            );
        }
    }
}

/// Event shooting's periodic AC of a capacitance that reads the solution:
/// its step integrates `i = C(x)·dv/dt`, so the response holds
/// `v'(t)·dC/dx` on every input of `C` beside `C(t)·δv'`. An idle switch
/// beside the circuit puts it on event shooting; the capacitor's law is the
/// transient's in either dialect, and no Xyce switch is one event shooting
/// takes. The reference keeps sidebands to ±12. The bound is the trapezoid
/// rule's second-order error over the mesh's longest step, at the highest
/// sideband the response holds beyond the window and, for the orbit's rates
/// read across neighbouring points, at the fundamental, with the orbit's
/// own tolerance beside them.
#[test]
fn event_pac_carries_a_solution_controlled_capacitors_dynamic_law() {
    let netlist = deck(
        "S9 x 0 xc 0 idle\nRX x 0 1k\nVXC xc 0 DC 0\n.model idle sw vt=0.5 ron=1 roff=1meg",
        "IC=.5",
    );
    let engine = Engine::default();
    let config = PssConfig::new(1e3)
        .with_points_per_period(256)
        .with_tstab_periods(0);
    let tolerance = config.tolerance;
    let point = engine
        .run_pss_operating_point_with_abort(&netlist, config, &NoAbort)
        .unwrap();
    let mesh = &point.analysis().mesh;
    assert!(!mesh.is_empty(), "event shooting solves the orbit");
    let result = engine
        .run_pac_from_pss_with_abort(&netlist, pac(), &point, &NoAbort)
        .unwrap();
    let longest = mesh
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .fold(0.0, f64::max);
    let expected: Vec<Vec<Complex64>> =
        (-2..=2).map(|input| sideband_response(input, 12)).collect();
    let scale = expected
        .iter()
        .flatten()
        .map(|value| value.norm())
        .fold(0.0, f64::max);
    let highest = TAU * (130. + 3e3) * longest;
    let fundamental = TAU * 1e3 * longest;
    let bound = scale * (highest.powi(2) / 12.0 + fundamental.powi(2) / 6.0 + tolerance);
    for (input, column) in (-2..=2).zip(&expected) {
        for (row, &expected) in (-2..=2).zip(column) {
            let actual = result.result.conversion_matrix.get(0, row, input).unwrap();
            assert!(
                (actual - expected).norm() < bound,
                "output {row}, input {input}: {actual} vs {expected}, bound {bound:e}"
            );
        }
    }
}

#[test]
fn expression_capacitor_qpss_preserves_multitone_current() {
    let netlist = parse(
        "Two tone variable capacitor\nV1 out 0 SIN(0 0.2 1k)\nV2 ctrl 0 SIN(0 0.1 1414.213562373095 0 0 90)\nC1 out 0 C={100n*(1+0.3*V(ctrl))}\n.end\n",
    );
    let config = QpssConfig::new(vec![1e3, 1e3 * std::f64::consts::SQRT_2], vec![2, 2]);
    let point = engine().run_qpss(&netlist, config).unwrap();
    let grid = rspice_core::analysis::quasi_periodic::QuasiPeriodicGrid::new_with_abort(
        point.config().grid.clone(),
        &Default::default(),
        &NoAbort,
    )
    .unwrap();
    let row = point
        .branch_names()
        .iter()
        .position(|name| name.eq_ignore_ascii_case("V1"))
        .unwrap();
    for (tuple, expected) in [
        ([1, 0], -1e-7 * 0.1 * TAU * 1e3),
        ([1, 1], -1e-7 * 0.015 * 0.1 * TAU * 1e3),
        ([1, -1], -1e-7 * 0.015 * 0.1 * TAU * 1e3),
    ] {
        let actual =
            point.spectra()[point.node_names().len() + row][grid.index_of(&tuple).unwrap()];
        assert!(
            (actual - Complex64::new(expected, 0.)).norm() < 1e-10,
            "{tuple:?}: {actual} vs {expected}"
        );
    }
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn expression_capacitor_time_law_drives_downstream_integral() {
    let netlist = parse(
        "Timed capacitor with integral observer\n\
        Bdrive 0 input I={sin(2*pi*1k*time)/1k+100n*2*pi*1k*(cos(2*pi*1k*time)+0.2*cos(4*pi*1k*time))}\n\
        R1 input 0 1k\nC1 input 0 C={100n*(1+0.2*cos(2*pi*1k*time))}\n\
        Bobserve observed 0 V={2*pi*1k*SDT(V(input))}\nR2 observed 0 1k\n.options hbint tahb=0\n.end\n",
    );
    let hb = engine()
        .run_hb(
            &netlist,
            HbConfig::new(1e3)
                .with_harmonics(3)
                .with_collocation_points(33),
        )
        .unwrap();
    let observed = &hb
        .result
        .spectral_voltages
        .iter()
        .find(|row| row.node_name.eq_ignore_ascii_case("observed"))
        .unwrap()
        .coefficients;
    // The capacitor starts at the operating point of the drive, and what that
    // charge gives the resistor on its way out stays in the integral.
    let omega = TAU * 1e3;
    let (resistance, capacitance) = (1e3, 1.2e-7);
    let start = resistance * capacitance * omega;
    let mean = 1. + omega * resistance * capacitance * start;
    assert!((observed[0].re - mean).abs() < 1e-6, "{:?}", observed);
    assert!((observed[1] + 1.).norm() < 1e-6, "{:?}", observed);
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), test)]
fn prescribed_capacitance_hb_retains_current_at_constant_voltage() {
    for (terminals, sign) in [("out 0", 1.0), ("0 out", -1.0)] {
        for with_ic in [false, true] {
            let ic = if with_ic {
                format!(" IC={sign}")
            } else {
                String::new()
            };
            let netlist = parse(&format!(
                "Prescribed capacitor carrier\nBdrive 0 out I={{1m-100n*.2*2*pi*1k*sin(2*pi*1k*time)}}\nR1 out 0 1k\nC1 {terminals} C={{100n*(1+.2*cos(2*pi*1k*time))}}{ic}\n.options hbint tahb=0\n.end\n"
            ));
            let mut config = HbConfig::new(1e3)
                .with_harmonics(3)
                .with_collocation_points(33);
            config.tolerance = 1e-10;
            config.abstol = 1e-14;
            let hb = engine().run_hb(&netlist, config).unwrap();
            let voltage = &hb
                .result
                .spectral_voltages
                .iter()
                .find(|v| v.node_name.eq_ignore_ascii_case("out"))
                .unwrap()
                .coefficients;
            assert!((voltage[0] - 1.0).norm() < 1e-8);
            assert!(voltage[1..].iter().all(|v| v.norm() < 1e-8));
            let current = &hb.result.reactive_spectra[0].current_coefficients;
            for (harmonic, actual) in current.iter().enumerate() {
                let expected = if harmonic == 1 {
                    Complex64::new(0.0, sign * 20e-9 * TAU * 1e3)
                } else {
                    Complex64::ZERO
                };
                assert!(
                    (actual - expected).norm() < 1e-11,
                    "{terminals}/{with_ic}: {harmonic}, {actual} vs {expected}"
                );
            }
            if with_ic {
                let branch = &hb
                    .result
                    .mna_branch_currents
                    .iter()
                    .find(|b| b.device_name.eq_ignore_ascii_case("C1"))
                    .unwrap()
                    .coefficients;
                for (actual, expected) in branch.iter().zip(current) {
                    assert!((actual - expected).norm() < 1e-11);
                }
            }
        }
    }
}
