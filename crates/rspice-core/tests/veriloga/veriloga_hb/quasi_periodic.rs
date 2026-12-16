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
            (0, 0) => Complex64::new(0.25 + 0.25 * 0.625, 0.0),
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
