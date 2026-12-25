//! Periodic AC on a harmonic-balance steady state, held to what it must
//! reduce to: ordinary AC when nothing drives the steady state; the closed
//! form conversion of an ideal multiplier, a square-law transconductor and a
//! switch; its own sweep re-indexed relative to a harmonic or moved up one
//! sideband; and, as a check on the steady state rather than the solve, the
//! same mixer carried by shooting.

use num_complex::Complex64;
use rspice_core::ResourceLimits;
use rspice_core::abort_signal::NoAbort;
use rspice_core::analysis::ac::AcResult;
use rspice_core::analysis::harmonic_balance::HbConfig;
use rspice_core::analysis::pac::{PacConfig, PacResult, PacSweepType};
use rspice_core::analysis::pss::PssConfig;
use rspice_core::engine::{Engine, HbAnalysisResult, SimulationError};
use rspice_core::execution::DeckPlan;
use rspice_core::netlist::Netlist;
use std::f64::consts::PI;

const F0: f64 = 1.0e6;

/// Tight enough that neither operating point's own convergence shows: at the
/// default RELTOL of 1e-3 a diode's small-signal conductance moves by ~1e-4.
const TIGHT: &str = ".options reltol=1e-10 vntol=1e-12 abstol=1e-15\n";

fn deck(body: &str) -> Netlist {
    Netlist::parse(&format!("{body}{TIGHT}.end\n")).expect("deck parses")
}

fn steady_state(netlist: &Netlist, harmonics: usize) -> HbAnalysisResult {
    Engine::default()
        .run_hb(
            netlist,
            HbConfig::new(F0)
                .with_harmonics(harmonics)
                .with_tolerance(1e-10),
        )
        .expect("harmonic balance solves")
}

fn hbac(netlist: &Netlist, carrier: &HbAnalysisResult, config: PacConfig) -> PacResult {
    Engine::default()
        .run_pac_from_hb_with_abort(netlist, config, &carrier.operating_point, &NoAbort)
        .expect("periodic AC on the harmonic-balance steady state")
        .result
}

/// Periodic AC on the steady state, and the run-log lines that say which
/// sidebands it solved when it solved more than it reports.
fn hbac_logged(
    netlist: &Netlist,
    carrier: &HbAnalysisResult,
    config: PacConfig,
) -> (PacResult, Vec<String>) {
    let (result, lines) =
        crate::log_capture::lines_logged(log::LevelFilter::Info, || hbac(netlist, carrier, config));
    let solved = lines
        .into_iter()
        .filter(|line| line.starts_with("PAC solved"))
        .collect();
    (result, solved)
}

fn sweep(start: f64, stop: f64, points: usize, sidebands: i32, input: &str) -> PacConfig {
    PacConfig::new()
        .with_fundamental(F0)
        .with_sweep(start, stop, points)
        .with_sweep_type(PacSweepType::Linear)
        .with_sidebands(-sidebands, sidebands)
        .with_input_source(input)
        .with_output_node("out")
        .with_tolerances(1e-10, 1e-15)
}

fn voltage(point: &AcResult, node: &str) -> Complex64 {
    let index = point
        .node_names
        .iter()
        .position(|name| name.eq_ignore_ascii_case(node))
        .unwrap_or_else(|| panic!("missing node {node:?} in {:?}", point.node_names));
    point.voltages[index]
}

/// `.AC`'s transfer to `out` at a signed frequency. The circuit is real, so
/// its phasor at -f is the conjugate of its phasor at f.
fn ac_at(netlist: &Netlist, signed: f64) -> Complex64 {
    let point = Engine::default()
        .run_ac(netlist, &[signed.abs()])
        .expect("AC solves")
        .pop()
        .expect("one AC point");
    let value = voltage(&point, "out");
    if signed < 0.0 { value.conj() } else { value }
}

fn largest_transfer(result: &PacResult, index: usize) -> f64 {
    let sidebands = result.sideband_min..=result.sideband_max;
    sidebands
        .clone()
        .flat_map(|k| sidebands.clone().map(move |m| (k, m)))
        .map(|(k, m)| result.conversion_matrix.get(index, k, m).unwrap().norm())
        .fold(0.0, f64::max)
}

/// With its steady state at rest the circuit is time-invariant: an input at
/// sideband m answers only at sideband m, with `.AC`'s transfer at the signed
/// frequency `offset + m*f0`.
fn assert_at_rest_is_ordinary_ac(ac_netlist: &Netlist, result: &PacResult, tolerance: f64) {
    let sidebands = result.sideband_min..=result.sideband_max;
    for (index, &offset) in result.frequencies.iter().enumerate() {
        let scale = largest_transfer(result, index);
        for m in sidebands.clone() {
            let signed = f64::from(m).mul_add(F0, offset);
            let expected = ac_at(ac_netlist, signed);
            let actual = result.conversion_matrix.get(index, m, m).unwrap();
            let error = (actual - expected).norm() / expected.norm();
            assert!(
                error <= tolerance,
                "sideband {m} at {signed:e} Hz: periodic AC {actual}, AC {expected}, \
                 relative error {error:e}"
            );
            for k in sidebands.clone().filter(|&k| k != m) {
                let leak = result.conversion_matrix.get(index, k, m).unwrap().norm();
                assert!(
                    leak <= 1e-12 * scale,
                    "a steady state at rest converts sideband {m} into {k}: {leak:e}"
                );
            }
        }
    }
}

/// The deck at rest, and the same deck with `AC 1` on its input for `.AC`.
/// Harmonic balance drives a source that has an `AC` value and no waveform
/// at the fundamental, so the steady state is solved without one.
fn at_rest(template: &str) -> (Netlist, Netlist) {
    (
        deck(&template.replace("{ac}", "")),
        deck(&template.replace("{ac}", "ac 1")),
    )
}

#[test]
fn at_rest_a_linear_circuit_converts_nothing_and_each_sideband_is_ordinary_ac() {
    let (netlist, ac_netlist) = at_rest(
        "* RLC with a controlled stage, its steady state at rest\n\
         vlo lo 0 sin(0 0 1meg)\nrlo lo 0 1k\n\
         vin in 0 dc 0 {ac}\nr1 in a 1k\nl1 a b 100u\nc1 b 0 1n\n\
         e1 out 0 b 0 2\nrout out 0 10k\n",
    );
    let carrier = steady_state(&netlist, 8);
    let (result, solved) = hbac_logged(&netlist, &carrier, sweep(1.0e5, 9.0e5, 9, 2, "vin"));
    assert_at_rest_is_ordinary_ac(&ac_netlist, &result, 1e-9);
    assert!(
        solved.is_empty(),
        "nothing is pumped, so only the asked sidebands are solved: {solved:?}"
    );
}

#[test]
fn at_rest_a_biased_diode_and_mos_stage_convert_nothing_and_match_ordinary_ac() {
    for template in [
        "* forward-biased diode, its steady state at rest\n\
         vlo lo 0 sin(0.65 0 1meg)\nvrf in lo dc 0 {ac}\n\
         rs in a 100\nd1 a out dm\nrl out 0 1k\ncl out 0 1n\n\
         .model dm d(is=1e-14 cjo=2p rs=5)\n",
        "* common-source stage in saturation, its steady state at rest\n\
         vdd vdd 0 dc 3\nvlo g0 0 sin(1.2 0 1meg)\nvrf g g0 dc 0 {ac}\n\
         m1 out g 0 0 nm w=10u l=1u\nrd vdd out 5k\ncd out 0 2p\n\
         .model nm nmos level=1 vto=0.6 kp=100u lambda=0.02 cgso=2e-10 cgdo=2e-10 \
         cbd=0.5p cbs=0.5p\n",
    ] {
        let (netlist, ac_netlist) = at_rest(template);
        let carrier = steady_state(&netlist, 8);
        let result = hbac(&netlist, &carrier, sweep(1.0e5, 9.0e5, 9, 2, "vrf"));
        assert_at_rest_is_ordinary_ac(&ac_netlist, &result, 1e-6);
    }
}

/// A biased GP stage with a PTF excess phase. HB delays its forward transport
/// current exactly, by TF*PTF*pi/180; `.AC` rotates dIc/dVbe by the same
/// phase, as ngspice does. With a constant base charge (no VAF, VAR, IKF or
/// IKR) the forward current depends on Vbe alone and the two are one
/// transfer.
#[test]
fn at_rest_a_gp_stage_with_excess_phase_is_ordinary_ac() {
    let (netlist, ac_netlist) = at_rest(
        "* GP stage with excess phase, its steady state at rest\n\
         vcc vcc 0 dc 5\nvlo b0 0 sin(0.78 0 1meg)\nvrf in b0 dc 0 {ac}\n\
         rb in b 200\nq1 out b 0 qm\nrl vcc out 2k\ncl out 0 1p\n\
         .model qm npn(is=1e-16 bf=100 br=2 tf=1n ptf=40 cje=1p cjc=.5p rb=50 rc=5 re=2)\n",
    );
    let carrier = steady_state(&netlist, 8);
    let result = hbac(&netlist, &carrier, sweep(1.0e5, 9.0e5, 9, 2, "vrf"));
    assert_at_rest_is_ordinary_ac(&ac_netlist, &result, 1e-9);
}

/// With VAF the base charge moves with Vbc, so the forward current does too:
/// HB delays that Early-effect part of it with the rest, and `.AC`, which
/// rotates only dIc/dVbe, does not, which puts this stage's periodic AC
/// 8.8e-4 away from `.AC` at 2.9 MHz. Without PTF the two agree.
#[test]
fn at_rest_a_gp_stage_whose_base_charge_moves_departs_from_ac_by_its_excess_phase() {
    let template = "* GP stage with Early effect and high injection, at rest\n\
         vcc vcc 0 dc 5\nvlo b0 0 sin(0.78 0 1meg)\nvrf in b0 dc 0 {ac}\n\
         rb in b 200\nq1 out b 0 qm\nrl vcc out 2k\ncl out 0 1p\n\
         .model qm npn(is=1e-16 bf=100 br=2 vaf=20 ikf=2m tf=1n cje=1p cjc=.5p rb=50 rc=5 \
         re=2{ptf})\n";
    let undelayed = template.replace("{ptf}", "");
    let (netlist, ac_netlist) = at_rest(&undelayed);
    let carrier = steady_state(&netlist, 8);
    let result = hbac(&netlist, &carrier, sweep(1.0e5, 9.0e5, 9, 2, "vrf"));
    assert_at_rest_is_ordinary_ac(&ac_netlist, &result, 1e-9);

    let delayed = template.replace("{ptf}", " ptf=40");
    let (netlist, ac_netlist) = at_rest(&delayed);
    let carrier = steady_state(&netlist, 8);
    let result = hbac(&netlist, &carrier, sweep(1.0e5, 9.0e5, 9, 2, "vrf"));
    let mut departure: f64 = 0.0;
    for (index, &offset) in result.frequencies.iter().enumerate() {
        for m in -2..=2 {
            let signed = f64::from(m).mul_add(F0, offset);
            let expected = ac_at(&ac_netlist, signed);
            let actual = result.conversion_matrix.get(index, m, m).unwrap();
            departure = departure.max((actual - expected).norm() / expected.norm());
        }
    }
    assert!(
        (5e-4..=1.5e-3).contains(&departure),
        "periodic AC departs from .AC by {departure:e}"
    );
}

/// `V(out) = K*V(lo)*V(rf)` with `V(lo) = A*sin(w0*t)`: a small signal at the
/// input appears at sidebands +1 and -1 as `+/- K*A/(2j)` and nowhere else.
#[test]
fn an_ideal_multiplier_converts_into_exactly_the_first_two_sidebands() {
    let netlist = deck(
        "* ideal multiplier\nvlo lo 0 sin(0 0.5 1meg)\nvrf rf 0 dc 0.3\n\
         b1 out 0 v=2*v(lo)*v(rf)\nrl out 0 1k\n",
    );
    let carrier = steady_state(&netlist, 8);
    let result = hbac(&netlist, &carrier, sweep(1.0e4, 3.0e5, 4, 2, "vrf"));
    let upper = Complex64::new(2.0 * 0.5, 0.0) / Complex64::new(0.0, 2.0);
    for index in 0..result.frequencies.len() {
        for k in -2..=2 {
            let expected = match k {
                1 => upper,
                -1 => -upper,
                _ => Complex64::new(0.0, 0.0),
            };
            let actual = result.conversion_matrix.get(index, k, 0).unwrap();
            assert!(
                (actual - expected).norm() <= 1e-9 * upper.norm(),
                "sideband {k}: {actual}, closed form {expected}"
            );
        }
    }
}

/// Node and branch spectra always use the central drive. OUT adds a matrix
/// whose two axes are independently limited to the reported range.
#[test]
fn one_sided_spectra_keep_the_central_drive_without_publishing_an_extra_column() {
    for (input, drive) in [("vin", "vin rf 0 0"), ("iin", "iin 0 rf 0\nrin rf 0 1")] {
        let netlist = deck(&format!(
            "* one-sided ideal mixer\nvlo lo 0 sin(0 1 1meg)\n{drive}\n\
             b1 mix 0 v=v(lo)*v(rf)\nvsense mix out 0\nrl out 0 50\n"
        ));
        let carrier = steady_state(&netlist, 8);
        for k in [-1, 1] {
            let expected = Complex64::new(0.0, -0.5 * f64::from(k));
            for (low, high, output) in [(k, k, false), (k, k, true), (-1, 1, true)] {
                let mut config = sweep(1.0e4, 2.0e4, 2, 1, input).with_sidebands(low, high);
                config.pac_magnitude = 0.25;
                if output {
                    config = config.with_output_ref("rf");
                } else {
                    config.output_node = None;
                }
                let result = hbac(&netlist, &carrier, config);
                assert_eq!(result.pac_magnitude, 0.25);
                assert_eq!((result.sideband_min, result.sideband_max), (low, high));
                let out = result.node_names.iter().position(|n| n == "OUT").unwrap();
                let sense = result
                    .branch_names
                    .iter()
                    .position(|n| n == "VSENSE")
                    .unwrap();
                for point in 0..2 {
                    let data = result.get_sideband_data(point, k).unwrap();
                    assert!((data.node_voltages[out] - expected).norm() < 1e-9);
                    assert!((data.branch_currents[sense] * 50.0 - expected).norm() < 1e-9);
                    let matrix = &result.conversion_matrix;
                    if output {
                        assert_eq!(matrix.num_sidebands(), result.num_sidebands());
                        assert!((matrix.get(point, k, k).unwrap() + 1.0).norm() < 1e-9);
                    }
                    if low == high {
                        assert!(matrix.get(point, k, 0).is_err());
                    } else {
                        assert!((matrix.get(point, k, 0).unwrap() - expected).norm() < 1e-9);
                    }
                }
            }
        }
    }
}

#[test]
fn a_linear_one_sided_solve_spans_the_unreported_drive_even_with_zero_coupling() {
    let netlist = deck("* linear divider\nvin in 0 0\nr1 in out 50\nr2 out 0 50\n");
    let carrier = steady_state(&netlist, 4);
    for k in [-4, 4] {
        let config = sweep(1.0e4, 2.0e4, 2, 0, "vin").with_sidebands(k, k);
        let result = hbac(&netlist, &carrier, config);
        assert_eq!(result.num_sidebands(), 1);
        for point in 0..2 {
            let data = result.get_sideband_data(point, k).unwrap();
            assert!(data.node_voltages.iter().all(|v| v.norm() < 1e-12));
            assert!((result.conversion_matrix.get(point, k, k).unwrap() - 0.5).norm() < 1e-9);
        }
    }
    let error = Engine::default()
        .run_pac_from_hb_with_abort(
            &netlist,
            sweep(1.0e4, 2.0e4, 2, 0, "vin").with_sidebands(5, 5),
            &carrier.operating_point,
            &NoAbort,
        )
        .unwrap_err();
    assert!(error.to_string().contains("need 5 harmonics"), "{error}");
}

/// A level-1 MOS held in saturation is an exact square law, so its
/// transconductance `KP*(W/L)*(VB - VTO + A*sin(w0*t))` has a mean and a
/// first harmonic and nothing more: through a drain resistor R the gate's
/// small signal reaches sideband 0 as `-R*KP*(W/L)*(VB - VTO)` and sidebands
/// +1 and -1 as `-/+ R*KP*(W/L)*A/(2j)`. A pump that reaches one harmonic
/// widens the solve by one sideband on each side and no more.
#[test]
fn a_square_law_transconductor_converts_in_closed_form() {
    let netlist = deck(
        "* square-law transconductance mixer\nvdd vdd 0 dc 5\n\
         vlo g0 0 sin(1.5 0.3 1meg)\nvrf g g0 dc 0\n\
         m1 out g 0 0 nm w=10u l=1u\nrd vdd out 2k\n\
         .model nm nmos level=1 vto=0.7 kp=100u lambda=0\n",
    );
    let carrier = steady_state(&netlist, 8);
    let (result, solved) = hbac_logged(&netlist, &carrier, sweep(1.0e4, 3.0e5, 4, 2, "vrf"));
    assert_eq!(
        solved,
        [
            "PAC solved sidebands -3 to 3 to report -2 to 2, because the steady state's pumped \
             conductance and capacitance stay above RELTOL out to harmonic 1."
        ]
    );
    let beta = 100e-6 * 10.0;
    let resistance = 2.0e3;
    let direct = Complex64::new(-resistance * beta * (1.5 - 0.7), 0.0);
    let upper = Complex64::new(-resistance * beta * 0.3, 0.0) / Complex64::new(0.0, 2.0);
    for index in 0..result.frequencies.len() {
        for k in -2..=2 {
            let expected = match k {
                0 => direct,
                1 => upper,
                -1 => -upper,
                _ => Complex64::new(0.0, 0.0),
            };
            let actual = result.conversion_matrix.get(index, k, 0).unwrap();
            assert!(
                (actual - expected).norm() <= 1e-6 * direct.norm(),
                "sideband {k}: {actual}, closed form {expected}"
            );
        }
    }
}

/// A series switch toggled at 50% duty by its steady state passes
/// `A = Rload/(Rload + Ron)` half the time: `A/pi` reaches sidebands +1 and
/// -1, `A/2` stays at sideband 0. The reported sidebands are only 0 and +/-1;
/// how closely they reach the square wave's coefficients is set by how many
/// harmonics the steady state resolves: a switch's pumped conductance stays
/// above tolerance at every harmonic it holds, so the solve spans every
/// sideband those couple, and the run log says so.
#[test]
fn a_switched_conductance_converges_to_its_square_wave_as_the_steady_state_resolves_more() {
    let netlist = deck(
        "* series chopper\nvlo ctl 0 sin(0 1 1meg)\nvrf rfin 0 dc 0\n\
         s1 rfin out ctl 0 swmod\nrload out 0 1k\ncload out 0 1f\n\
         .model swmod sw vt=0 ron=1 roff=1e9 smooth=1m\n",
    );
    let errors = |harmonics: usize| {
        let carrier = steady_state(&netlist, harmonics);
        let (result, solved) = hbac_logged(&netlist, &carrier, sweep(1.0e4, 1.0e4, 1, 1, "vrf"));
        let half = harmonics / 2;
        assert_eq!(
            solved,
            [format!(
                "PAC solved sidebands -{half} to {half} to report -1 to 1, the most the steady \
                 state's {harmonics} harmonics allow; its pumped conductance and capacitance are \
                 still above RELTOL at harmonic {harmonics}."
            )]
        );
        let a = 1000.0 / 1001.0;
        let up = result.conversion_matrix.get(0, 1, 0).unwrap().norm();
        let down = result.conversion_matrix.get(0, -1, 0).unwrap().norm();
        let direct = result.conversion_matrix.get(0, 0, 0).unwrap().norm();
        (
            (up - a / PI).abs().max((down - a / PI).abs()) / (a / PI),
            (direct - a / 2.0).abs() / (a / 2.0),
        )
    };
    let (coarse_first, coarse_direct) = errors(6);
    let (first, direct) = errors(32);
    assert!(first < 0.01, "sidebands +/-1 within 1% of A/pi: {first:e}");
    assert!(direct < 0.08, "sideband 0 within 8% of A/2: {direct:e}");
    assert!(
        first < coarse_first / 3.0 && direct < coarse_direct / 2.0,
        "more harmonics converge: 6 gave {coarse_first:e}/{coarse_direct:e}, \
         32 gave {first:e}/{direct:e}"
    );
}

/// A diode driven gently around its knee: a mixer whose conversion spectrum
/// decays quickly, so the sideband window's edges do not reach the middle.
const SOFT_DIODE_MIXER: &str = "* diode mixer\nvlo lo 0 sin(0.6 0.1 1meg)\nvrf in lo dc 0\n\
     rs in a 100\nd1 a out dm\nrl out 0 1k\ncl out 0 100p\n.model dm d(is=1e-14 cjo=1p)\n";

/// Every published transfer, node spectra and conversion matrix, of two
/// results over the same sidebands.
fn assert_same_transfers(left: &PacResult, right: &PacResult, tolerance: f64) {
    assert_eq!(left.frequencies.len(), right.frequencies.len());
    for index in 0..left.frequencies.len() {
        let scale = largest_transfer(left, index);
        for k in left.sideband_min..=left.sideband_max {
            for m in left.sideband_min..=left.sideband_max {
                let a = left.conversion_matrix.get(index, k, m).unwrap();
                let b = right.conversion_matrix.get(index, k, m).unwrap();
                assert!(
                    (a - b).norm() <= tolerance * scale,
                    "point {index}, H[{k},{m}]: {a} against {b}"
                );
            }
            let a = left.get_sideband_data(index, k).unwrap();
            let b = right.get_sideband_data(index, k).unwrap();
            for (x, y) in a.node_voltages.iter().zip(&b.node_voltages) {
                assert!(
                    (x - y).norm() <= tolerance * scale,
                    "sideband {k}: {x} against {y}"
                );
            }
        }
    }
}

#[test]
fn a_relative_sweep_is_the_absolute_sweep_re_indexed_by_its_harmonic() {
    let netlist = deck(SOFT_DIODE_MIXER);
    let carrier = steady_state(&netlist, 16);
    for harmonic in [1_u32, 2] {
        let shift = f64::from(harmonic) * F0;
        let absolute = hbac(
            &netlist,
            &carrier,
            sweep(shift + 1.0e4, shift + 5.0e4, 5, 3, "vrf"),
        );
        let relative = hbac(
            &netlist,
            &carrier,
            sweep(1.0e4, 5.0e4, 5, 3, "vrf").with_relative_harmonic(harmonic),
        );
        assert_eq!(relative.relative_harmonic, Some(harmonic));
        assert_eq!(absolute.relative_harmonic, None);
        assert_eq!(
            relative.sweep_values(),
            [1.0e4, 2.0e4, 3.0e4, 4.0e4, 5.0e4],
            "a relative sweep keeps its authored axis"
        );
        for (a, r) in absolute.frequencies.iter().zip(&relative.frequencies) {
            assert!(
                (a - r).abs() <= 1e-12 * shift,
                "input frequency {r} against {a}"
            );
        }
        assert_same_transfers(&absolute, &relative, 1e-12);
    }
}

/// The steady state is periodic, so an input one sideband higher is the same
/// input at an offset one fundamental higher: `H[k+1, 1](offset)` is
/// `H[k, 0](offset + f0)`. Only the window's far edges differ between the two
/// solves, so the middle sidebands agree.
#[test]
fn moving_the_input_up_one_sideband_moves_every_response_up_one_sideband() {
    let netlist = deck(SOFT_DIODE_MIXER);
    let carrier = steady_state(&netlist, 32);
    let offsets = [1.0e4, 2.0e5];
    let low = hbac(
        &netlist,
        &carrier,
        sweep(offsets[0], offsets[1], 2, 3, "vrf"),
    );
    let high = hbac(
        &netlist,
        &carrier,
        sweep(offsets[0] + F0, offsets[1] + F0, 2, 3, "vrf"),
    );
    for (index, offset) in offsets.iter().enumerate() {
        let scale = largest_transfer(&high, index);
        for k in -2..=2 {
            let shifted = low.conversion_matrix.get(index, k + 1, 1).unwrap();
            let direct = high.conversion_matrix.get(index, k, 0).unwrap();
            assert!(
                (shifted - direct).norm() <= 1e-6 * scale,
                "offset {offset:e}, sideband {k}: H[{},1] {shifted} against H[{k},0] {direct}",
                k + 1
            );
        }
    }
}

/// Labelled for what it checks. A shooting steady state is projected onto the
/// same spectral basis and solved by the same conversion solve, so agreement
/// here says the two steady states agree, not that the solve is right; the
/// at-rest and closed-form cases check the solve. Each asks for sidebands -3
/// to 3 at the default tolerances, under which shooting's transient runs, and
/// each carrier solves the sidebands its own pump reaches; 128 harmonics hold
/// every one the diode's does.
#[test]
fn steady_state_comparison_shooting_and_harmonic_balance_carry_a_mixer_alike() {
    for body in [
        "* diode mixer\nvlo lo 0 sin(0 0.8 1meg)\nvrf in lo dc 0\n\
         d1 in out dm\nrl out 0 1k\ncl out 0 100p\n.model dm d(is=1e-14 cjo=1p)\n",
        "* MOS switching mixer\nvlo lo 0 sin(0.6 0.6 1meg)\nvrf rf 0 dc 0\n\
         rs rf s 50\nm1 out lo s 0 nm w=10u l=1u\nrl out 0 1k\ncl out 0 10p\n\
         .model nm nmos level=1 vto=0.5 kp=100u lambda=0.02 cgso=1e-10 cgdo=1e-10\n",
    ] {
        let netlist = Netlist::parse(&format!("{body}.end\n")).expect("deck parses");
        let defaults = PacConfig::new();
        let config = sweep(0.13 * F0, 0.37 * F0, 2, 3, "vrf")
            .with_tolerances(defaults.reltol, defaults.abstol);
        let balanced = hbac(&netlist, &steady_state(&netlist, 128), config.clone());
        let engine = Engine::default();
        let shooting = engine
            .run_pss_operating_point_with_abort(
                &netlist,
                PssConfig::new(F0)
                    .with_points_per_period(512)
                    .with_tolerance(1e-9),
                &NoAbort,
            )
            .expect("shooting solves");
        let shot = engine
            .run_pac_from_pss_with_abort(&netlist, config, &shooting, &NoAbort)
            .expect("periodic AC on the shooting steady state")
            .result;
        let title = body.lines().next().unwrap_or_default();
        for index in 0..2 {
            let scale = (-3..=3)
                .map(|k| balanced.conversion_matrix.get(index, k, 0).unwrap().norm())
                .fold(0.0, f64::max);
            for k in -3..=3 {
                let a = shot.conversion_matrix.get(index, k, 0).unwrap();
                let b = balanced.conversion_matrix.get(index, k, 0).unwrap();
                assert!(
                    (a - b).norm() <= 1e-4 * scale,
                    "{title}, point {index}, sideband {k}: shooting {a}, harmonic balance {b}"
                );
            }
        }
    }
}

#[test]
fn sidebands_beyond_the_steady_states_harmonics_are_refused_with_what_to_change() {
    let netlist = deck(SOFT_DIODE_MIXER);
    let carrier = steady_state(&netlist, 8);
    let error = Engine::default()
        .run_pac_from_hb_with_abort(
            &netlist,
            sweep(1.0e4, 1.0e4, 1, 5, "vrf"),
            &carrier.operating_point,
            &NoAbort,
        )
        .expect_err("sidebands -5 to 5 need 10 harmonics");
    let SimulationError::Circuit(message) = error else {
        panic!("a circuit refusal, got {error:?}");
    };
    assert_eq!(
        message,
        "PAC reports sidebands -5 to 5, which need 10 harmonics of the harmonic-balance \
         steady state it linearizes around, but that steady state keeps 8. Give the \
         harmonic-balance analysis 10 harmonics, or keep the sidebands within -4 to 4."
    );
}

#[test]
fn a_pac_that_names_harmonic_balance_with_none_above_it_is_refused() {
    let netlist = Netlist::parse(
        "* no harmonic balance\nvrf in 0 dc 0\nr1 in out 1k\n\
         .pss fund=1meg\n.pac lin 2 1k 2k input=vrf out=v(out) from=hb\n.end\n",
    )
    .expect("deck parses");
    let error = DeckPlan::from_netlist(&netlist, &ResourceLimits::default())
        .expect_err("FROM=HB needs a .HB above it");
    assert_eq!(
        error.to_string(),
        ".PAC requires a preceding .HB in the same deck"
    );
}
