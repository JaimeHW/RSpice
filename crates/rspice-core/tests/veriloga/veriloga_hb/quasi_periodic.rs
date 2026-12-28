use super::{Complex64, Engine, Netlist, SimulationConfig, SimulationError, operator_deck};
use rspice_core::engine::{QpssConfig, QpssOperatingPoint};
use rspice_core::netlist::AnalysisCommand;
use rspice_core::{NoAbort, ResourceLimits};

fn two_tones(test: &str, expression: &str) -> Result<QpssOperatingPoint, SimulationError> {
    let (path, deck) = operator_deck(test, "SIN(0 1 1meg)", &format!("({expression})"));
    let deck = deck
        .replace("V1 in 0", "V2 mid 0 SIN(0 0.5 1.3meg)\nV1 in mid")
        .replace(".end\n", ".QPSS 1meg 1.3meg HARMS=3\n.end\n");
    let netlist = Netlist::parse(&deck).unwrap();
    let AnalysisCommand::Qpss(card) = &netlist.analyses[0] else {
        panic!("QPSS")
    };
    let config = QpssConfig::from_qpss_card(card).unwrap();
    let result =
        Engine::new(SimulationConfig::default()).run_qpss_with_abort(&netlist, config, &NoAbort);
    let _ = std::fs::remove_file(path);
    result
}

#[test]
fn runtime_filters_and_charges_follow_the_signed_two_tone_lattice() {
    use rspice_core::analysis::quasi_periodic::QuasiPeriodicGrid;
    let orbit = two_tones(
        "qp_spectrum",
        "0.25*V(in)*V(in) + ddt(1.0e-7*V(in)) + V(in)*ddt(1.0e-7*V(in))
         + 1.0e6*idt(V(in),2.5e-7)
         + laplace_nd(V(in),'{1.0},'{1.0,1.0e-7}) + absdelay(V(in),1.0e-7)",
    )
    .unwrap();
    let grid = QuasiPeriodicGrid::new_with_abort(
        orbit.resolved_grid_config().unwrap(),
        &ResourceLimits::default(),
        &NoAbort,
    )
    .unwrap();
    let out = orbit
        .node_names()
        .iter()
        .position(|n| n.eq_ignore_ascii_case("out"))
        .unwrap();

    // The integral of a sine that starts at zero has its amplitude for a mean.
    let rise = 1e6 / (std::f64::consts::TAU * 1e6) + 0.5e6 / (std::f64::consts::TAU * 1.3e6);
    // x = sin(t1) + 0.5 sin(t2).  Combine the exact signed coefficients
    // of x and x², using x dx/dt = 1/2 d(x²)/dt on the mixing lines.
    let mut active = 0;
    for (tuple, actual) in grid.indices().iter().zip(&orbit.spectra()[out]) {
        let (a, b) = (tuple[0], tuple[1]);
        let s = Complex64::new(
            0.0,
            std::f64::consts::TAU * (f64::from(a) * 1e6 + f64::from(b) * 1.3e6),
        );
        let expected = match (a.abs(), b.abs()) {
            (0, 0) => Complex64::new(0.25 + rise + 0.25 * 0.625, 0.0),
            (1, 0) | (0, 1) => {
                let x = Complex64::new(0., -0.5 * f64::from(a) - 0.25 * f64::from(b));
                x * (1e-7 * s + 1e6 / s + 1.0 / (1.0 + 1e-7 * s) + (-1e-7 * s).exp())
            }
            _ => {
                let square = match (a.abs(), b.abs()) {
                    (2, 0) => -0.25,
                    (0, 2) => -0.0625,
                    (1, 1) => -0.25 * f64::from(a * b),
                    _ => 0.0,
                };
                square * (0.25 + 0.5e-7 * s)
            }
        };
        active += usize::from(expected.norm() > 0.);
        assert!(
            (*actual - expected).norm() < 1e-7,
            "line {tuple:?}: {actual} vs {expected}"
        );
    }
    assert_eq!(active, 13);
}

/// The loop sets the mean of its integral, whatever the initial condition.
#[test]
fn a_loop_sets_the_mean_of_a_runtime_integral_under_two_tones() {
    use rspice_core::analysis::quasi_periodic::QuasiPeriodicGrid;
    let orbit = two_tones("qp_loop", "idt(1.0e6*(V(in)+0.5-V(out)),2.0)").unwrap();
    let grid = QuasiPeriodicGrid::new_with_abort(
        orbit.resolved_grid_config().unwrap(),
        &ResourceLimits::default(),
        &NoAbort,
    )
    .unwrap();
    let out = orbit
        .node_names()
        .iter()
        .position(|n| n.eq_ignore_ascii_case("out"))
        .unwrap();
    let answer = |amplitude: f64, frequency: f64| {
        let s = Complex64::new(0.0, std::f64::consts::TAU * frequency);
        1e6 / (s + 1e6) * Complex64::new(0.0, -amplitude / 2.0)
    };
    for (tuple, expected) in [
        ([0, 0], Complex64::new(0.5, 0.0)),
        ([1, 0], answer(1.0, 1e6)),
        ([0, 1], answer(0.5, 1.3e6)),
        ([1, 1], Complex64::ZERO),
    ] {
        let actual = orbit.spectra()[out][grid.index_of(&tuple).unwrap()];
        assert!(
            (actual - expected).norm() < 1e-9,
            "line {tuple:?}: {actual} vs {expected}"
        );
    }
}

#[test]
fn runtime_quasi_periodic_refuses_clock_reads_and_ramps() {
    for (test, expression, reason) in [
        ("qp_time", "sin(6.283185307179586e6*$abstime)", "$abstime"),
        ("qp_ramp", "1.0e6*idt(V(in)*V(in),0.0)", "mean"),
        ("qp_discrete", "transition(V(in),0,1n)", "transition"),
    ] {
        let error = two_tones(test, expression).unwrap_err().to_string();
        assert!(
            error.contains(reason) && error.to_lowercase().contains("xva"),
            "{error}"
        );
    }
}

#[test]
fn runtime_mixer_preserves_picofarad_charge_at_radio_frequencies() {
    use rspice_core::analysis::quasi_periodic::QuasiPeriodicGrid;
    let path = super::write_model(
        "qp_rf_mixer",
        "module rf_mixer(a,y); inout a,y; electrical a,y;
         analog I(y)<+(V(y)-V(a)*V(a))/1200 + ddt(2e-12*V(y));
         endmodule",
    );
    for (low, high) in [(100e6, 157e6), (373e3, 4637e6)] {
        for (first, second, reversed) in [(low, high, false), (high, low, true)] {
            let netlist = Netlist::parse(&format!(
                "* RF mixer\nV1 a mid SIN(0 1 {low})\nV2 mid 0 SIN(0 0.25 {high})\n\
                 X1 a y rf_mixer\n.va \"{path}\" rf_mixer\n.qpss {first} {second} harms=3\n.end\n"
            ))
            .unwrap();
            let AnalysisCommand::Qpss(card) = &netlist.analyses[0] else {
                panic!("QPSS")
            };
            let config = QpssConfig::from_qpss_card(card).unwrap();
            let orbit = Engine::new(SimulationConfig::default())
                .run_qpss_with_abort(&netlist, config, &NoAbort)
                .unwrap();
            let grid = QuasiPeriodicGrid::new_with_abort(
                orbit.resolved_grid_config().unwrap(),
                &ResourceLimits::default(),
                &NoAbort,
            )
            .unwrap();
            let out = orbit
                .node_names()
                .iter()
                .position(|name| name.eq_ignore_ascii_case("y"))
                .unwrap();
            // The square produces DC, the second harmonics, sum and difference.
            // The RC pole attenuates and shifts each line at its own frequency.
            for (tuple, actual) in grid.indices().iter().zip(&orbit.spectra()[out]) {
                let (a, b) = if reversed {
                    (tuple[1], tuple[0])
                } else {
                    (tuple[0], tuple[1])
                };
                let square = match (a.abs(), b.abs()) {
                    (0, 0) => 0.53125,
                    (2, 0) => -0.25,
                    (0, 2) => -0.015625,
                    (1, 1) => -0.125 * f64::from(a * b),
                    _ => 0.,
                };
                let frequency = f64::from(a) * low + f64::from(b) * high;
                let expected =
                    square / Complex64::new(1., std::f64::consts::TAU * frequency * 2.4e-9);
                assert!(
                    (*actual - expected).norm() < 1e-9,
                    "line {tuple:?}: {actual} vs {expected}"
                );
            }
        }
    }
    let _ = std::fs::remove_file(path);
}
