//! A Gummel-Poon transistor's PTF excess phase in shooting `.PSS`, where it
//! is the second-order network `H(s) = 1/(1 + sT + (sT)^2/3)` with
//! `T = TF*PTF*pi/180`, and in what is computed from the orbit.

use num_complex::Complex64;
use rspice_core::abort_signal::NoAbort;
use rspice_core::analysis::pac::{PacConfig, PacSweepType};
use rspice_core::analysis::pss::PssConfig;
use rspice_core::engine::{Engine, PssAnalysisResult};
use rspice_core::netlist::Netlist;
use std::f64::consts::{PI, TAU};

fn deck(body: &str, reltol: f64) -> Netlist {
    Netlist::parse(&format!(
        "{body}.options reltol={reltol} vntol=1e-12 abstol=1e-15\n.end\n"
    ))
    .expect("deck parses")
}

fn orbit(netlist: &Netlist, f0: f64) -> PssAnalysisResult {
    Engine::default()
        .run_pss(
            netlist,
            PssConfig::new(f0)
                .with_harmonics(4)
                .with_points_per_period(256)
                .with_tstab_periods(2)
                .with_tolerance(1e-9),
        )
        .expect("shooting converges")
}

/// Harmonic `k` of a branch current, by the trapezoidal rule on the orbit's
/// own grid.
fn harmonic(pss: &PssAnalysisResult, branch: &str, k: usize) -> Complex64 {
    let result = &pss.result;
    let index = result
        .branch_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(branch))
        .unwrap_or_else(|| panic!("no branch {branch} in {:?}", result.branch_names));
    let sample = |i: usize| {
        result.branch_waveforms[index].values[i]
            * Complex64::from_polar(1.0, -TAU * k as f64 * result.time[i] / pss.period)
    };
    (1..result.time.len())
        .map(|i| (sample(i) + sample(i - 1)) * (result.time[i] - result.time[i - 1]) / pss.period)
        .sum()
}

/// Without an Early voltage or a junction capacitance at the collector the
/// base never sees the delayed current, so the forward transport current is
/// the same waveform with and without PTF, and the network alone stands
/// between it and the clamped collector lead. A swing of 40 mV drives it far
/// from a sine, and every harmonic must still be the undelayed one times H,
/// and the same with the other sign for the mirrored PNP.
///
/// With n points a period a second-order rule moves the frequency harmonic k
/// sees by at most (2 pi k/n)^2/3 of itself (Gear's; the trapezoidal rule by
/// a quarter of that), and ln H by at most twice that, because
/// |d ln H / d ln s| <= 2. Each solved current is within RELTOL of its size.
#[test]
fn pss_filters_every_harmonic_of_the_transport_current() {
    let (f0, reltol) = (1.0e8, 1e-3);
    let delay = 1e-9 * 90.0 * PI / 180.0;
    let run = |polarity: &str, sign: f64, ptf: &str| {
        let (base, swing, supply) = (0.7 * sign, 0.04 * sign, 3.0 * sign);
        orbit(
            &deck(
                &format!(
                    "clamped collector\nVB in 0 DC {base} SIN({base} {swing} {f0})\n\
                     RB in b 50\nVC c 0 {supply}\nQ1 c b 0 qm\n\
                     .model qm {polarity}(IS=1e-16 BF=100 TF=1n{ptf})\n"
                ),
                reltol,
            ),
            f0,
        )
    };
    let plain = run("NPN", 1.0, "");
    let solved = 2.0 * reltol * harmonic(&plain, "VC", 1).norm();
    for (polarity, sign) in [("NPN", 1.0), ("PNP", -1.0)] {
        let delayed = run(polarity, sign, " PTF=90");
        let points = plain.result.time.len().min(delayed.result.time.len()) - 1;
        for k in 0..=3 {
            let s = Complex64::new(0.0, TAU * f0 * k as f64 * delay);
            let expected = sign * harmonic(&plain, "VC", k) / (1.0 + s + s * s / 3.0);
            let actual = harmonic(&delayed, "VC", k);
            let stepped = 2.0 * (TAU * k as f64 / points as f64).powi(2) / 3.0;
            assert!(
                (actual - expected).norm() <= solved + stepped * expected.norm(),
                "{polarity} harmonic {k} of {points} points: {actual}, network {expected}"
            );
        }
    }
}

/// Periodic AC reads the orbit into a circuit that applies PTF as the exact
/// delay `.AC` applies, so on an orbit at rest it is `.AC`. The two states
/// the orbit carries have no counterpart there and must not stop it.
#[test]
fn periodic_ac_on_an_orbit_at_rest_is_ordinary_ac() {
    let body = |drive: &str, ac: &str| {
        deck(
            &format!(
                "stage at rest\nvcc vcc 0 5\nvlo b0 0 {drive}\nvrf in b0 dc 0 {ac}\n\
                 rb in b 200\nq1 out b 0 qm\nrl vcc out 2k\ncl out 0 1p\n\
                 .model qm npn(is=1e-16 bf=100 br=2 tf=1n ptf=40 cje=1p cjc=.5p rb=50 rc=5 re=2)\n"
            ),
            1e-9,
        )
    };
    let carrier = body("sin(0.78 0 1meg)", "");
    let engine = Engine::default();
    let point = engine
        .run_pss_operating_point_with_abort(
            &carrier,
            PssConfig::new(1.0e6)
                .with_harmonics(4)
                .with_points_per_period(64)
                .with_tolerance(1e-9),
            &NoAbort,
        )
        .expect("shooting converges");
    let offset = 3.0e5;
    let pac = engine
        .run_pac_from_pss_with_abort(
            &carrier,
            PacConfig::new()
                .with_fundamental(1.0e6)
                .with_sweep(offset, offset, 1)
                .with_sweep_type(PacSweepType::Linear)
                .with_sidebands(-2, 2)
                .with_input_source("vrf")
                .with_output_node("out")
                .with_tolerances(1e-10, 1e-15),
            &point,
            &NoAbort,
        )
        .expect("periodic AC takes the orbit")
        .result;
    let frequency = offset + 2.0e6;
    let ac = engine
        .run_ac(&body("0.78", "ac 1"), &[frequency])
        .expect("AC solves")
        .remove(0);
    let out = ac
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case("out"))
        .unwrap();
    let actual = pac.conversion_matrix.get(0, 2, 2).unwrap();
    // Both solve the same bias to RELTOL 1e-9; the transfer moves with the
    // collector current, which moves with Vbe/VT, forty times that.
    assert!(
        (actual - ac.voltages[out]).norm() <= 1e-7 * ac.voltages[out].norm(),
        "periodic AC {actual}, AC {}",
        ac.voltages[out]
    );
}
