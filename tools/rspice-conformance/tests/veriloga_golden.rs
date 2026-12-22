//! The generated Verilog-A built-ins, judged by something other than themselves.
//!
//! These tests differentiate each device's physical current contributions
//! numerically, independently of the chain rule that produced its Jacobian.
//!
//! Entries where the numerical derivative has not itself converged are held to
//! their own error bar rather than to a fixed tolerance — junction exponentials
//! have derivatives large enough that no step size is free of both truncation
//! and round-off, and demanding better agreement than the difference achieved
//! would manufacture failures out of arithmetic. Entries the difference learned
//! nothing about are reported as coverage gaps instead, and a gap only counts
//! where the stamped entry is large enough for a solver to notice.
//!
//! The reactive block gets the same treatment through a different recovery: a
//! `ddt` is driven with a bare companion weight so the operator returns
//! `scale * q`, which makes the stored charge fall out of the difference between
//! two residuals and leaves it differentiable without touching the reactive
//! stamp. See [`GoldenHarness::charge_audit`].
//!
//! ## What the default card does not reach
//!
//! The matrix sweeps use the default cards. Some of those cards store no
//! charge (VBIC, for example, defaults cje to zero). A separate closed-form
//! check exercises current, charge, noise, AC and transient on a biased R2.
//!
//! Each known numerical limitation belongs to a specific bias, matrix cell
//! and cause. Both new and stale findings fail the sweep, including a change
//! of location that would leave the total count unchanged.

#![cfg(feature = "veriloga-builtins-base")]

use rspice_conformance::suites::veriloga::golden::{GoldenError, GoldenHarness, StampAudit};
use rspice_core::constants::GMIN;
use rspice_core::device::veriloga_builtins::{GeneratedSimulationParameters, builtins};

/// Bias points per model. One is equilibrium; the rest are drawn from the
/// model's own deterministic stream.
const PROBE_POINTS: usize = 4;

/// Relative agreement required of an entry the difference resolved tightly.
const JACOBIAN_TOLERANCE: f64 = 1.0e-5;

/// Relative agreement required of a reactive entry the difference resolved
/// tightly.
///
/// Looser than the conduction gate by two orders, and the looseness is in the
/// measurement rather than in the stamp: a charge is recovered by subtracting
/// two current vectors, so it starts having already lost the digits that
/// cancelled, and the difference then divides by a step.
const CAPACITANCE_TOLERANCE: f64 = 1.0e-3;

/// Charge, in coulombs, below which a device counts as storing none.
///
/// Well under the smallest junction capacitance any shipped model carries at a
/// volt, and well over what the recovery's own cancellation leaves behind.
const CHARGE_SIGNIFICANCE: f64 = 1.0e-24;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Block {
    Conductance,
    Charge,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Finding {
    /// The measured one-sided slopes stay distinct as the step shrinks.
    Kink,
    /// No adjacent pair on the difference ladder was finite.
    Unresolved,
    /// Finite samples disagreed beyond the usable uncertainty.
    Imprecise,
}

// Probe index, equation row, differentiation column and cause. Probe 0
// is equilibrium. The remaining points use the model's deterministic seed.
type Cell = (usize, u32, u32, Finding);

fn expected_cells(model: &str, block: Block) -> (&'static [Cell], &'static str) {
    use Block::Charge;
    use Finding::Kink;
    // Mextram 504 and 505 share this epilayer guard. The body and
    // thermal terminals shift b2, c1 and c2 between variants.
    const MEXTRAM_GUARD: &str = "epilayer charge slopes differ at Ic1c2 = 0";
    match (model, block) {
        ("bjt504tva" | "bjt505t_va", Charge) => (
            &[
                (0, 7, 8, Kink),
                (0, 7, 9, Kink),
                (0, 9, 8, Kink),
                (0, 9, 9, Kink),
            ],
            MEXTRAM_GUARD,
        ),
        ("bjt504va" | "bjt505_va" | "bjtd504tva" | "bjtd505t_va", Charge) => (
            &[
                (0, 6, 7, Kink),
                (0, 6, 8, Kink),
                (0, 8, 7, Kink),
                (0, 8, 8, Kink),
            ],
            MEXTRAM_GUARD,
        ),
        ("bjtd504va" | "bjtd505_va", Charge) => (
            &[
                (0, 5, 6, Kink),
                (0, 5, 7, Kink),
                (0, 7, 6, Kink),
                (0, 7, 7, Kink),
            ],
            MEXTRAM_GUARD,
        ),
        ("bsimsoi__18c250bc" | "bsimsoi_va", Charge) => (
            &[(0, 5, 8, Kink), (0, 9, 7, Kink), (0, 9, 8, Kink)],
            "different one-sided charge slopes at the source/drain reversal",
        ),
        _ => (&[], "no exception"),
    }
}

fn matches_cells(audited: usize, actual: &mut [Cell], expected: &[Cell]) -> bool {
    actual.sort_unstable();
    audited == PROBE_POINTS && actual == expected
}

#[test]
fn an_aborted_point_never_meets_the_gate() {
    assert!(matches_cells(PROBE_POINTS, &mut [], &[]));
    assert!(!matches_cells(PROBE_POINTS - 1, &mut [], &[]));
}

#[test]
fn an_equal_count_cannot_move_an_exception_to_another_bias_cell_or_cause() {
    let expected = [(0, 2, 3, Finding::Kink)];
    assert!(matches_cells(PROBE_POINTS, &mut [expected[0]], &expected));
    for changed in [
        (1, 2, 3, Finding::Kink),
        (0, 3, 3, Finding::Kink),
        (0, 2, 4, Finding::Kink),
        (0, 2, 3, Finding::Unresolved),
        (0, 2, 3, Finding::Imprecise),
    ] {
        assert!(!matches_cells(PROBE_POINTS, &mut [changed], &expected));
    }
    assert!(!matches_cells(PROBE_POINTS, &mut [], &expected));
}

/// A biased electrothermal resistor has a closed-form electrical and
/// thermal stamp. The R2 v1.0.2 card uses the 2004 Boltzmann constant.
#[cfg(feature = "veriloga-builtins")]
#[test]
fn biased_r2_tracks_joule_heat_thermal_charge_noise_and_the_heating_curve() {
    use rspice_core::{Engine, Netlist, constants::TEMP_REFERENCE};

    let mut resistor = GoldenHarness::new(
        "r2_et_cmc",
        &[
            ("r".into(), 1e3),
            ("gth0".into(), 1e-3),
            ("cth0".into(), 1e-9),
        ],
    )
    .unwrap();
    let check = |label: &str, actual: f64, expected: f64| {
        assert!(
            actual.is_finite() && (actual - expected).abs() <= expected.abs() * 1e-9 + 1e-30,
            "{label}: {actual:e} against {expected:e}"
        );
    };
    for bias in [0.5, -1.0] {
        let rise = 2.5;
        let point = [bias + 0.125, 0.125, rise];
        let current = resistor.device_currents(&point).unwrap();
        let stamp = resistor.evaluate(&point).unwrap();
        check("I(n1)", current[0], bias / 1e3);
        check("I(n2)", current[1], -bias / 1e3);
        check(
            "thermal residual",
            current[2],
            rise * 1e-3 - bias * bias / 1e3,
        );
        check("electrical conductance", stamp.jacobian[0], 1e-3);
        check("power slope", stamp.jacobian[6], -2.0 * bias / 1e3);
        check("thermal conductance", stamp.jacobian[8], 1e-3);
        check("thermal capacitance", stamp.capacitance[8], 1e-9);
        check(
            "stored heat",
            resistor.stored_charges(&point).unwrap()[2],
            rise * 1e-9,
        );
        let noise = stamp
            .noise
            .iter()
            .find(|n| n.active && n.mechanism == "WHITE_N1_N2_THERMAL")
            .unwrap();
        check(
            "thermal noise",
            noise.psd,
            4.0 * 1.38065050e-23 * (TEMP_REFERENCE + rise) / 1e3,
        );

        // The direct stamp above uses model parameters gth0 and cth0.
        // An X line only accepts instance parameters. Both decks use
        // the default 1e6 W/K, external 1 J/K and 1 microohm. This keeps
        // the 1 us pole and the same signed AC gain of 2 * bias at DC.
        let deck = Netlist::parse(&format!(
            "* R2 biased AC\nVin in 0 DC {bias} AC 1\n\
             XR in 0 dt r2_et_cmc r=1u\nCth dt 0 1\n.end\n"
        ))
        .unwrap();
        let frequencies = [1e3, 1e6 / std::f64::consts::TAU, 1e7];
        let ac = Engine::default().run_ac(&deck, &frequencies).unwrap();
        assert_eq!(ac.len(), frequencies.len());
        for (point, frequency) in ac.iter().zip(frequencies) {
            let row = point
                .node_names
                .iter()
                .position(|name| name.eq_ignore_ascii_case("dt"))
                .expect("thermal node");
            let x = std::f64::consts::TAU * frequency * 1e-6;
            let expected =
                num_complex::Complex64::new(2.0 * bias, 0.0) / num_complex::Complex64::new(1.0, x);
            let actual = point.voltages[row];
            assert!(
                (actual - expected).norm() <= 1e-8 * expected.norm(),
                "thermal AC at {bias} V and {frequency} Hz: {actual} vs {expected}"
            );
        }
    }

    // The 1 V step supplies 1 MW for a 1 K steady rise. Its 1 ps edge
    // is 1 ppm of the 1 us time constant.
    let deck = Netlist::parse(
        "* R2 self heating\nVin in 0 PULSE(0 1 10n 1p 1p 5u 10u)\n\
        XR in 0 dt r2_et_cmc r=1u\nCth dt 0 1\n.tran 1n 2u\n.end\n",
    )
    .unwrap();
    let run = Engine::default().run_tran(&deck, 2e-6, 1e-9).unwrap();
    let temperature = run.try_voltage_waveform_named("dt").unwrap();
    assert_eq!(run.time.len(), temperature.len());
    assert!(run.time.last().is_some_and(|t| *t >= 1.999e-6));
    for (&time, &actual) in run.time.iter().zip(temperature) {
        let expected = 1.0 - (-(time - 10e-9).max(0.) / 1e-6).exp();
        assert!(
            (actual - expected).abs() < 5e-4,
            "rise at {time:e} s: {actual:e} against {expected:e}"
        );
    }
}

// In a Windows debug build one generated HiSIM-HV stamp alone needs
// 5.4 MiB, beyond libtest's usual 2 MiB. Give the whole sweep the same
// stack reserve as nightly. No thread is created per model or sample.
fn catalog_sweep(check: fn()) {
    if cfg!(all(debug_assertions, not(target_family = "wasm"))) {
        std::thread::Builder::new()
            .stack_size(64 << 20)
            .spawn(check)
            .expect("start generated model sweep")
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    } else {
        check();
    }
}

#[test]
fn every_builtin_evaluates_finitely_at_its_probe_points() {
    catalog_sweep(check_finite_probes);
}

fn check_finite_probes() {
    let mut failures = Vec::new();

    for model_name in builtins::builtin_names() {
        let mut harness = match GoldenHarness::new(model_name, &[]) {
            Ok(harness) => harness,
            Err(error) => {
                failures.push(format!("{model_name}: setup: {error}"));
                continue;
            }
        };

        let points = match harness.settled_probe_points(PROBE_POINTS) {
            Ok(points) => points,
            Err(error) => {
                failures.push(format!("{model_name}: probe points: {error}"));
                continue;
            }
        };
        for (index, point) in points.into_iter().enumerate() {
            match harness.evaluate(&point) {
                Ok(record) => {
                    let non_finite = record
                        .jacobian
                        .iter()
                        .chain(record.rhs.iter())
                        .chain(record.capacitance.iter())
                        .any(|value| !value.is_finite());
                    if non_finite {
                        failures.push(format!("{model_name}: point {index}: stamp is not finite"));
                    }
                }
                Err(error) => failures.push(format!("{model_name}: point {index}: {error}")),
            }
        }
    }

    assert!(
        failures.is_empty(),
        "generated built-ins must evaluate finitely at their probe points:\n{}",
        failures.join("\n")
    );
}

/// Every entry a model writes lies inside the stamp pattern its descriptor
/// publishes: the DC stamp inside `resistive`, a transient stamp inside
/// `resistive` and `dynamic`, the small-signal reactive stamp inside
/// `reactive`, and every right-hand-side row inside `rhs_rows`. The private
/// node test reads the pattern as the whole truth about which equations can
/// reach a node, so an entry outside it would be an equation the test cannot
/// see.
/// PSP 102.5.0 leaves `mig` at zero in accumulation and divides by it, which
/// its release patch corrects (`models/veriloga/cmc/vacode_102.5.0.patch`).
/// PSPNQS102EVA's third probe point found it; this holds every PSP 102 build
/// to the fix, each with its gate nodes 1.4 V below its bulk nodes, beyond the
/// default `VFB` of -1 V.
#[test]
fn every_psp102_build_is_finite_in_accumulation() {
    let builds = builtins::builtin_names()
        .iter()
        .filter(|name| name.starts_with("PSP") && name.contains("102"));
    for &model_name in builds {
        let descriptor = builtins::descriptor(model_name).expect("a built-in has a descriptor");
        let mut harness = GoldenHarness::new(model_name, &[]).expect("the harness instantiates it");
        let names = descriptor
            .terminals
            .iter()
            .map(|terminal| terminal.name)
            .chain(descriptor.internal_node_names.iter().copied());
        let mut point = vec![0.0; harness.size()];
        for (unknown, name) in point.iter_mut().zip(names) {
            match name.as_bytes().first() {
                Some(b'G') => *unknown = -0.55,
                Some(b'B') => *unknown = 0.85,
                _ => {}
            }
        }
        let record = harness
            .evaluate(&point)
            .unwrap_or_else(|error| panic!("{model_name}: {error}"));
        let finite = record
            .jacobian
            .iter()
            .chain(record.rhs.iter())
            .chain(record.capacitance.iter())
            .all(|value| value.is_finite());
        assert!(finite, "{model_name} is not finite in accumulation");
    }
}

#[test]
fn every_builtin_writes_only_inside_its_stamp_pattern() {
    catalog_sweep(check_stamp_patterns);
}

fn check_stamp_patterns() {
    use std::collections::BTreeSet;
    let mut failures = Vec::new();
    let mut checked = 0usize;

    for model_name in builtins::builtin_names() {
        let Ok(mut harness) = GoldenHarness::new(model_name, &[]) else {
            continue;
        };
        let pattern = builtins::descriptor(model_name)
            .expect("a built-in has a descriptor")
            .stamp_pattern;
        let size = harness.size();
        let resistive: BTreeSet<_> = pattern.resistive.iter().copied().collect();
        let dynamic: BTreeSet<_> = pattern.dynamic.iter().copied().collect();
        let reactive: BTreeSet<_> = pattern.reactive.iter().copied().collect();
        let rhs_rows: BTreeSet<_> = pattern.rhs_rows.iter().copied().collect();
        let mut outside = |label: &str,
                           index: usize,
                           dense: &[f64],
                           allowed: &dyn Fn(usize, usize) -> bool| {
            for (at, value) in dense.iter().enumerate() {
                let (row, col) = (at / size, at % size);
                if *value != 0.0 && !allowed(row, col) {
                    failures.push(format!(
                        "{model_name}: point {index}: {label} writes ({row}, {col}) = {value:e} outside its pattern"
                    ));
                }
            }
        };
        let mut rhs_outside = Vec::new();
        let Ok(points) = harness.settled_probe_points(PROBE_POINTS) else {
            continue;
        };
        for (index, point) in points.into_iter().enumerate() {
            let Ok(record) = harness.evaluate(&point) else {
                continue;
            };
            checked += 1;
            outside("the DC stamp", index, &record.jacobian, &|row, col| {
                resistive.contains(&(row, col))
            });
            outside(
                "the reactive stamp",
                index,
                &record.capacitance,
                &|row, col| reactive.contains(&(row, col)),
            );
            let Ok((jacobian, rhs)) = harness.stamp_dynamic(&point, 1.0e3) else {
                continue;
            };
            outside("a transient stamp", index, &jacobian, &|row, col| {
                resistive.contains(&(row, col)) || dynamic.contains(&(row, col))
            });
            for (row, value) in record.rhs.iter().chain(&rhs).enumerate() {
                if *value != 0.0 && !rhs_rows.contains(&(row % size)) {
                    rhs_outside.push(format!(
                        "{model_name}: point {index}: right-hand side row {} outside its pattern",
                        row % size
                    ));
                }
            }
        }
        failures.extend(rhs_outside);
    }

    // Evaluation failures are the finiteness test's business; this one only
    // has to have looked at something.
    eprintln!(
        "{checked} bias points over {} built-ins",
        builtins::builtin_names().len()
    );
    assert!(checked > 0, "no built-in evaluated at any probe point");
    assert!(
        failures.is_empty(),
        "a generated built-in wrote outside its stamp pattern:\n{}",
        failures.join("\n")
    );
}

#[test]
fn stamped_jacobians_match_a_numerical_derivative_of_the_stamped_currents() {
    catalog_sweep(|| audit_matrix(Block::Conductance));
}

/// At this bias the 1 kS series branch in the drain row buries the
/// back-gate response when current is reconstructed from the assembled
/// Jacobian. The four-point catalog sweep stops just before this probe.
#[cfg(feature = "veriloga-builtins")]
#[test]
fn bsimimg_back_gate_slope_is_resolved_beside_the_series_conductance() {
    catalog_sweep(|| {
        let mut harness = GoldenHarness::new("bsimimg", &[]).unwrap();
        let points = harness.settled_probe_points(5).unwrap();
        let audit = harness.jacobian_audit(&points[4]).unwrap();
        let slope = audit
            .entries
            .iter()
            .find(|entry| (entry.row, entry.col) == (5, 3))
            .unwrap();
        assert!(slope.stamped > audit.significance_floor, "{slope:?}");
        assert!(slope.converged(), "{slope:?}");
        assert!(slope.relative_error <= JACOBIAN_TOLERANCE, "{slope:?}");

        // The source row itself carries about -561 A. Remove just the
        // external source resistor drop as an independent control. Its
        // constant contribution cannot change the back-gate derivative.
        let mut control = points[4].clone();
        control[2] = control[6];
        let mut current = |delta: f64| {
            control[3] = points[4][3] + delta;
            harness.device_currents(&control).unwrap()[6]
        };
        let h = 2.5e-4;
        let reference = (8.0 * (current(h) - current(-h)) - (current(2.0 * h) - current(-2.0 * h)))
            / (12.0 * h);
        check_control(&audit, 6, 3, reference, JACOBIAN_TOLERANCE);
    });
}

// Independent controls: ngspice 46 with OpenVAF Reloaded 12955fff at
// 27 °C. Differentiate the primal outputs in DC with a five-point stencil.
// Check a value on each side as well as the original probe. The external
// references constrain the stamp AND the independent RSpice measurements.
fn check_control(audit: &StampAudit, row: u32, col: u32, reference: f64, tolerance: f64) {
    let entry = audit
        .entries
        .iter()
        .find(|e| (e.row, e.col) == (row, col))
        .unwrap();
    assert!(entry.converged(), "{entry:?}");
    for slope in [entry.numeric, entry.stamped] {
        assert!(
            (slope - reference).abs() <= tolerance * reference.abs(),
            "{entry:?}, reference {reference:e}"
        );
    }
}

#[test]
fn hisim_sotb_conducts_at_equilibrium_without_a_dc_offset() {
    use rspice_core::{Engine, Netlist};

    #[cfg(not(feature = "veriloga-builtins-models"))]
    if !builtins::builtin_names().contains(&"hisimsotb_va") {
        eprintln!("skipping hisimsotb_va (requires rspice-core/veriloga-model-hisimsotb-va)");
        return;
    }
    catalog_sweep(|| {
        // The two one-sided limits of the unmodified vendor I-V curve
        // coincide. At equal potentials its guard assigns two constants,
        // so a literal derivative of the executed path would be zero.
        const GDS: f64 = 1.803_769_64e-7;
        let mut h = GoldenHarness::new("hisimsotb_va", &[]).unwrap();
        let mut x = vec![0.0; h.size()];
        assert!(h.device_currents(&x).unwrap().iter().all(|&i| i == 0.0));
        let audit = h.jacobian_audit(&x).unwrap();
        for col in [11, 12] {
            for step in [-1e-8, 1e-8] {
                x[col] = step;
                let currents = h.device_currents(&x).unwrap();
                for row in [11, 12] {
                    let target = if row == col { GDS } else { -GDS };
                    check_control(&audit, row as u32, col as u32, target, JACOBIAN_TOLERANCE);
                    let slope = currents[row] / step;
                    assert!(
                        (slope - target).abs() <= GDS * JACOBIAN_TOLERANCE,
                        "{slope:e}"
                    );
                }
                assert!((currents[11] + currents[12]).abs() <= 1e-25);
                x[col] = 0.0;
            }
        }

        // Away from the exact guard the vendor AC and DC values must
        // stay unchanged. Hold each ideal terminal short at zero drop.
        for (drain, current, gds) in [
            (-1e-4, -1.80704094e-11, 1.81031595e-7),
            (-1e-6, -1.80380232e-13, 1.80383499e-7),
            (-1e-8, -1.80376997e-15, 1.80377030e-7),
            (1e-8, 1.80376930e-15, 1.80376899e-7),
            (1e-6, 1.80373697e-13, 1.80370429e-7),
            (1e-4, 1.80050574e-11, 1.79724554e-7),
        ] {
            x[0] = drain;
            x[11] = drain;
            let measured = h.device_currents(&x).unwrap()[11];
            let jacobian = h.evaluate(&x).unwrap().jacobian;
            let slope = jacobian[11 * x.len() + 11];
            assert!(
                (measured / current - 1.0).abs() <= JACOBIAN_TOLERANCE,
                "{drain:e}: {measured:e}"
            );
            assert!(
                (slope / gds - 1.0).abs() <= JACOBIAN_TOLERANCE,
                "{drain:e}: {slope:e}"
            );
            let q = h.stored_charges(&x).unwrap();
            let scale = q.iter().map(|v| v.abs()).sum::<f64>();
            assert!(
                scale > CHARGE_SIGNIFICANCE && q.iter().sum::<f64>().abs() < 1e-10 * scale,
                "{q:?}"
            );
        }

        // Independent DC differences from the original HiSIM-SOTB 1.3.0
        // in OpenVAF Reloaded 12955fff / ngspice 46. At equal drain and
        // source potentials the terminal conductance is reciprocal.
        for (temp, gate, body, geometry, expected) in [
            (27, 0.0, 0.0, "", GDS),
            (27, -0.2, 0.0, "", 3.905_518_04e-10),
            (-40, 0.5, -0.2, "", 4.794_401_12e-5),
            (125, 0.5, 0.1, "", 9.375_372_69e-5),
            (27, 0.5, -0.2, "l=100n w=1u", 6.413_631_57e-4),
            (27, 0.5, -0.2, "l=500n w=10u nf=2", 1.282_726_31e-3),
        ] {
            for (d, s) in [("x", "0"), ("0", "x")] {
                let r = 1.0 / expected;
                let deck = Netlist::parse(&format!(
                    "* HiSIM-SOTB divider\n.options temp={temp}\nVg g 0 {gate}\nVb b 0 {body}\n\
                     Vin in 0 DC 0 AC 1\nR1 in x {r}\nX1 {d} g {s} b hisimsotb_va {geometry}\n.end\n"
                )).unwrap();
                let ac = Engine::default().run_ac(&deck, &[1.0]).unwrap();
                let index = ac[0]
                    .node_names
                    .iter()
                    .position(|name| name.eq_ignore_ascii_case("x"))
                    .unwrap();
                let admittance = (1.0 / ac[0].voltages[index] - 1.0) / r;
                assert!(
                    (admittance.re - expected).abs() <= expected * JACOBIAN_TOLERANCE,
                    "T={temp} Vg={gate} Vb={body} {geometry} D={d}: {admittance:e} vs {expected:e}"
                );
            }
        }
    });
}

#[test]
fn epfl_access_currents_are_resolved_inside_the_real_power_domain() {
    #[cfg(not(feature = "veriloga-builtins-models"))]
    if !builtins::builtin_names().contains(&"EPFL_HEMT_10a") {
        eprintln!("skipping EPFL_HEMT_10a (requires rspice-core/veriloga-model-epfl-hemt-10a)");
        return;
    }
    catalog_sweep(|| {
        // EPFL-HEMT 3.0.0: expose di and si as ports, clamp t to zero and
        // leave d and s open. The DC outputs for rows 4,5,6,12,13 are
        // -I(Vt), -I(Vdi), -I(Vsi), V(s), -V(d). Step = 4 µV on di/si.
        // At di = -28 µV or si = +28 µV, T8 = ids/Iaccsat is already
        // negative. pow(T8,gsar=1.2) at epfl_hemt.va:606 is outside its
        // real domain. The refusal should survive, the derivative at 0
        // should still be measured from both sides.
        let mut h = GoldenHarness::new("EPFL_HEMT_10a", &[]).unwrap();
        let mut x = vec![0.0; h.size()];
        for (col, sign) in [(5, -1.0), (6, 1.0)] {
            x[col] = sign * 28e-6;
            assert!(matches!(
                h.device_currents(&x),
                Err(GoldenError::NonFinite { .. })
            ));
            x[col] = 0.0;
        }
        for (vdi, thermal) in [
            (-2e-6, [-2.72557586e-5, 2.72559168e-5]),
            (0.0, [-3.04787257e-5, 3.04789083e-5]),
            (2e-6, [-3.37016919e-5, 3.37018994e-5]),
        ] {
            x[5] = vdi;
            let audit = h.jacobian_audit(&x).unwrap();
            // Electrical slopes vary by less than 2e-7 relatively across
            // these three biases. Thermal power changes appreciably.
            for (row, [di, si]) in [
                (4, thermal),
                (5, [0.453856560, -0.453861032]),
                (6, [-0.453856560, 0.453861032]),
                (12, [-0.418124750, 1.418128870]),
                (13, [-1.357198603, 0.357202123]),
            ] {
                check_control(&audit, row, 5, di, JACOBIAN_TOLERANCE);
                check_control(&audit, row, 6, si, JACOBIAN_TOLERANCE);
            }
        }
    });
}

#[test]
fn psp_nqs_accumulation_recovers_the_noise_capacitor_beside_the_shunt() {
    use rspice_core::{Engine, Netlist};

    #[cfg(not(feature = "veriloga-builtins-models"))]
    if !builtins::builtin_names().contains(&"PSPNQS102EVA") {
        eprintln!("skipping PSPNQS102EVA (requires rspice-core/veriloga-model-pspnqs102eva)");
        return;
    }
    catalog_sweep(|| {
        // PSP 102.5.0: probe CGeff * V(testnoi) directly as a separate
        // output before adding it to NOIC. Perturb D, S, testnoi, GP, BP
        // by 0.5 mV each, with GP and BP driven via their ideal shorts.
        let mut h = GoldenHarness::new("PSPNQS102EVA", &[]).unwrap();
        let x = h.settled_probe_points(3).unwrap().pop().unwrap();
        assert!(x.starts_with(&[
            0.4313543467431362,
            -0.11830543643250535,
            0.4130854033210739,
            0.4178455970530043,
            0.08181566437714916,
            0.4252495861106982,
            -0.5294679293620153,
            0.6686366094816896,
        ]));
        for (gp, refs) in [
            (
                -0.5394679293620153,
                [
                    2.46287093e-20,
                    5.15093733e-20,
                    8.07441031e-15,
                    -5.47160672e-17,
                    5.46399291e-17,
                ],
            ),
            (
                -0.5294679293620153,
                [
                    2.37663317e-20,
                    4.97057653e-20,
                    8.06783812e-15,
                    -5.28001765e-17,
                    5.27267045e-17,
                ],
            ),
            (
                -0.5194679293620152,
                [
                    2.28363653e-20,
                    4.77608009e-20,
                    8.06150932e-15,
                    -5.07341288e-17,
                    5.06635317e-17,
                ],
            ),
        ] {
            let mut y = x.clone();
            y[6] = gp;
            assert!(h.device_currents(&y).unwrap()[4].abs() > 1e47);
            let audit = h.charge_audit(&y).unwrap();
            for (col, expected) in [0, 2, 4, 6, 7].into_iter().zip(refs) {
                check_control(&audit, 4, col, expected, CAPACITANCE_TOLERANCE);
            }
            // For MULT=1 the added terminal charge is +q on GP and
            // -q/2 on both S and D (PSP102_module.include:2694–2695).
            let on = h.stored_charges(&y).unwrap();
            y[4] = 0.0;
            let off = h.stored_charges(&y).unwrap();
            let q = x[4] * refs[2];
            for (row, fraction) in [(4, 1.0), (6, 1.0), (0, -0.5), (2, -0.5)] {
                assert!((on[row] - off[row] - q * fraction).abs() <= q * 1e-6);
            }
        }

        // Independent terminal transfer with no internal probes driven.
        let deck = Netlist::parse(&format!(
            "* PSP gate in accumulation\nVD d 0 {}\nVS s 0 {}\nVB b 0 {}\n\
             VG input 0 DC {} AC 1\nRG input g 10meg\nX1 d g s b PSPNQS102EVA\n.end\n",
            x[0], x[2], x[7], x[6]
        ))
        .unwrap();
        let ac = Engine::default().run_ac(&deck, &[1e6]).unwrap();
        let row = ac[0]
            .node_names
            .iter()
            .position(|n| n.eq_ignore_ascii_case("g"))
            .unwrap();
        let expected = num_complex::Complex64::new(0.80249568124, -0.39811601680);
        assert!(
            (ac[0].voltages[row] - expected).norm() <= 1e-5,
            "{:?}",
            ac[0].voltages[row]
        );
    });
}

#[test]
fn stamped_reactive_blocks_match_a_numerical_derivative_of_the_stored_charge() {
    catalog_sweep(|| audit_matrix(Block::Charge));
}

fn audit_matrix(block: Block) {
    let tolerance = match block {
        Block::Conductance => JACOBIAN_TOLERANCE,
        Block::Charge => CAPACITANCE_TOLERANCE,
    };
    let mut failures = Vec::new();
    let mut reactive_models = 0usize;
    for &model in builtins::builtin_names() {
        let mut harness = match GoldenHarness::new(model, &[]) {
            Ok(harness) => harness,
            Err(error) => {
                failures.push(format!("{model}: setup: {error}"));
                continue;
            }
        };
        let points = match harness.settled_probe_points(PROBE_POINTS) {
            Ok(points) => points,
            Err(error) => {
                failures.push(format!("{model}: probe points: {error}"));
                continue;
            }
        };
        let (expected, reason) = expected_cells(model, block);
        let mut actual = Vec::new();
        let mut audited = 0usize;
        let mut worst = 0.0_f64;
        let mut entries = 0usize;
        let mut tight = 0usize;
        let mut gaps = 0usize;
        let mut strict = 0usize;
        let mut stamped_anything = false;
        let mut stored_charge = 0.0_f64;
        for (index, point) in points.into_iter().enumerate() {
            let audit = match block {
                Block::Conductance => harness.jacobian_audit(&point),
                Block::Charge => {
                    match harness.stored_charges(&point) {
                        Ok(charges) => {
                            stored_charge = charges
                                .iter()
                                .filter(|charge| charge.is_finite())
                                .fold(stored_charge, |worst, charge| worst.max(charge.abs()));
                        }
                        Err(error) => {
                            failures.push(format!(
                                "{model}: point {index}: charge recovery failed: {error}"
                            ));
                        }
                    }
                    harness.charge_audit(&point)
                }
            };
            let audit = match audit {
                Ok(audit) => audit,
                Err(error) => {
                    failures.push(format!("{model}: point {index}: audit failed: {error}"));
                    continue;
                }
            };
            audited += 1;
            entries += audit.entries.len();
            tight += audit.checked().count();
            worst = worst.max(audit.worst_relative_error());
            if block == Block::Charge {
                stamped_anything |= audit
                    .entries
                    .iter()
                    .any(|e| e.stamped.abs() > audit.significance_floor);
            }
            // Guard the actual terminal bias as well as its index. A change
            // of probe seed must not silently move an exception.
            if expected.iter().any(|cell| cell.0 == index)
                && (index != 0 || point.iter().any(|&v| v != 0.0))
            {
                failures.push(format!("{model}: changed bias at point {index}: {point:?}"));
            }
            for entry in audit.unverified_significant() {
                gaps += 1;
                let cause = if entry.discontinuous {
                    Finding::Kink
                } else if entry.numeric.is_nan() {
                    Finding::Unresolved
                } else {
                    Finding::Imprecise
                };
                actual.push((index, entry.row, entry.col, cause));
            }
            for entry in audit.failures(tolerance) {
                strict += 1;
                failures.push(format!(
                        "{model}: point {index}: d(row {})/d(col {}) stamped {:e}, numeric {:e}, relative error {:.3e} (tolerance {:.1e})",
                        entry.row, entry.col, entry.stamped, entry.numeric, entry.relative_error, entry.required_tolerance(tolerance)
                    ));
            }
        }
        if !matches_cells(audited, &mut actual, expected) {
            failures.push(format!(
                "{model}: {audited}/{PROBE_POINTS} points, observed {actual:?}, expected {expected:?} ({reason})"
            ));
        }
        let verified = if entries == 0 {
            100.0
        } else {
            tight as f64 * 100.0 / entries as f64
        };
        let summary = match block {
            Block::Conductance => format!("entries {entries:>6}"),
            Block::Charge => {
                // A build can select a single resistor. Check that each
                // model storing charge also stamps a reactive entry.
                if stamped_anything {
                    reactive_models += 1;
                } else if stored_charge > CHARGE_SIGNIFICANCE {
                    failures.push(format!(
                        "{model}: stores charge up to {stored_charge:.3e} C but stamps no reactive entry at all"
                    ));
                }
                format!(
                    "charge {stored_charge:.2e} reactive {}",
                    if stamped_anything { "yes" } else { " no" }
                )
            }
        };
        eprintln!(
            "{model:<24} {summary}  verified {verified:>5.1}%  gaps {gaps:>4}  strict {strict:>3}  worst {worst:.2e}"
        );
    }
    if block == Block::Charge {
        eprintln!("{reactive_models} built-ins stamp a reactive block");
    }
    assert!(
        failures.is_empty(),
        "{block:?} stamp audit failed:\n{}",
        failures.join("\n")
    );
}

/// A raised junction gmin, standing in for the solver's convergence assistance.
///
/// The engine does not read a single named endpoint — `junction_gmin` is passed
/// down as a parameter from whichever homotopy is running
/// (`engine/convergence/stamping.rs:107`), so there is no constant to borrow.
/// This is the magnitude the crate's own unit test for the plumbing uses
/// (`circuit/nonlinear.rs`, `generated_simparam_gmin_is_solver_controlled_...`),
/// and the exact value does not matter: what is under test is whether the device
/// sees a change at all.
const GMIN_RAISED: f64 = 1.0e-6;

/// Models whose stamp does not move when gmin does, at their probe biases.
///
/// Measured 2026-07-28 across all 42: twenty do not move and twenty-two do.
/// Eight of these twenty carry no `$simparam` read in their generated source at
/// all and are correctly inert — `EPFL_HEMT_10a`, `JUNCAP200`, `angelov`,
/// `angelov_gan`, `ekv_va`, `mosvar`, `r2_cmc`, `r2_et_cmc`. The rest do read
/// gmin, behind a guard their probe biases do not take.
///
/// `ekv3_rf` joined the corpus after that census (8be91f655) and is a ninth of
/// the first kind. The EKV3 302.00 source calls `$simparam` nowhere, so it
/// cannot see the solver's value; the `gmin` its parameter list carries is a
/// model parameter of its own and answers to the card, not to homotopy.
///
/// The seventeen models added since are inert for the same two reasons. PSP
/// 102.5.0 (`vacode_102.5.0`, all six builds), PSP 103.4.0
/// (`PSP103p4_vacode`, all three), Mextram 504.12.1 (`vacode_504.12.1`, all
/// four) and BSIM-CMG 107.0.0, 108.0.0 and 110.0.0 call `$simparam` nowhere;
/// PSP first reads it in 104.1.0 (`PSP104_module.include:331`). BSIM-CMG
/// 111.2.1 reads it (`bsimcmg_body.include:36`) only to add `V(e, si) * gmin`
/// under `if (BULKMOD != 0)` (`bsimcmg_body.include:2822`), and `BULKMOD`
/// defaults to 0 (`bsimcmg_parameters.include:87`).
///
/// Checked in both directions, and scoped to models this build contains.
const GMIN_INERT: &[&str] = &[
    "EPFL_HEMT_10a",
    "JUNCAP200",
    "PSP102BVA",
    "PSP102EVA",
    "PSP102VA",
    "PSP103TVA",
    "PSP103VA",
    "PSPNQS102BVA",
    "PSPNQS102EVA",
    "PSPNQS102VA",
    "PSPNQS103VA",
    "angelov",
    "angelov_gan",
    "asmhemt",
    "bjt504tva",
    "bjt504va",
    "bjtd504tva",
    "bjtd504va",
    "bsimcmg107",
    "bsimcmg108",
    "bsimcmg110",
    "bsimcmg111",
    "bsimcmg_va",
    "bsimsoi_va",
    "ekv3_rf",
    "ekv_va",
    "hisimhv_n4_va",
    "hisimhv_n5_va",
    "hisimhv_va",
    "hisimsoi_va__242bc21d",
    "hisimsoi_va__38074d06",
    "hisimsoi_va__5be18005",
    "hisimsotb_va",
    "mosvar",
    "r2_cmc",
    "r2_et_cmc",
    "r3_cmc",
    "vbic_4T_et_cf",
];

/// Gmin stepping has to reach the devices, and for the shipped corpus it did not.
///
/// A DC solve that will not converge raises the junction gmin and walks it back
/// down, and `circuit/nonlinear.rs:542` hands the current value to every
/// generated device through `GeneratedSimulationParameters::set_gmin`, which the
/// stamp then reads (`circuit/nonlinear.rs:1093`). Thirty of the forty-two
/// generated devices read `$simparam("gmin")`. The backend that produced the
/// shipped corpus folded that call to its literal fallback at generation time —
/// its emitted source contains no `simparam` at all for `diode_cmc`,
/// `bsimbulk` or `hicumL2va` — so the solver could raise gmin as far as it liked
/// and those devices behaved as though it were still zero. The homotopy was
/// running against models that could not feel it.
///
/// This pins the fix. It is a convergence property, so nothing in the numerical
/// gates would ever have caught it: a device that ignores gmin stamps a
/// perfectly correct Jacobian for the wrong gmin.
#[test]
fn gmin_stepping_reaches_the_devices_that_read_it() {
    catalog_sweep(check_gmin_stepping);
}

fn check_gmin_stepping() {
    let mut failures = Vec::new();
    let mut evaluated = Vec::new();
    let mut inert = Vec::new();

    for model_name in builtins::builtin_names() {
        let Ok(mut harness) = GoldenHarness::new(model_name, &[]) else {
            continue;
        };
        let Ok(points) = harness.settled_probe_points(PROBE_POINTS) else {
            continue;
        };
        evaluated.push(*model_name);

        let mut response = 0.0_f64;
        for point in points {
            let mut target = GeneratedSimulationParameters::new();
            target.set_gmin(GMIN);
            let mut start = GeneratedSimulationParameters::new();
            start.set_gmin(GMIN_RAISED);

            let (Ok((settled, _)), Ok((stepped, _))) = (
                harness.stamp_with(&point, target),
                harness.stamp_with(&point, start),
            ) else {
                continue;
            };
            let scale = settled
                .iter()
                .chain(stepped.iter())
                .filter(|value| value.is_finite())
                .fold(0.0_f64, |worst, value| worst.max(value.abs()));
            if scale == 0.0 {
                continue;
            }
            for (left, right) in settled.iter().zip(stepped.iter()) {
                if left.is_finite() && right.is_finite() {
                    response = response.max((left - right).abs() / scale);
                }
            }
        }

        // Exactly zero, not a tolerance. A device that never reads gmin
        // recomputes its whole stamp from inputs that did not change, so its
        // output is bit-identical and the difference is exactly `0.0`. Measured,
        // the corpus splits at fourteen orders of clear air: every responding
        // model moves by at least 2.5e-14 and every inert one by exactly nothing.
        // A threshold here would only be a way to get that wrong — the first
        // attempt used 1e-6 and reported DIODE_CMC, whose response is exactly
        // 1.00e-6, as inert.
        eprintln!("{model_name:<24} gmin response {response:.2e}");
        if response == 0.0 {
            inert.push(*model_name);
            if !GMIN_INERT.contains(model_name) {
                failures.push(format!(
                    "{model_name}: stamp does not move when gmin steps from \
                     {GMIN_RAISED:e} to {GMIN:e}, so the device cannot benefit \
                     from gmin stepping"
                ));
            }
        }
    }

    for model_name in GMIN_INERT {
        if !evaluated.contains(model_name) {
            continue;
        }
        if !inert.contains(model_name) {
            failures.push(format!(
                "{model_name}: listed in GMIN_INERT but now responds to gmin; \
                 remove the entry"
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "a device that reads $simparam(\"gmin\") must see the solver's value:\n{}",
        failures.join("\n")
    );
}

// The two slopes exist independently. Check both against the charge itself
// and check that equality selects exactly the branch the source specifies.
#[test]
fn kinked_charge_stamps_follow_the_active_branch_on_both_sides() {
    catalog_sweep(|| {
        for &model in builtins::builtin_names() {
            let (cells, _) = expected_cells(model, Block::Charge);
            if !cells.iter().any(|c| c.3 == Finding::Kink) {
                continue;
            }
            let mut h = GoldenHarness::new(model, &[]).unwrap();
            let n = h.size();
            let mut p = vec![0.0; n];
            let q0 = h.stored_charges(&p).unwrap();
            let c0 = h.evaluate(&p).unwrap().capacitance;
            let mextram = model.starts_with("bjt");
            for &(_, row, col, _) in cells.iter().filter(|c| c.3 == Finding::Kink) {
                let (r, j) = (row as usize, col as usize);
                let k = r * n + j;
                // Mextram evaluate.inc selects the Ic1c2 <= 0 arm at zero.
                // BSIM-SOI selects the vds >= 0 arm (di minus si).
                let active = if mextram {
                    let d = builtins::descriptor(model).unwrap();
                    match d.internal_node_names[j - d.terminals.len()] {
                        "c1" => -1.0,
                        "c2" => 1.0,
                        other => panic!("{model}: unexpected epilayer node {other}"),
                    }
                } else {
                    assert!(matches!(model, "bsimsoi_va" | "bsimsoi__18c250bc"));
                    match j {
                        7 => 1.0,
                        8 => -1.0,
                        _ => panic!("{model}: expected di or si"),
                    }
                };
                let label = format!("{model} [{r},{j}]");
                let guard =
                    1e-5 * 8.617_086_918_058_125e-5 * rspice_core::constants::TEMP_REFERENCE;
                for sign in [active, -active] {
                    // Shrink on one side only. The BSIM-SOI inverse-mode
                    // body slope can be zero, so scale by the equilibrium cell.
                    for step in [0.5 * guard, 0.25 * guard] {
                        let x = sign * step;
                        p[j] = x;
                        let measured = (h.stored_charges(&p).unwrap()[r] - q0[r]) / x;
                        let local = h.evaluate(&p).unwrap().capacitance[k];
                        let tol = CAPACITANCE_TOLERANCE * c0[k].abs();
                        assert!(
                            (measured - local).abs() <= tol,
                            "{label}: {x:e}: {measured:e} vs {local:e}"
                        );
                        assert_eq!(
                            (measured - c0[k]).abs() <= tol,
                            sign == active,
                            "{label}: wrong branch at {x:e}"
                        );
                    }
                    if mextram {
                        // Straddle the 1e-5 Vt guard without ever taking
                        // a difference across either switch.
                        for ratio in [0.875, 1.125] {
                            let x = sign * guard * ratio;
                            let dx = guard / 16.0;
                            p[j] = x;
                            let local = h.evaluate(&p).unwrap().capacitance[k];
                            p[j] = x + dx;
                            let plus = h.stored_charges(&p).unwrap()[r];
                            p[j] = x - dx;
                            let minus = h.stored_charges(&p).unwrap()[r];
                            let measured = (plus - minus) / (2.0 * dx);
                            assert!(
                                (measured - local).abs() <= CAPACITANCE_TOLERANCE * local.abs(),
                                "{label}: {x:e}: {measured:e} vs {local:e}"
                            );
                        }
                    }
                }
                p[j] = 0.0;
            }
        }
    });
}

#[test]
fn soi_reversal_conserves_charge_and_integrates_in_both_directions() {
    catalog_sweep(|| {
        for &model in builtins::builtin_names() {
            if !matches!(model, "bsimsoi_va" | "bsimsoi__18c250bc") {
                continue;
            }
            let mut h = GoldenHarness::new(model, &[]).unwrap();
            let n = h.size();
            // Both sources order the physical nodes d,g,s,e,p,b,t,di,si,
            // gi,gm,sb,db. Auxiliary equations are not charge terminals.
            let mut p = vec![0.0; n];
            for start in [-0.01, 0.01] {
                p[7] = start;
                let q0 = h.stored_charges(&p).unwrap();
                p[7] = -start;
                let q1 = h.stored_charges(&p).unwrap();
                p[7] = 0.0;
                p[8] = -start;
                let swapped = h.stored_charges(&p).unwrap();
                p[8] = 0.0;
                for (i, &j) in [2, 1, 0, 3, 4, 5, 6, 8, 7, 9, 10, 12, 11]
                    .iter()
                    .enumerate()
                {
                    assert!(
                        (q1[i] - swapped[j]).abs() < 1e-25,
                        "{model}: charge mapping {i} to {j}"
                    );
                }
                // A linear voltage ramp gives i = C * dV/dt. Integrate at
                // midpoint samples so no step evaluates the kink itself.
                let mut previous = f64::INFINITY;
                for steps in [8, 16, 32] {
                    let dx = -2.0 * start / steps as f64;
                    let mut integrated = [0.0; 13];
                    for k in 0..steps {
                        p[7] = start + (k as f64 + 0.5) * dx;
                        let c = h.evaluate(&p).unwrap().capacitance;
                        let mut sum = 0.0;
                        for (i, q) in integrated.iter_mut().enumerate() {
                            let slope = c[i * n + 7];
                            *q += slope * dx;
                            sum += slope;
                        }
                        assert!(sum.abs() < 1e-24, "{model}: net slope {sum:e}");
                    }
                    let mut worst = 0.0_f64;
                    for (i, &q) in integrated.iter().enumerate() {
                        let error = (q - (q1[i] - q0[i])).abs();
                        assert!(error < 1e-21, "{model}: row {i}, charge error {error:e}");
                        worst = worst.max(error);
                    }
                    assert!(
                        worst <= 0.4 * previous + 1e-27,
                        "{model}: no refinement {worst:e}"
                    );
                    previous = worst;
                    p[7] = 0.0;
                }
            }
        }
    });
}

// Evaluate the default reverse-mode epilayer independently via expm1/log1p.
// The control card sets TEPI=0 so subtracting it isolates Qepi at c2.
#[test]
fn mextram_reverse_epilayer_retains_the_charge_derivative_above_the_guard() {
    catalog_sweep(|| {
        let t = rspice_core::constants::TEMP_REFERENCE;
        let vt = 8.617_086_918_058_125e-5 * t;
        let ratio = t / 298.15;
        let udc = -3.0 * vt * ratio.ln() + 0.68 * ratio + 1.18 * (1.0 - ratio);
        let vdc = udc + vt * ((0.05 - udc) / vt).exp().ln_1p();
        let qepi0 = 4.0 * 41e-12 * vt / (150.0 * ratio);
        for &model in builtins::builtin_names() {
            if !model.starts_with("bjt") {
                continue;
            }
            let desc = builtins::descriptor(model).unwrap();
            let c1 = desc.terminals.len()
                + desc
                    .internal_node_names
                    .iter()
                    .position(|&name| name == "c1")
                    .unwrap();
            let c2 = c1 + 1;
            let mut h = GoldenHarness::new(model, &[]).unwrap();
            let mut control = GoldenHarness::new(model, &[("TEPI".into(), 0.0)]).unwrap();
            let mut p = vec![0.0; h.size()];
            for bias in [0.30, 0.42, 0.50] {
                p[c1 - 1] = bias;
                for factor in [1.125, 2.0, 4.0] {
                    let d = -1e-5 * vt * factor;
                    p[c1] = d;
                    let e1 = ((bias - d - vdc) / vt).exp();
                    let e0 = ((bias - vdc) / vt).exp();
                    let kw = (1.0 + 4.0 * e1).sqrt();
                    let k0 = (1.0 + 4.0 * e0).sqrt();
                    let pw = 2.0 * e1 / (kw + 1.0);
                    let p0 = 2.0 * e0 / (k0 + 1.0);
                    let dk = 4.0 * e1 * (d / vt).exp_m1() / (kw + k0);
                    let ec = vt * (dk - (dk / (kw + 1.0)).ln_1p());
                    let xi = ec / (ec + d);
                    let c = h.evaluate(&p).unwrap().capacitance;
                    let off = control.evaluate(&p).unwrap().capacitance;
                    // dEc/dVc1 = pW and dEc/dVc2 = -p0 on this branch.
                    for (col, dv, dec, dp) in [
                        (c1, 1.0, pw, -e1 / (vt * kw)),
                        (c2, -1.0, -p0, -e0 / (vt * k0)),
                    ] {
                        let dxi = (d * dec - ec * dv) / (ec + d).powi(2);
                        let expected = -0.5 * qepi0 * ((pw + p0 + 2.0) * dxi + xi * dp);
                        let k = c2 * h.size() + col;
                        let actual = c[k] - off[k];
                        assert!(
                            (actual - expected).abs() <= CAPACITANCE_TOLERANCE * expected.abs(),
                            "{model} b2={bias}, c1={d:e}, [{c2},{col}]: {actual:e} vs {expected:e}"
                        );
                    }
                }
            }
        }
    });
}

/// Resolve the default floating body's very small restoring current separately
/// from the large conductive stamp. A positive slope distinguishes weak
/// restoration from a free charge. This is a fixed-terminal control for the
/// periodic-analysis refusal, not a certificate for the coupled circuit.
#[cfg(feature = "veriloga-model-bsimsoi-va")]
#[test]
fn bsimsoi_floating_body_has_a_weak_restoring_current() {
    catalog_sweep(|| {
        let mut h = GoldenHarness::new("bsimsoi_va", &[]).unwrap();
        let n = h.size();
        // In the default four-terminal device p,b,sb,db move together.
        // Sum their residuals so the tying branches cancel.
        let body = [4, 5, 11, 12];
        let sum = |v: &[f64]| body.iter().map(|&r| v[r]).sum::<f64>();
        let mut p = vec![0.0; n];
        p[..13].copy_from_slice(&[
            1.0, 0.6, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.6, 0.6, 0.0, 0.0,
        ]);
        let bias = 0.035369205874;
        let step = 1e-5;
        let mut measure = |v| {
            for r in body {
                p[r] = v;
            }
            (
                sum(&h.device_currents(&p).unwrap()),
                sum(&h.stored_charges(&p).unwrap()),
            )
        };
        let (lo, q_lo) = measure(bias - step);
        let (hi, q_hi) = measure(bias + step);
        let (center, _) = measure(bias);
        assert!(lo < 0.0 && hi > 0.0 && center.abs() < 1e-26);
        let g = (hi - lo) / (2.0 * step);
        let c = (q_hi - q_lo) / (2.0 * step);
        let record = h.evaluate(&p).unwrap();
        let block = |m: &[f64]| body.iter().map(|&r| sum(&m[r * n..])).sum::<f64>();
        assert!((block(&record.jacobian) / g - 1.0).abs() < JACOBIAN_TOLERANCE);
        assert!((block(&record.capacitance) / c - 1.0).abs() < JACOBIAN_TOLERANCE);
        // At 1 MHz, 1 - exp(-T g/C) is only about four parts per billion.
        let contraction = -(-1e-6 * g / c).exp_m1();
        assert!((3.8e-9..3.9e-9).contains(&contraction), "{g} S, {c} F");
    });
}
