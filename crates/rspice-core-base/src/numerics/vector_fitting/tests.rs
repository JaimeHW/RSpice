//! The fit against networks whose response is known in closed form.

use super::*;
use crate::abort_signal::{ImmediateAbort, NoAbort};

fn c(re: f64, im: f64) -> Complex64 {
    Complex64::new(re, im)
}

/// A lumped part between two nodes (0 is ground).
#[derive(Debug, Clone, Copy)]
enum Part {
    R(usize, usize, f64),
    L(usize, usize, f64),
    C(usize, usize, f64),
    /// A current `gm·v(control)` from the first output node to the second.
    Gm {
        control: (usize, usize),
        output: (usize, usize),
        gm: f64,
    },
}

/// Solve the complex square system `a·x = b` (both by rows).
#[allow(clippy::needless_range_loop)] // Elimination reads two rows at once.
fn solve(mut a: Vec<Vec<Complex64>>, mut b: Vec<Vec<Complex64>>) -> Vec<Vec<Complex64>> {
    let n = a.len();
    for k in 0..n {
        let pivot = (k..n)
            .max_by(|&i, &j| a[i][k].norm().total_cmp(&a[j][k].norm()))
            .unwrap();
        a.swap(k, pivot);
        b.swap(k, pivot);
        for i in k + 1..n {
            let factor = a[i][k] / a[k][k];
            for j in k..n {
                let v = a[k][j];
                a[i][j] -= factor * v;
            }
            for j in 0..b[i].len() {
                let v = b[k][j];
                b[i][j] -= factor * v;
            }
        }
    }
    for k in (0..n).rev() {
        for j in 0..b[k].len() {
            let mut sum = b[k][j];
            for i in k + 1..n {
                sum -= a[k][i] * b[i][j];
            }
            b[k][j] = sum / a[k][k];
        }
    }
    b
}

/// The scattering matrix (by rows) of a lumped network with `nodes` nodes
/// besides ground, seen at `ports` (each a node against ground), at `f` Hz.
fn network_s(parts: &[Part], nodes: usize, ports: &[usize], z0: f64, f: f64) -> Vec<Complex64> {
    let s = c(0.0, std::f64::consts::TAU * f);
    let mut y = vec![vec![c(0.0, 0.0); nodes + 1]; nodes + 1];
    let mut stamp = |a: usize, b: usize, g: Complex64| {
        y[a][a] += g;
        y[b][b] += g;
        y[a][b] -= g;
        y[b][a] -= g;
    };
    for &part in parts {
        match part {
            Part::R(a, b, r) => stamp(a, b, c(1.0 / r, 0.0)),
            Part::L(a, b, l) => stamp(a, b, 1.0 / (s * l)),
            Part::C(a, b, cap) => stamp(a, b, s * cap),
            Part::Gm { .. } => {}
        }
    }
    for &part in parts {
        if let Part::Gm {
            control: (cp, cn),
            output: (op, on),
            gm,
        } = part
        {
            y[op][cp] += gm;
            y[op][cn] -= gm;
            y[on][cp] -= gm;
            y[on][cn] += gm;
        }
    }
    let internal: Vec<usize> = (1..=nodes).filter(|n| !ports.contains(n)).collect();
    let np = ports.len();
    // Y_port = Y_pp - Y_pi·Y_ii⁻¹·Y_ip.
    let mut y_port: Vec<Vec<Complex64>> = ports
        .iter()
        .map(|&p| ports.iter().map(|&q| y[p][q]).collect())
        .collect();
    if !internal.is_empty() {
        let y_ii: Vec<Vec<Complex64>> = internal
            .iter()
            .map(|&i| internal.iter().map(|&j| y[i][j]).collect())
            .collect();
        let y_ip: Vec<Vec<Complex64>> = internal
            .iter()
            .map(|&i| ports.iter().map(|&q| y[i][q]).collect())
            .collect();
        let x = solve(y_ii, y_ip);
        for (pi, &p) in ports.iter().enumerate() {
            for qi in 0..np {
                let sum: Complex64 = internal
                    .iter()
                    .zip(&x)
                    .map(|(&i, row)| y[p][i] * row[qi])
                    .sum();
                y_port[pi][qi] -= sum;
            }
        }
    }
    // S = (I + z0·Y)⁻¹·(I - z0·Y).
    let eye = |i: usize, j: usize| if i == j { c(1.0, 0.0) } else { c(0.0, 0.0) };
    let plus: Vec<Vec<Complex64>> = (0..np)
        .map(|i| (0..np).map(|j| eye(i, j) + y_port[i][j] * z0).collect())
        .collect();
    let minus: Vec<Vec<Complex64>> = (0..np)
        .map(|i| (0..np).map(|j| eye(i, j) - y_port[i][j] * z0).collect())
        .collect();
    solve(plus, minus).into_iter().flatten().collect()
}

fn log_grid(start: f64, stop: f64, count: usize) -> Vec<f64> {
    (0..count)
        .map(|i| start * (stop / start).powf(i as f64 / (count - 1) as f64))
        .collect()
}

fn linear_grid(start: f64, stop: f64, count: usize) -> Vec<f64> {
    (0..count)
        .map(|i| start + (stop - start) * i as f64 / (count - 1) as f64)
        .collect()
}

/// Fit sampled data and return the model and report, checking the fit is
/// within its tolerance at every sample.
fn fit_within(
    frequencies: &[f64],
    matrices: &[Vec<Complex64>],
    ports: usize,
    dc: Option<&[f64]>,
    options: &FitOptions,
) -> (RationalModel, FitReport) {
    let samples = Samples {
        ports,
        frequencies_hz: frequencies,
        matrices,
        dc,
    };
    let (model, report) = fit(&samples, options, &NoAbort).unwrap_or_else(|e| panic!("{e}"));
    assert!(report.worst_error <= 1.0, "{report:?}");
    // Recheck the tolerance from the model itself, delays included.
    for (f, data) in frequencies.iter().zip(matrices) {
        let fitted = model.at_frequency(*f);
        for (a, b) in fitted.iter().zip(data) {
            let tolerance = options.relative_tolerance * b.norm() + options.absolute_tolerance;
            assert!(
                (a - b).norm() <= tolerance * (1.0 + 1e-9),
                "{f} Hz: {a} vs {b}"
            );
        }
    }
    // The model keeps a given DC value, made passive or not: to a part in
    // 10⁹, which puts a 1 V operating point a nanovolt from the transient's
    // start, a thousandth of the voltage tolerance either is solved to.
    if let Some(dc) = dc {
        for (a, b) in model.dc().iter().zip(dc) {
            assert!((a - b).abs() <= 1e-9, "DC {a} vs {b}: {report:?}");
        }
    }
    (model, report)
}

#[test]
fn a_rational_network_is_recovered_exactly() {
    let poles = [
        Pole::Real(-0.2),
        Pole::Pair(c(-0.05, 0.3)),
        Pole::Pair(c(-0.02, 0.7)),
    ];
    let residues = [
        [c(0.1, 0.0), c(0.02, 0.0), c(0.02, 0.0), c(0.05, 0.0)],
        [
            c(0.01, 0.03),
            c(-0.02, 0.01),
            c(-0.02, 0.01),
            c(0.015, -0.01),
        ],
        [
            c(0.005, 0.004),
            c(0.008, -0.002),
            c(0.008, -0.002),
            c(-0.004, 0.006),
        ],
    ];
    let constant = [0.1, 0.4, 0.4, 0.2];
    let scale = std::f64::consts::TAU * 1e9;
    let frequencies = linear_grid(1e6, 1e9, 400);
    let matrices: Vec<Vec<Complex64>> = frequencies
        .iter()
        .map(|f| {
            let s = c(0.0, std::f64::consts::TAU * f / scale);
            (0..4)
                .map(|e| {
                    let mut sum = c(constant[e], 0.0);
                    for (pole, r) in poles.iter().zip(&residues) {
                        let a = pole.value();
                        sum += r[e] / (s - a);
                        if let Pole::Pair(_) = pole {
                            sum += r[e].conj() / (s - a.conj());
                        }
                    }
                    sum
                })
                .collect()
        })
        .collect();
    let options = FitOptions {
        order: Some(5),
        extract_delay: false,
        poles_follow_dc: false,
        enforce_passivity: false,
        relative_tolerance: 1e-9,
        absolute_tolerance: 1e-12,
        threads: 1,
    };
    let samples = Samples {
        ports: 2,
        frequencies_hz: &frequencies,
        matrices: &matrices,
        dc: None,
    };
    let (model, report) = fit(&samples, &options, &NoAbort).unwrap();
    assert_eq!(model.order(), 5);
    assert!(report.worst_error <= 1.0, "{report:?}");
    for pole in poles {
        let expected = pole.value();
        let nearest = model
            .poles
            .iter()
            .map(|p| (p.value() - expected).norm() / expected.norm())
            .fold(f64::INFINITY, f64::min);
        assert!(nearest < 1e-9, "{expected}: {nearest}");
    }
}

#[test]
fn circuit_1_a_capacitor_with_esr_and_esl() {
    let parts = [
        Part::R(1, 2, 0.05),
        Part::L(2, 3, 1e-9),
        Part::C(3, 0, 100e-9),
    ];
    let frequencies = log_grid(1e3, 1e9, 200);
    let matrices: Vec<_> = frequencies
        .iter()
        .map(|&f| network_s(&parts, 3, &[1], 50.0, f))
        .collect();
    let (_, report) = fit_within(
        &frequencies,
        &matrices,
        1,
        Some(&[1.0]),
        &FitOptions::default(),
    );
    assert!(matches!(
        report.passivity,
        ModelPassivity::Passive | ModelPassivity::Enforced { .. }
    ));
}

/// A fifth-order Butterworth low-pass at 1 GHz with lossy inductors.
fn circuit_2() -> Vec<Part> {
    vec![
        Part::C(1, 0, 1.967e-12),
        Part::L(1, 4, 12.88e-9),
        Part::R(4, 2, 0.5),
        Part::C(2, 0, 6.366e-12),
        Part::L(2, 5, 12.88e-9),
        Part::R(5, 3, 0.5),
        Part::C(3, 0, 1.967e-12),
    ]
}

#[test]
fn circuit_2_a_fifth_order_low_pass() {
    let parts = circuit_2();
    let frequencies = linear_grid(10e6, 3e9, 300);
    let matrices: Vec<_> = frequencies
        .iter()
        .map(|&f| network_s(&parts, 5, &[1, 3], 50.0, f))
        .collect();
    // Two 0.5 Ω resistors in series between 50 Ω ports.
    let s11 = 1.0 / 101.0;
    let s21 = 100.0 / 101.0;
    let dc = [s11, s21, s21, s11];
    let (model, report) = fit_within(
        &frequencies,
        &matrices,
        2,
        Some(&dc),
        &FitOptions::default(),
    );
    assert!(model.order() >= 5, "{report:?}");
    assert!(
        matches!(
            report.passivity,
            ModelPassivity::Passive | ModelPassivity::Enforced { .. }
        ),
        "{report:?}"
    );
}

#[test]
fn circuit_3_a_thru_a_short_and_an_open_need_no_poles() {
    let frequencies = linear_grid(1e6, 1e9, 50);
    for (ports, matrix) in [
        (2, vec![c(0.0, 0.0), c(1.0, 0.0), c(1.0, 0.0), c(0.0, 0.0)]),
        (1, vec![c(-1.0, 0.0)]),
        (1, vec![c(1.0, 0.0)]),
    ] {
        let matrices = vec![matrix.clone(); frequencies.len()];
        let dc: Vec<f64> = matrix.iter().map(|v| v.re).collect();
        let (model, report) = fit_within(
            &frequencies,
            &matrices,
            ports,
            Some(&dc),
            &FitOptions::default(),
        );
        assert_eq!(model.order(), 0);
        assert_eq!(report.passivity, ModelPassivity::Passive);
    }
}

/// One metre of 50 Ω line at 2e8 m/s (5 ns) with `r` Ω/m of series loss and
/// `g` S/m of shunt loss: its S matrix in 50 Ω at `f`, by its chain matrix.
fn line(r: f64, g: f64, f: f64) -> Vec<Complex64> {
    line_of(1.0, r, g, f)
}

/// [`line`] of `length` metres.
fn line_of(length: f64, r: f64, g: f64, f: f64) -> Vec<Complex64> {
    let (l, cap, z0) = (250e-9, 100e-12, 50.0);
    let s = c(0.0, std::f64::consts::TAU * f);
    let series = c(r, 0.0) + s * l;
    let shunt = c(g, 0.0) + s * cap;
    let gamma = (series * shunt).sqrt();
    let zc = (series / shunt).sqrt();
    let (a, b, cc, d) = (
        (gamma * length).cosh(),
        zc * (gamma * length).sinh(),
        (gamma * length).sinh() / zc,
        (gamma * length).cosh(),
    );
    let delta = a + b / z0 + cc * z0 + d;
    vec![
        (a + b / z0 - cc * z0 - d) / delta,
        2.0 * (a * d - b * cc) / delta,
        2.0 / delta,
        (-a + b / z0 - cc * z0 + d) / delta,
    ]
}

#[test]
fn circuit_4_a_distortionless_line_has_its_delay_taken_out_when_it_is_long() {
    // With g/c = r/l the line is matched at every frequency and carries a
    // pure delay. One of 5 ns, five wavelengths at 1 GHz, is followed by
    // poles alone, which let a slow circuit take steps longer than 5 ns. One
    // of 50 ns, fifty wavelengths, is not: its delay is taken out and leaves
    // a constant.
    let (r, g) = (2.0, 2.0 * 100e-12 / 250e-9);
    for (length, points, delayed) in [(1.0, 250, false), (10.0, 1000, true)] {
        let frequencies = linear_grid(1e6, 1e9, points);
        let at = |f: f64| line_of(length, r, g, f);
        let matrices: Vec<_> = frequencies.iter().map(|&f| at(f)).collect();
        let dc: Vec<f64> = at(0.0).iter().map(|v| v.re).collect();
        let (model, report) = fit_within(
            &frequencies,
            &matrices,
            2,
            Some(&dc),
            &FitOptions::default(),
        );
        assert_eq!(report.delay_extracted, delayed, "{length} m: {report:?}");
        if !delayed {
            continue;
        }
        assert_eq!(model.order(), 0, "{report:?}");
        // Every reading of a pure delay is the delay itself, to rounding.
        let delay = length * 5e-9;
        let transmission_delay = model.delays_s[1][0];
        assert!(
            (transmission_delay - delay).abs() <= delay * 1e-9,
            "{transmission_delay}"
        );
    }
}

#[test]
fn circuit_5_a_resistive_splitter_and_coupled_lines() {
    let third = 50.0 / 3.0;
    let splitter = [
        Part::R(1, 4, third),
        Part::R(2, 4, third),
        Part::R(3, 4, third),
    ];
    let frequencies = linear_grid(1e6, 1e9, 40);
    let matrices: Vec<_> = frequencies
        .iter()
        .map(|&f| network_s(&splitter, 4, &[1, 2, 3], 50.0, f))
        .collect();
    let dc: Vec<f64> = matrices[0].iter().map(|v| v.re).collect();
    let (model, _) = fit_within(
        &frequencies,
        &matrices,
        3,
        Some(&dc),
        &FitOptions::default(),
    );
    assert_eq!(model.order(), 0);

    // Two coupled lines of four lumped sections: line one on nodes 1-5,
    // line two on 6-10, with series losses on 11 onwards.
    let sections = 4;
    let mut parts = Vec::new();
    let mut next = 2 * (sections + 1) + 1;
    for line in 0..2 {
        let base = 1 + line * (sections + 1);
        for k in 0..sections {
            parts.push(Part::L(base + k, next, 2.5e-9));
            parts.push(Part::R(next, base + k + 1, 0.2));
            next += 1;
            parts.push(Part::C(base + k + 1, 0, 0.8e-12));
        }
        parts.push(Part::C(base, 0, 0.4e-12));
    }
    for k in 0..=sections {
        parts.push(Part::C(1 + k, 1 + sections + 1 + k, 0.15e-12));
    }
    let nodes = next - 1;
    let ports = [1, 1 + sections, sections + 2, 2 * sections + 2];
    let frequencies = linear_grid(10e6, 4e9, 150);
    let matrices: Vec<_> = frequencies
        .iter()
        .map(|&f| network_s(&parts, nodes, &ports, 50.0, f))
        .collect();
    let (model, report) = fit_within(&frequencies, &matrices, 4, None, &FitOptions::default());
    assert!(model.order() > 0, "{report:?}");
}

/// A hybrid-π stage: 50 Ω base resistance, rπ = 1 kΩ, Cπ = 1 pF, Cμ = 0.1
/// pF, gm = 40 mS, ro = 10 kΩ.
fn circuit_6() -> Vec<Part> {
    vec![
        Part::R(1, 2, 50.0),
        Part::R(2, 0, 1e3),
        Part::C(2, 0, 1e-12),
        Part::C(2, 3, 0.1e-12),
        Part::Gm {
            control: (2, 0),
            output: (3, 0),
            gm: 0.04,
        },
        Part::R(3, 0, 10e3),
    ]
}

#[test]
fn circuit_6_an_amplifier_stays_active() {
    let parts = circuit_6();
    let frequencies = log_grid(1e6, 5e9, 200);
    let matrices: Vec<_> = frequencies
        .iter()
        .map(|&f| network_s(&parts, 3, &[1, 3], 50.0, f))
        .collect();
    let dc: Vec<f64> = network_s(&parts, 3, &[1, 3], 50.0, 1.0)
        .iter()
        .map(|v| v.re)
        .collect();
    let (_, report) = fit_within(
        &frequencies,
        &matrices,
        2,
        Some(&dc),
        &FitOptions::default(),
    );
    assert!(
        matches!(
            report.passivity,
            ModelPassivity::NotPassive { kept_out: true, worst_singular_value, .. }
                if worst_singular_value > 1.0
        ),
        "{report:?}"
    );
}

/// A band-pass of order 2 measured across its band only: what its lowest point
/// says of DC is not what its poles lead to, so the poles have to follow both.
#[test]
fn a_dc_value_that_the_samples_do_not_lead_to_takes_few_poles() {
    let parts = [Part::L(1, 3, 20e-9), Part::C(3, 2, 1e-12)];
    let frequencies = linear_grid(0.5e9, 2e9, 300);
    let matrices: Vec<_> = frequencies
        .iter()
        .map(|&f| network_s(&parts, 3, &[1, 2], 50.0, f))
        .collect();
    let dc: Vec<f64> = matrices[0].iter().map(|v| v.re).collect();
    let options = FitOptions {
        poles_follow_dc: true,
        ..FitOptions::default()
    };
    let (model, report) = fit_within(&frequencies, &matrices, 2, Some(&dc), &options);
    // The network's own two poles, and a pair to leave them for that value.
    assert!(model.order() <= 4, "{report:?}");
}

#[test]
fn circuit_7_noisy_data_without_dc_still_fits() {
    let parts = circuit_2();
    let frequencies = linear_grid(10e6, 3e9, 300);
    let mut seed = 0u64;
    let mut noise = || {
        seed += 1;
        let bits = crate::numerics::split_mix64_at(7, seed);
        (bits >> 11) as f64 / (1u64 << 53) as f64 * 2.0 - 1.0
    };
    let matrices: Vec<Vec<Complex64>> = frequencies
        .iter()
        .map(|&f| {
            network_s(&parts, 5, &[1, 3], 50.0, f)
                .into_iter()
                .map(|v| v * c(1.0 + 0.003 * noise(), 0.003 * noise()))
                .collect()
        })
        .collect();
    fit_within(&frequencies, &matrices, 2, None, &FitOptions::default());
}

#[test]
fn the_hamiltonian_finds_a_known_crossing() {
    // S(s) = k·a/(s + a) with k = 2: |S(jω)| = 1 at ω = a·√(k² - 1).
    let a = 0.3;
    let model = RationalModel {
        ports: 1,
        omega_scale: 1.0,
        poles: vec![Pole::Real(-a)],
        coefficients: vec![vec![2.0 * a]],
        constants: vec![vec![0.0]],
        delays_s: vec![vec![0.0]],
    };
    let crossings = passivity::tests_support::crossings(&model);
    let expected = a * 3.0_f64.sqrt();
    assert!(
        crossings.iter().any(|w| (w - expected).abs() < 1e-9),
        "{crossings:?} vs {expected}"
    );
}

/// Three arrivals whose waves add up at one frequency in a hundred turns of
/// the longest delay, and gain a millionth there: the gain is a hundredth as
/// wide as the grid that follows that delay, and is found.
#[test]
fn a_gain_between_two_turns_of_a_delay_is_found() {
    // In phase where 17·ω is an odd number of half turns and 24·ω a whole
    // number of turns: at ω = π first.
    let model = RationalModel {
        ports: 1,
        omega_scale: 1.0,
        poles: Vec::new(),
        coefficients: vec![Vec::new()],
        constants: vec![vec![0.5, -0.3, 0.2 + 1e-6]],
        delays_s: vec![vec![0.0, 17.0, 24.0]],
    };
    let frequencies = linear_grid(0.01, 1.0, 100);
    let matrices: Vec<_> = frequencies.iter().map(|&f| model.at_frequency(f)).collect();
    let samples = Samples {
        ports: 1,
        frequencies_hz: &frequencies,
        matrices: &matrices,
        dc: None,
    };
    let options = FitOptions {
        enforce_passivity: false,
        ..FitOptions::default()
    };
    let problem = Problem::new(&samples, &options, Extraction::None, None).unwrap();
    let settled = passivity::settle(
        &problem,
        &mut model.clone(),
        &options,
        f64::INFINITY,
        &NoAbort,
    );
    let Ok(Some((
        passivity::Standing::Gains {
            worst_singular_value,
            frequency_hz,
            ..
        },
        _,
    ))) = settled
    else {
        panic!("{settled:?}");
    };
    assert!(
        (worst_singular_value - 1.000_001).abs() < 1e-12,
        "{worst_singular_value}"
    );
    // Every odd multiple of the first is as high.
    let turns = 2.0 * frequency_hz;
    assert!(
        (turns - turns.round()).abs() < 1e-6 && turns.round() % 2.0 == 1.0,
        "{turns}"
    );
}

/// A search for the order that goes on from one within twice its tolerance
/// comes to the same model, to the last bit, as one from the start: where the
/// models of the last are close enough for it too, and where they are not.
#[test]
fn a_tighter_search_goes_on_from_the_last_with_the_same_bits() {
    let frequencies = linear_grid(1e6, 1e9, 100);
    let matrices: Vec<_> = frequencies.iter().map(|&f| line(5.0, 1e-4, f)).collect();
    // A value at DC that is not the line's own, for the poles to follow too.
    let dc: Vec<f64> = matrices[0].iter().map(|v| 0.9 * v.re).collect();
    let samples = Samples {
        ports: 2,
        frequencies_hz: &frequencies,
        matrices: &matrices,
        dc: Some(&dc),
    };
    let mut met: Option<Met> = None;
    let (mut same, mut further) = (0, 0);
    for halvings in 0..8 {
        let options = FitOptions {
            poles_follow_dc: true,
            ..FitOptions::default().tighter(0.5_f64.powi(halvings))
        };
        let problem = Problem::new(&samples, &options, Extraction::None, None).unwrap();
        met = met.map(Met::at_half);
        match &met {
            Some(met) if met.most <= 1.0 => same += 1,
            Some(_) => further += 1,
            None => {}
        }
        let on = problem.fit_order(&options, &mut met, &NoAbort).unwrap();
        let anew = problem.fit_order(&options, &mut None, &NoAbort).unwrap();
        assert_eq!(on, anew, "{halvings}");
    }
    assert!(same > 0 && further > 0, "{same} {further}");
}

#[test]
fn an_abort_stops_the_fit() {
    let frequencies = linear_grid(1e6, 1e9, 50);
    let matrices = vec![vec![c(0.5, 0.1)]; frequencies.len()];
    let samples = Samples {
        ports: 1,
        frequencies_hz: &frequencies,
        matrices: &matrices,
        dc: None,
    };
    assert_eq!(
        fit(&samples, &FitOptions::default(), &ImmediateAbort),
        Err(FitError::Aborted)
    );
}

#[test]
fn clipping_brings_every_singular_value_to_the_limit() {
    let matrix = [c(1.2, 0.1), c(0.3, -0.2), c(0.1, 0.4), c(1.05, 0.0)];
    let clipped = clip_singular_values(&matrix, 2, 1.0);
    assert!(largest_singular_value(&clipped, 2) <= 1.0 + 1e-12);
    // A matrix already under the limit is left as it is.
    let small: Vec<Complex64> = matrix.iter().map(|v| v * 0.3).collect();
    assert_eq!(clip_singular_values(&small, 2, 1.0), small);
}

/// `lines` coupled lines of `sections` lumped sections each, every line
/// coupled to the next along its length: the parts, the node count, and the
/// ports, each line's two ends in turn.
fn coupled_lines(lines: usize, sections: usize) -> (Vec<Part>, usize, Vec<usize>) {
    let per = sections + 1;
    let mut parts = Vec::new();
    let mut next = lines * per + 1;
    for line in 0..lines {
        let base = 1 + line * per;
        for k in 0..sections {
            parts.push(Part::L(base + k, next, 2.5e-9));
            parts.push(Part::R(next, base + k + 1, 0.2));
            next += 1;
            parts.push(Part::C(base + k + 1, 0, 0.8e-12));
        }
        parts.push(Part::C(base, 0, 0.4e-12));
        if line + 1 < lines {
            for k in 0..per {
                parts.push(Part::C(base + k, base + per + k, 0.15e-12));
            }
        }
    }
    let ports = (0..lines)
        .flat_map(|line| [1 + line * per, (line + 1) * per])
        .collect();
    (parts, next - 1, ports)
}

/// Whether `model` stays under 1, to rounding, everywhere between and
/// beyond the frequencies where the Hamiltonian finds a singular value at 1:
/// a network lossless at some frequency touches 1 there without crossing.
fn only_touches_one(model: &RationalModel) -> bool {
    let mut crossings = passivity::tests_support::crossings(model);
    crossings.sort_by(f64::total_cmp);
    let mut probes: Vec<f64> = crossings.windows(2).map(|w| 0.5 * (w[0] + w[1])).collect();
    if let (Some(first), Some(last)) = (crossings.first(), crossings.last()) {
        probes.push(0.5 * first);
        probes.push(1.5 * last + 1e-3);
    }
    probes.iter().all(|omega| {
        let f = omega * model.omega_scale / std::f64::consts::TAU;
        largest_singular_value(&model.at_frequency(f), model.ports) <= 1.0 + 1e-9
    })
}

/// The largest singular value of `model` over a log grid from a thousandth
/// of `top_hz` to a thousand times it, and at DC.
fn largest_gain(model: &RationalModel, top_hz: f64) -> f64 {
    let ports = model.ports;
    let mut gain = largest_singular_value(&model.at_frequency(0.0), ports);
    for f in log_grid(top_hz * 1e-3, top_hz * 1e3, 6001) {
        gain = gain.max(largest_singular_value(&model.at_frequency(f), ports));
    }
    gain
}

#[test]
fn a_lossy_lines_model_is_passive_within_its_tolerance() {
    // The line's reflection ripples with its round trip across the band, so
    // the order follows it whether or not the transmission's delay is taken
    // out, and none is.
    let frequencies = linear_grid(1e6, 1e9, 400);
    let matrices: Vec<_> = frequencies.iter().map(|&f| line(2.0, 0.0, f)).collect();
    let dc = [2.0 / 102.0, 100.0 / 102.0, 100.0 / 102.0, 2.0 / 102.0];
    for relative in [1e-2, 1e-3] {
        let options = FitOptions {
            relative_tolerance: relative,
            absolute_tolerance: relative * 1e-2,
            ..FitOptions::default()
        };
        let (model, report) = fit_within(&frequencies, &matrices, 2, Some(&dc), &options);
        assert!(!report.delay_extracted, "{report:?}");
        assert!(
            !matches!(report.passivity, ModelPassivity::NotPassive { .. }),
            "{report:?}"
        );
        // Passive: no gain anywhere, to rounding. At DC the line is
        // lossless to a signal at both ends at once, so its model touches 1
        // there.
        let gain = largest_gain(&model, 1e9);
        assert!(gain <= 1.0 + 1e-9, "{relative}: {gain}");
        assert!(only_touches_one(&model));
    }
}

#[test]
fn coupled_lines_are_made_passive_within_their_tolerance() {
    let (parts, nodes, ports) = coupled_lines(2, 8);
    let frequencies = linear_grid(10e6, 4e9, 300);
    let matrices: Vec<_> = frequencies
        .iter()
        .map(|&f| network_s(&parts, nodes, &ports, 50.0, f))
        .collect();
    // Inductors short and capacitors open at DC; 1 Hz is DC to rounding.
    let dc: Vec<f64> = network_s(&parts, nodes, &ports, 50.0, 1.0)
        .iter()
        .map(|v| v.re)
        .collect();
    let (model, report) = fit_within(
        &frequencies,
        &matrices,
        4,
        Some(&dc),
        &FitOptions::default(),
    );
    assert!(
        !matches!(report.passivity, ModelPassivity::NotPassive { .. }),
        "{report:?}"
    );
    let gain = largest_gain(&model, 4e9);
    assert!(gain <= 1.0 + 1e-9, "{gain}");
}

/// Threads share the entries out as they come free, and the model is the same
/// to the last bit for any number of them.
#[test]
fn any_number_of_threads_gives_the_same_bits() {
    let (parts, nodes, ports) = coupled_lines(3, 4);
    let frequencies = linear_grid(1e7, 1e10, 500);
    let matrices: Vec<_> = frequencies
        .iter()
        .map(|&f| network_s(&parts, nodes, &ports, 50.0, f))
        .collect();
    let samples = Samples {
        ports: ports.len(),
        frequencies_hz: &frequencies,
        matrices: &matrices,
        dc: None,
    };
    let with = |threads| {
        let options = FitOptions {
            order: Some(40),
            enforce_passivity: false,
            threads,
            ..FitOptions::default()
        };
        fit(&samples, &options, &NoAbort).unwrap()
    };
    // The entries that are not another's mirror, 21 of 36 at least, have 1000
    // rows by 41 columns each: work enough to wake a team for.
    const { assert!(21 * 1000 * 41 * 41 > LEAST_SHARED) };
    let alone = with(1);
    assert_eq!(with(2), alone);
    assert_eq!(with(8), alone);
}

/// A model of a network that passes DC whole, whose DC value leaves no room
/// under 1, is made passive without moving that value.
#[test]
fn networks_lossless_at_dc_are_made_passive_at_their_dc_value() {
    let whole = [0.0, 1.0, 1.0, 0.0];
    let check = |label: &str, top_hz: f64, matrices: &[Vec<Complex64>], dc: &[f64]| {
        let frequencies = linear_grid(top_hz / matrices.len() as f64, top_hz, matrices.len());
        let options = FitOptions::default();
        let (model, report) = fit_within(&frequencies, matrices, 2, Some(dc), &options);
        assert!(
            matches!(
                report.passivity,
                ModelPassivity::Passive
                    | ModelPassivity::Enforced {
                        dc_change: None,
                        ..
                    }
            ),
            "{label}: {report:?}"
        );
        let gain = largest_gain(&model, top_hz);
        assert!(gain <= 1.0 + 1e-9, "{label}: {gain}");
    };
    let grid = |top_hz: f64, count: usize| linear_grid(top_hz / count as f64, top_hz, count);

    // Twenty sections of a lossless ladder, 2.5 nH and 1 pF each, which its
    // model follows with fewer poles than it has.
    let sections = 20;
    let mut ladder = vec![Part::C(sections + 1, 0, 1e-12)];
    for k in 1..=sections {
        ladder.push(Part::C(k, 0, 1e-12));
        ladder.push(Part::L(k, k + 1, 2.5e-9));
    }
    let matrices: Vec<_> = grid(5e9, 500)
        .iter()
        .map(|&f| network_s(&ladder, sections + 1, &[1, sections + 1], 50.0, f))
        .collect();
    check("ladder", 5e9, &matrices, &whole);

    // An ideal line of 150 ps, and short connectors that lose a little in
    // series and nothing to ground.
    let turn = |f: f64| Complex64::from_polar(1.0, -std::f64::consts::TAU * f * 150e-12);
    let matrices: Vec<_> = grid(6e9, 601)
        .iter()
        .map(|&f| vec![c(0.0, 0.0), turn(f), turn(f), c(0.0, 0.0)])
        .collect();
    check("ideal line", 6e9, &matrices, &whole);
    for (delay, ohms) in [(10e-12, 0.01), (30e-12, 0.1), (80e-12, 1.0)] {
        let length = delay / 5e-9;
        let matrices: Vec<_> = grid(6e9, 601)
            .iter()
            .map(|&f| line_of(length, ohms / length, 0.0, f))
            .collect();
        let (lost, passed) = (ohms / (ohms + 100.0), 100.0 / (ohms + 100.0));
        check("connector", 6e9, &matrices, &[lost, passed, passed, lost]);
    }
}

#[test]
fn the_basis_leaves_dc_at_its_slope() {
    let poles = [
        basis::Pole::Real(-0.7),
        basis::Pole::Pair(c(-0.2, 1.3)),
        basis::Pole::Pair(c(-2.0, 0.1)),
    ];
    let mut slope = Vec::new();
    basis::slope_at_dc(&poles, &mut slope);
    let step = 1e-7;
    let mut moved = Vec::new();
    basis::evaluate_from_dc(&poles, c(0.0, step), &mut moved);
    assert_eq!(slope.len(), moved.len());
    for (slope, moved) in slope.iter().zip(&moved) {
        // Up the frequency axis a real slope turns imaginary.
        assert!(
            (moved / c(0.0, step) - slope).norm() < 1e-6,
            "{slope} vs {moved}"
        );
    }
}

#[test]
fn the_cholesky_test_agrees_with_the_largest_singular_value() {
    let matrix = [
        c(0.6, 0.1),
        c(0.3, -0.2),
        c(-0.1, 0.25),
        c(0.1, 0.4),
        c(0.5, 0.0),
        c(0.2, 0.1),
        c(0.05, -0.3),
        c(-0.2, 0.1),
        c(0.7, -0.2),
    ];
    let largest = dense::top_singular(&matrix, 3).value;
    assert!(dense::all_under(&matrix, 3, largest * (1.0 + 1e-9)));
    assert!(!dense::all_under(&matrix, 3, largest * (1.0 - 1e-9)));
}

type Chain = [Complex64; 4];

fn cascade(p: Chain, q: Chain) -> Chain {
    [
        p[0] * q[0] + p[1] * q[2],
        p[0] * q[1] + p[1] * q[3],
        p[2] * q[0] + p[3] * q[2],
        p[2] * q[1] + p[3] * q[3],
    ]
}

/// A connector: `l` in series, then `cap` to ground.
fn connector(l: f64, cap: f64, f: f64) -> Chain {
    let (one, s) = (c(1.0, 0.0), c(0.0, std::f64::consts::TAU * f));
    [one + s * s * (l * cap), s * l, s * cap, one]
}

/// `metres` of cable with skin effect, 5 ns/m, `ohms` at high frequencies.
fn cable(metres: f64, ohms: f64, f: f64) -> Chain {
    let (l, cap) = (5e-9 * ohms, 5e-9 / ohms);
    let s = c(0.0, std::f64::consts::TAU * f);
    let series = (c(1.0, 0.0) + s / 2e7).sqrt() * 0.05 + s * l;
    if f == 0.0 {
        return [c(1.0, 0.0), series * metres, c(0.0, 0.0), c(1.0, 0.0)];
    }
    let shunt = s * cap;
    let turn = (series * shunt).sqrt() * metres;
    let z = (series / shunt).sqrt();
    [turn.cosh(), z * turn.sinh(), turn.sinh() / z, turn.cosh()]
}

/// The scattering matrix, by rows, of a chain matrix between 50 ohms.
fn from_chain([a, b, cc, d]: Chain) -> Vec<Complex64> {
    let (b, cc) = (b / 50.0, cc * 50.0);
    let delta = a + b + cc + d;
    let across = c(2.0, 0.0) / delta;
    vec![
        (a + b - cc - d) / delta,
        across,
        across,
        (b + d - a - cc) / delta,
    ]
}

/// Two metres of cable between connectors that reflect: every arrival at a
/// port is followed by echoes 20 ns apart.
fn long_cable(f: f64) -> Vec<Complex64> {
    let near = connector(0.5e-9, 0.3e-12, f);
    let far = connector(0.6e-9, 0.2e-12, f);
    from_chain(cascade(cascade(near, cable(2.0, 50.5, f)), far))
}

/// The largest gain of `model` on a grid of a hundredth of a turn of its
/// longest delay, to ten times its furthest pole, and its DC gain.
fn largest_gain_with_delays(model: &RationalModel) -> f64 {
    let longest = model
        .delays_s
        .iter()
        .flatten()
        .fold(0.0_f64, |most, &delay| most.max(delay));
    let furthest = model
        .poles
        .iter()
        .fold(1.0_f64, |most, pole| most.max(pole.value().norm()))
        * model.omega_scale
        / std::f64::consts::TAU;
    let count = (10.0 * furthest * longest * 100.0).ceil();
    (0..=count as usize)
        .map(|k| {
            let f = 10.0 * furthest * k as f64 / count;
            largest_singular_value(&model.at_frequency(f), model.ports)
        })
        .fold(0.0, f64::max)
}

/// `matrices` with a normal deviate of `sigma` in all added to every entry.
fn with_noise(matrices: &[Vec<Complex64>], sigma: f64) -> Vec<Vec<Complex64>> {
    let mut seed = 0_u64;
    let mut draw = || {
        seed += 1;
        let bits = crate::numerics::split_mix64_at(11, seed);
        (bits >> 11) as f64 / (1_u64 << 53) as f64
    };
    matrices
        .iter()
        .map(|matrix| {
            matrix
                .iter()
                .map(|value| {
                    let size = sigma * (-(1.0 - draw()).ln()).sqrt();
                    value + Complex64::from_polar(size, std::f64::consts::TAU * draw())
                })
                .collect()
        })
        .collect()
}

/// A long cable's waves arrive apart from each other: each reflection as the
/// connector's own and the far end's 20 ns later, each transmission once
/// within the tolerance. A few poles follow them, each arrival with its delay,
/// and the model is passive at the file's own DC value.
#[test]
fn a_long_cables_echoes_each_have_their_delay() {
    let frequencies = linear_grid(5e6, 4e9, 800);
    let matrices: Vec<_> = frequencies.iter().map(|&f| long_cable(f)).collect();
    let dc: Vec<f64> = long_cable(0.0).iter().map(|v| v.re).collect();
    let (model, report) = fit_within(
        &frequencies,
        &matrices,
        2,
        Some(&dc),
        &FitOptions::default(),
    );
    assert!(report.order <= TRIAL_ORDER, "{report:?}");
    assert!(
        matches!(
            report.passivity,
            ModelPassivity::Passive | ModelPassivity::Enforced { .. }
        ),
        "{report:?}"
    );
    // A delay is never more than the wave's own, and less by at most a turn
    // of the band's top.
    let early = 1.0 / 4e9;
    for (entry, delays) in [
        (0, &[0.0, 20e-9][..]),
        (1, &[10e-9]),
        (2, &[10e-9]),
        (3, &[0.0, 20e-9]),
    ] {
        let found = &model.delays_s[entry];
        assert_eq!(found.len(), delays.len(), "{entry}: {found:?}");
        for (found, delay) in found.iter().zip(delays) {
            assert!(
                found <= &(delay * 1.001) && *found >= delay - early,
                "{entry}: {found:e}"
            );
        }
    }
    let gain = largest_gain_with_delays(&model);
    assert!(gain <= 1.0 + 1e-9, "{gain}");
}

/// Noise as large as the small echoes' tolerance does not move the delays, and
/// a file with too few points for its delay gives none.
#[test]
fn noise_does_not_move_an_arrival_and_too_few_points_give_none() {
    let options = FitOptions::default();
    let delays = |points: usize, sigma: f64| -> Option<Vec<Vec<f64>>> {
        let frequencies = linear_grid(5e6, 4e9, points);
        let matrices: Vec<_> = frequencies.iter().map(|&f| long_cable(f)).collect();
        let matrices = with_noise(&matrices, sigma);
        let samples = Samples {
            ports: 2,
            frequencies_hz: &frequencies,
            matrices: &matrices,
            dc: None,
        };
        let problem = Problem::new(&samples, &options, Extraction::None, None).unwrap();
        let omega: Vec<f64> = problem.s.iter().map(|s| s.im).collect();
        problem
            .responses
            .iter()
            .zip(&problem.weights)
            .map(|(response, weights)| {
                arrivals::find(&omega, response, weights).map(|found| {
                    found
                        .arrivals
                        .delays
                        .iter()
                        .map(|tau| tau / problem.omega_scale)
                        .collect()
                })
            })
            .collect()
    };
    let clean = delays(800, 0.0).expect("the points tell the echoes apart");
    for sigma in [1e-3, 3.2e-3] {
        let noisy = delays(800, sigma).expect("noise leaves the echoes");
        for (noisy, clean) in noisy.iter().zip(&clean) {
            assert_eq!(noisy.len(), clean.len(), "{sigma}: {noisy:?} {clean:?}");
            for (noisy, clean) in noisy.iter().zip(clean) {
                assert!(
                    (noisy - clean).abs() < 0.1 / 4e9,
                    "{sigma}: {noisy:e} {clean:e}"
                );
            }
        }
    }
    // 40 MHz apart, the samples repeat after 25 ns, and an echo later than
    // half of that could be one from the period before.
    assert_eq!(delays(100, 0.0), None);
}

/// A line's series resistance reflects at low frequencies alone, where a
/// window over the whole band shows nothing. The echo is found there, and the
/// line, sixty wavelengths long, takes a few poles.
#[test]
fn an_echo_that_only_low_frequencies_carry_is_found() {
    let frequencies = linear_grid(5e6, 6e9, 1200);
    let at = |f: f64| line_of(2.0, 2.5, 0.0, f);
    let matrices: Vec<_> = frequencies.iter().map(|&f| at(f)).collect();
    let dc = [5.0 / 105.0, 100.0 / 105.0, 100.0 / 105.0, 5.0 / 105.0];
    let (model, report) = fit_within(
        &frequencies,
        &matrices,
        2,
        Some(&dc),
        &FitOptions::default(),
    );
    assert!(report.order <= TRIAL_ORDER, "{report:?}");
    for (entry, count) in [(0, 2), (1, 1), (2, 1), (3, 2)] {
        assert_eq!(model.delays_s[entry].len(), count, "{:?}", model.delays_s);
    }
    let gain = largest_gain_with_delays(&model);
    assert!(gain <= 1.0 + 1e-9, "{gain}");
}

/// What crosses a 60 ohm cable between 50 ohm ports comes again two passes
/// later, 0.8 % as high and more at the top of the band, where the connectors
/// reflect too: under the 1 % tolerance over the band as a whole and over it
/// there. No model follows the file without that echo, and one with it is
/// passive.
#[test]
fn an_echo_over_the_tolerance_at_the_top_of_the_band_is_found() {
    let frequencies = linear_grid(10e6, 4e9, 300);
    let sixty_ohm = |f: f64| {
        let near = connector(0.5e-9, 0.3e-12, f);
        let far = connector(0.6e-9, 0.2e-12, f);
        from_chain(cascade(cascade(near, cable(1.0, 60.0, f)), far))
    };
    let matrices: Vec<_> = frequencies.iter().map(|&f| sixty_ohm(f)).collect();
    let dc: Vec<f64> = sixty_ohm(0.0).iter().map(|v| v.re).collect();
    let samples = Samples {
        ports: 2,
        frequencies_hz: &frequencies,
        matrices: &matrices,
        dc: Some(&dc),
    };
    let options = FitOptions::default();
    let problem = Problem::new(&samples, &options, Extraction::None, None).unwrap();
    let found = problem
        .arrivals(&NoAbort)
        .unwrap()
        .expect("the points tell the echoes apart");
    assert_eq!(found[1].arrivals.delays.len(), 1);
    let made = arriving(&samples, &options, &NoAbort)
        .unwrap()
        .expect("a few poles follow them");
    assert_eq!(made.model.delays_s[1].len(), 2, "{:?}", made.model.delays_s);
    assert!(made.report.worst_error <= 1.0, "{:?}", made.report);
    for (got, want) in made.model.dc().iter().zip(&dc) {
        assert!((got - want).abs() < 1e-12, "{got} {want}");
    }
    let gain = largest_gain_with_delays(&made.model);
    assert!(gain <= 1.0 + 1e-9, "{gain}");
}

/// A line that loses nothing passes a wave on whole at every half turn of its
/// length, and a noisy file's model can be no nearer its samples than their
/// noise: neither leaves a fit much to give up. The model of either is still
/// made passive within its tolerance and at the file's own DC value.
#[test]
fn waves_that_arrive_apart_are_made_passive_at_the_files_dc_value() {
    let line = |f: f64| {
        let turn = c(0.0, std::f64::consts::TAU * f * 2e-9);
        let (cosh, sinh) = (turn.cosh(), turn.sinh());
        from_chain([cosh, sinh * 35.0, sinh / 35.0, cosh])
    };
    let adapter = |f: f64| {
        let near = connector(0.5e-9, 0.3e-12, f);
        let far = connector(0.6e-9, 0.2e-12, f);
        from_chain(cascade(cascade(near, cable(1.0, 50.5, f)), far))
    };
    let lossless = linear_grid(4e9 / 121.0, 4e9, 121);
    let noisy = linear_grid(10e6, 4e9, 300);
    let clean: Vec<_> = noisy.iter().map(|&f| adapter(f)).collect();
    for (label, frequencies, matrices, dc) in [
        (
            "lossless line",
            &lossless,
            lossless.iter().map(|&f| line(f)).collect(),
            line(0.0),
        ),
        (
            "noisy adapter",
            &noisy,
            with_noise(&clean, 3e-3),
            adapter(0.0),
        ),
    ] {
        let dc: Vec<f64> = dc.iter().map(|v| v.re).collect();
        let samples = Samples {
            ports: 2,
            frequencies_hz: frequencies,
            matrices: &matrices,
            dc: Some(&dc),
        };
        let made = arriving(&samples, &FitOptions::default(), &NoAbort)
            .unwrap()
            .unwrap_or_else(|| panic!("{label}: a few poles follow it"));
        assert!(made.sound(), "{label}: {:?}", made.report);
        for (got, want) in made.model.dc().iter().zip(&dc) {
            assert!((got - want).abs() < 1e-12, "{label}: {got} {want}");
        }
        // What the search for a gain counts as rounding.
        let gain = largest_gain_with_delays(&made.model);
        assert!(gain <= 1.0 + 1e-9, "{label}: {gain}");
    }
}
