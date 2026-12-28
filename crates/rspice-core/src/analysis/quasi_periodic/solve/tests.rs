//! Independent derivative and convergence-scale checks for the spectral kernel.
use super::*;
use crate::abort_signal::NoAbort;
use crate::analysis::quasi_periodic::{QuasiPeriodicGridConfig, QuasiPeriodicSampling};

struct Polynomial;
impl Circuit for Polynomial {
    fn unknowns(&self) -> usize {
        1
    }
    fn voltage_equation(&self, _: usize) -> bool {
        false
    }
    fn linear_entries(&self, _: Value) -> Result<Vec<LinearEntry>, Error> {
        Ok(Vec::new())
    }
    fn sample(&mut self, x: &[Value], jacobian: bool) -> Result<Sample, Error> {
        Ok(Sample {
            current: vec![(0, -x[0].powi(3))],
            charge: vec![(0, -0.5 * x[0].powi(2))],
            conductance: if jacobian {
                vec![(0, 0, 3.0 * x[0].powi(2))]
            } else {
                vec![]
            },
            capacitance: if jacobian { vec![(0, 0, x[0])] } else { vec![] },
        })
    }
}

fn workspace(config: &QuasiPeriodicSolveConfig) -> Workspace<'_> {
    let mut basis = QuasiPeriodicGridConfig::new(vec![1.0, std::f64::consts::SQRT_2], vec![1, 1]);
    basis.max_mixing_order = Some(1);
    basis.sampling = QuasiPeriodicSampling::Exact(vec![9, 11]);
    let grid = Arc::new(
        QuasiPeriodicGrid::new_with_abort(basis, &ResourceLimits::default(), &NoAbort).unwrap(),
    );
    Workspace {
        transform: QuasiPeriodicTransform::new_with_abort(grid.clone(), &NoAbort).unwrap(),
        linear: vec![vec![]; grid.len()],
        grid,
        config,
        unknowns: 1,
        voltage_rows: vec![false],
        base_values: 0,
        value_limit: 25_000_000,
    }
}

#[test]
fn quasi_periodic_analytic_jacobian_preserves_coupling_outside_retained_mixed_grid() {
    let config = QuasiPeriodicSolveConfig::default();
    let mut work = workspace(&config);
    let state = vec![0.2, 0.03, -0.02, 0.07, 0.01];
    let size = work.grid.len();
    assert_eq!(size, 5);
    let sources = vec![vec![Complex64::ZERO; size]];
    let spectra = coordinates::decode(&state, size);
    let evaluation = work
        .evaluate(&mut Polynomial, &spectra, &sources, true, &NoAbort)
        .unwrap();
    for column in 0..size {
        let analytic = work.jacobian_column(&evaluation, column, &NoAbort).unwrap();
        let mut plus = state.clone();
        let mut minus = state.clone();
        plus[column] += 1e-6;
        minus[column] -= 1e-6;
        let rp = work
            .evaluate(
                &mut Polynomial,
                &coordinates::decode(&plus, size),
                &sources,
                false,
                &NoAbort,
            )
            .unwrap();
        let rm = work
            .evaluate(
                &mut Polynomial,
                &coordinates::decode(&minus, size),
                &sources,
                false,
                &NoAbort,
            )
            .unwrap();
        for ((actual, p), m) in analytic
            .iter()
            .zip(coordinates::encode(&rp.residual))
            .zip(coordinates::encode(&rm.residual))
        {
            let expected = -(p - m) / 2e-6;
            assert!(
                (actual - expected).abs() < 1e-8,
                "column {column}: {actual:e} != {expected:e}"
            );
        }
    }
}

struct CancellingBias;
impl Circuit for CancellingBias {
    fn unknowns(&self) -> usize {
        1
    }
    fn voltage_equation(&self, _: usize) -> bool {
        false
    }
    fn linear_entries(&self, _: Value) -> Result<Vec<LinearEntry>, Error> {
        Ok(Vec::new())
    }
    fn sample(&mut self, x: &[Value], _: bool) -> Result<Sample, Error> {
        Ok(Sample {
            current: vec![(0, 2.0 + x[0]), (0, -2.0 - 0.99 * x[0])],
            ..Default::default()
        })
    }
}

#[test]
fn quasi_periodic_certificate_keeps_dc_out_of_small_ac_tolerance() {
    let config = QuasiPeriodicSolveConfig {
        relative_tolerance: 1e-3,
        current_absolute_tolerance: 1e-15,
        ..Default::default()
    };
    let mut work = workspace(&config);
    let size = work.grid.len();
    let spectra = coordinates::decode(&[0.0, 5e-5, 0.0, 0.0, 0.0], size);
    let evaluation = work
        .evaluate(
            &mut CancellingBias,
            &spectra,
            &[vec![Complex64::ZERO; size]],
            false,
            &NoAbort,
        )
        .unwrap();
    let expected = (5e-5 * 0.01) / (1e-15 + 1e-3 * 5e-5 * 1.99);
    assert!(
        (evaluation.merit - expected).abs() < 2e-6,
        "{} != {expected}",
        evaluation.merit
    );
    assert!(evaluation.merit > 1.0);
}

struct CoupledPolynomial;
impl CoupledPolynomial {
    fn at_origin(spectra: &[Vec<Complex64>]) -> [Value; 2] {
        [0, 1].map(|row| spectra[row].iter().map(|line| line.re).sum())
    }
}
impl Circuit for CoupledPolynomial {
    fn unknowns(&self) -> usize {
        2
    }
    fn voltage_equation(&self, row: usize) -> bool {
        row == 1
    }
    fn linear_entries(&self, frequency: Value) -> Result<Vec<LinearEntry>, Error> {
        Ok(vec![
            (0, 0, Complex64::new(0.7, 0.0)),
            (0, 1, Complex64::new(1.0, 0.0)),
            (1, 0, Complex64::new(-1.0, 0.0)),
            (
                1,
                1,
                Complex64::new(0.0, std::f64::consts::TAU * frequency * 0.01),
            ),
        ])
    }
    /// `0.3 - x0·x1`, where every phase is zero, in the DC equation of row 1.
    fn origin_terms(
        &mut self,
        spectra: &[Vec<Complex64>],
    ) -> Result<Vec<(usize, Value, Value)>, Error> {
        let [x, y] = Self::at_origin(spectra);
        Ok(vec![(1, 0.3 - x * y, 0.3 + (x * y).abs())])
    }
    fn origin_entries(&mut self, spectra: &[Vec<Complex64>]) -> Result<Vec<OriginEntry>, Error> {
        let [x, y] = Self::at_origin(spectra);
        Ok((0..=spectra[0].len() / 2)
            .flat_map(|line| {
                let peak = if line == 0 { 1.0 } else { 2.0 };
                [(1, 0, line, y * peak), (1, 1, line, x * peak)]
            })
            .map(|(row, column, line, value)| (row, column, line, Complex64::new(value, 0.0)))
            .collect())
    }
    fn sample(&mut self, x: &[Value], jacobian: bool) -> Result<Sample, Error> {
        Ok(Sample {
            current: vec![(0, -x[0].powi(3) - 2.0 * x[1].powi(2)), (1, -x[0] * x[1])],
            charge: vec![
                (0, -0.5 * x[0].powi(2) - 0.3 * x[1].powi(3)),
                (1, -x[0] * x[1]),
            ],
            conductance: if jacobian {
                vec![
                    (0, 0, 3.0 * x[0].powi(2)),
                    (0, 1, 4.0 * x[1]),
                    (1, 0, x[1]),
                    (1, 1, x[0]),
                ]
            } else {
                vec![]
            },
            capacitance: if jacobian {
                vec![
                    (0, 0, x[0]),
                    (0, 1, 0.9 * x[1].powi(2)),
                    (1, 0, x[1]),
                    (1, 1, x[0]),
                ]
            } else {
                vec![]
            },
        })
    }
}

#[test]
fn quasi_periodic_matrix_free_action_matches_coupled_physical_residual_derivatives() {
    let config = QuasiPeriodicSolveConfig::default();
    let mut work = workspace(&config);
    work.unknowns = 2;
    work.voltage_rows = vec![false, true];
    work.linear = work
        .grid
        .frequencies_hz()
        .iter()
        .map(|f| CoupledPolynomial.linear_entries(*f).unwrap())
        .collect();
    let entries = work.grid.len();
    let state = vec![0.2, 0.03, -0.02, 0.07, 0.01, -0.1, 0.02, 0.04, -0.08, 0.06];
    let sources = vec![vec![Complex64::ZERO; entries]; 2];
    let evaluation = work
        .evaluate(
            &mut CoupledPolynomial,
            &coordinates::decode(&state, entries),
            &sources,
            true,
            &NoAbort,
        )
        .unwrap();
    // Dense directions exercise both MNA rows and both quadratures together;
    // this oracle differentiates the physical residual, not assembled columns.
    for direction in [
        vec![1.0; state.len()],
        vec![0.2, -0.6, 0.5, -0.3, 0.7, 0.1, 0.4, -0.9, 0.8, -0.2],
    ] {
        let actual = work
            .jacobian_action(&evaluation, &direction, &NoAbort)
            .unwrap();
        let mut residuals = Vec::new();
        for step in [1e-6, -1e-6] {
            let trial: Vec<_> = state
                .iter()
                .zip(&direction)
                .map(|(x, v)| x + step * v)
                .collect();
            let value = work
                .evaluate(
                    &mut CoupledPolynomial,
                    &coordinates::decode(&trial, entries),
                    &sources,
                    false,
                    &NoAbort,
                )
                .unwrap();
            residuals.push(coordinates::encode(&value.residual));
        }
        for ((actual, plus), minus) in actual.iter().zip(&residuals[0]).zip(&residuals[1]) {
            let expected = -(plus - minus) / 2e-6;
            assert!(
                (actual - expected).abs() < 2e-8 * (1.0 + expected.abs()),
                "{actual:e} != {expected:e}"
            );
        }
    }
    let abort = crate::abort_signal::CountingAbort::new(4);
    assert!(matches!(
        work.jacobian_action(&evaluation, &state, &abort),
        Err(Error::Aborted)
    ));
    assert!(
        work.jacobian_action(&evaluation, &state[..9], &NoAbort)
            .is_err()
    );
}

struct SingularVarying;
impl Circuit for SingularVarying {
    fn unknowns(&self) -> usize {
        2
    }
    fn voltage_equation(&self, _: usize) -> bool {
        false
    }
    fn linear_entries(&self, _: Value) -> Result<Vec<LinearEntry>, Error> {
        Ok(vec![])
    }
    fn sample(&mut self, x: &[Value], jacobian: bool) -> Result<Sample, Error> {
        Ok(Sample {
            current: vec![(0, -x[0] * x[1]), (1, -x[0] * x[1])],
            conductance: if jacobian {
                vec![(0, 0, x[1]), (0, 1, x[0]), (1, 0, x[1]), (1, 1, x[0])]
            } else {
                vec![]
            },
            ..Default::default()
        })
    }
}
#[test]
fn qpss_krylov_refuses_singular_zero_residual_and_observes_cancellation() {
    let mut config = QuasiPeriodicSolveConfig::default();
    config.linear.method = QuasiPeriodicLinearMethod::Krylov;
    let mut work = workspace(&config);
    work.unknowns = 2;
    work.voltage_rows = vec![false; 2];
    work.linear = vec![SingularVarying.linear_entries(0.0).unwrap(); work.grid.len()];
    let mut seed = vec![vec![Complex64::ZERO; work.grid.len()]; 2];
    let tone = work.grid.index_of(&[1, 0]).unwrap();
    let conjugate = work.grid.len() - 1 - tone;
    seed[0][tone] = Complex64::new(0.5, 0.0);
    seed[0][conjugate] = Complex64::new(0.5, 0.0);
    let sources = vec![vec![Complex64::ZERO; work.grid.len()]; 2];
    let evaluation = work
        .evaluate(&mut SingularVarying, &seed, &sources, true, &NoAbort)
        .unwrap();
    assert_eq!(evaluation.merit, 0.0);
    // The condition estimate refuses it. Where a stalled solve leaves the
    // estimate undecided, the sparse factor refuses it when the budget holds
    // it, and the refusal stands when the budget does not.
    for value_limit in [work.value_limit, 0] {
        work.value_limit = value_limit;
        assert!(
            matches!(
                work.iterative_correction(&evaluation, &NoAbort),
                Err(Error::Numerical(reason)) if reason.contains("could not certify a nonsingular")
            ),
            "value limit {value_limit}"
        );
    }
    let abort = crate::abort_signal::CountingAbort::new(15);
    assert!(matches!(
        work.iterative_correction(&evaluation, &abort),
        Err(Error::Aborted)
    ));
    assert_eq!(abort.polls_after_abort(), 0);
}

#[test]
fn a_krylov_correction_stalled_on_its_floor_still_steps_and_a_far_miss_refuses() {
    use super::iterative::correction_is_usable;
    use crate::numerics::krylov::GmresOutcome;
    let outcome = |relative_residual: f64, converged: bool| GmresOutcome {
        solution: Vec::new(),
        iterations: 7,
        relative_residual,
        converged,
    };
    assert!(correction_is_usable(&outcome(9e-11, true), 1e-10));
    // A capacitor-clock lattice stopped here on one platform: Newton's own
    // residual test, not this solve's, decides convergence.
    assert!(correction_is_usable(&outcome(1.0687e-10, false), 1e-10));
    assert!(correction_is_usable(&outcome(9e-6, false), 1e-10));
    assert!(!correction_is_usable(&outcome(1.1e-5, false), 1e-10));
    assert!(!correction_is_usable(&outcome(0.5, false), 1e-10));
    assert!(!correction_is_usable(&outcome(f64::NAN, false), 1e-10));
}

/// Varying and constant conductances and capacitances over the test
/// lattice, beside a complex linear network and DC equations that read other
/// lines, at a zero residual.
fn coupled_evaluation(work: &mut Workspace<'_>) -> evaluation::Evaluation {
    work.unknowns = 2;
    work.voltage_rows = vec![false, true];
    work.linear = work
        .grid
        .frequencies_hz()
        .iter()
        .map(|f| CoupledPolynomial.linear_entries(*f).unwrap())
        .collect();
    let jacobian = (0..work.grid.sample_count())
        .map(|time| {
            let phases = work.grid.phases(time).unwrap();
            evaluation::JacobianSample {
                conductance: vec![
                    (0, 0, 1.0 + 0.2 * phases[0].cos()),
                    (0, 1, 0.5),
                    (1, 0, 0.3 * phases[1].sin()),
                    (1, 1, -1.0),
                ],
                capacitance: vec![(1, 0, 2e-3), (0, 0, 0.1 * (1.0 + 0.5 * phases[1].cos()))],
            }
        })
        .collect();
    evaluation::Evaluation {
        residual: vec![],
        charge: vec![],
        jacobian,
        origin: vec![
            (1, 0, 0, Complex64::new(0.4, 0.0)),
            (1, 1, 1, Complex64::new(-0.7, 0.2)),
            (0, 0, 2, Complex64::new(0.3, -0.6)),
            (0, 1, 2, Complex64::new(0.1, 0.0)),
        ],
        sizes: vec![],
        merit: 0.0,
    }
}

#[test]
fn qpss_transposed_jacobian_and_preconditioner_are_the_assembled_transposes() {
    let config = QuasiPeriodicSolveConfig::default();
    let mut work = workspace(&config);
    let evaluation = coupled_evaluation(&mut work);
    let size = 2 * work.grid.len();
    let divisors = vec![2.0, 0.25];
    let mut blocks = preconditioner::FrequencyBlocks::build(&work, &evaluation, &NoAbort).unwrap();
    assert!(!blocks.exact);
    let unit = |index: usize| {
        let mut vector = vec![0.0; size];
        vector[index] = 1.0;
        vector
    };
    let mut jacobian = Vec::new();
    let mut inverse = Vec::new();
    for column in 0..size {
        jacobian.push(work.jacobian_column(&evaluation, column, &NoAbort).unwrap());
        inverse.push(blocks.apply(&unit(column), &divisors, &NoAbort).unwrap());
    }
    for row in 0..size {
        let transposed = work
            .jacobian_transpose_action(&evaluation, &unit(row), &NoAbort)
            .unwrap();
        let transposed_inverse = blocks
            .apply_transpose(&unit(row), &divisors, &NoAbort)
            .unwrap();
        for column in 0..size {
            let (actual, expected) = (transposed[column], jacobian[column][row]);
            assert!(
                (actual - expected).abs() < 1e-13,
                "J^T[{column}][{row}] {actual:e} != {expected:e}"
            );
            let (actual, expected) = (transposed_inverse[column], inverse[column][row]);
            assert!(
                (actual - expected).abs() < 1e-13 * (1.0 + expected.abs()),
                "B^T[{column}][{row}] {actual:e} != {expected:e}"
            );
        }
    }
}

#[test]
fn qpss_condition_estimate_finds_the_largest_column() {
    let matrix = [[1.0, 0.0, 0.0], [0.0, 1.0, 7.0], [0.0, -2.0, 1.0]];
    let estimate = iterative::estimate_one_norm(3, &mut |x, transpose| {
        Ok((0..3)
            .map(|row| {
                (0..3)
                    .map(|column| {
                        let entry = if transpose {
                            matrix[column][row]
                        } else {
                            matrix[row][column]
                        };
                        entry * x[column]
                    })
                    .sum()
            })
            .collect())
    })
    .unwrap();
    assert_eq!(estimate, 8.0);
}

#[test]
fn qpss_krylov_certifies_a_nonsingular_varying_jacobian_by_estimate_without_the_factor() {
    let mut config = QuasiPeriodicSolveConfig::default();
    config.linear.method = QuasiPeriodicLinearMethod::Krylov;
    let mut work = workspace(&config);
    let evaluation = coupled_evaluation(&mut work);
    let size = 2 * work.grid.len();
    // No budget for the factor: the estimate alone decides.
    work.value_limit = 0;
    assert!(!work.direct_fits(&evaluation, &NoAbort).unwrap());
    let estimated = work.iterative_correction(&evaluation, &NoAbort).unwrap();
    assert_eq!(estimated, vec![0.0; size]);
}

#[test]
fn qpss_krylov_certificate_falls_back_to_the_factor_when_an_estimate_solve_misses_its_tolerance() {
    let mut config = QuasiPeriodicSolveConfig::default();
    config.linear.method = QuasiPeriodicLinearMethod::Krylov;
    // No GMRES solve meets a relative residual of 1e-300, so the first
    // solve of the condition estimate misses it and the estimate cannot
    // decide on this nonsingular operator.
    config.linear.relative_tolerance = 1e-300;
    let mut work = workspace(&config);
    let evaluation = coupled_evaluation(&mut work);
    let size = 2 * work.grid.len();
    assert!(work.direct_fits(&evaluation, &NoAbort).unwrap());
    let factored = work.iterative_correction(&evaluation, &NoAbort).unwrap();
    assert_eq!(factored, vec![0.0; size]);
    work.value_limit = 0;
    let refusal = work.iterative_correction(&evaluation, &NoAbort);
    assert!(
        matches!(
            &refusal,
            Err(Error::Numerical(reason))
                if reason.contains("could not certify a nonsingular")
                    && reason.contains("does not fit the result-value budget")
        ),
        "{refusal:?}"
    );
}

#[test]
fn qpss_constant_constraints_preserve_small_spectral_residuals() {
    let config = QuasiPeriodicSolveConfig::default();
    let mut work = workspace(&config);
    work.unknowns = 2;
    work.voltage_rows = vec![false, true];
    let entries = work.grid.len();
    let mut spectra = vec![vec![Complex64::ZERO; entries]; 2];
    for (k, frequency) in work.grid.frequencies_hz().iter().enumerate() {
        spectra[0][k] = Complex64::new(0.25, 0.0);
        spectra[1][k] =
            Complex64::new(0.0, std::f64::consts::TAU * frequency * 1e6) * spectra[0][k];
    }
    let jacobian = (0..work.grid.sample_count())
        .map(|time| {
            let phase = work.grid.phases(time).unwrap()[0];
            evaluation::JacobianSample {
                conductance: vec![(0, 0, 1.0 + 0.2 * phase.cos()), (1, 1, -1.0)],
                capacitance: vec![(1, 0, 1e6)],
            }
        })
        .collect();
    let mut evaluation = evaluation::Evaluation {
        residual: vec![],
        charge: vec![],
        jacobian,
        origin: vec![],
        sizes: vec![],
        merit: 0.0,
    };
    for reordered in [false, true] {
        if reordered {
            // Sparse derivative order may change; only truly invariant slots
            // can bypass projection. An extra zero term must also be harmless.
            evaluation.jacobian[1].conductance.reverse();
            evaluation.jacobian[1].conductance.push((0, 0, 0.0));
        }
        let result = work
            .jacobian_action(&evaluation, &coordinates::encode(&spectra), &NoAbort)
            .unwrap();
        let result = coordinates::decode(&result, entries);
        for (k, tuple) in work.grid.indices().iter().enumerate() {
            let mut expected = spectra[0][k];
            for offset in [-1, 1] {
                let mut neighbor = tuple.clone();
                neighbor[0] += offset;
                if let Some(index) = work.grid.index_of(&neighbor) {
                    expected += 0.1 * spectra[0][index];
                }
            }
            assert!((result[0][k] - expected).norm() < 1e-14);
            let tolerance = if reordered { 1e-8 } else { 1e-12 };
            assert!(
                result[1][k].norm() < tolerance,
                "constraint at {tuple:?}: {:?}",
                result[1][k]
            );
        }
    }
}

#[test]
fn qpss_direct_factor_is_budgeted_from_a_bound_on_the_assembled_jacobian() {
    let config = QuasiPeriodicSolveConfig::default();
    let mut work = workspace(&config);
    let evaluation = coupled_evaluation(&mut work);
    let assembled = work.jacobian_triplets(&evaluation, &NoAbort).unwrap().len();
    let estimate = work.structural_nonzeros(&evaluation, &NoAbort).unwrap();
    assert!(
        assembled <= estimate,
        "{assembled} entries over the estimate {estimate}"
    );
    work.value_limit = direct_values(estimate, 1);
    assert!(work.direct_fits(&evaluation, &NoAbort).unwrap());
    work.value_limit -= 1;
    assert!(!work.direct_fits(&evaluation, &NoAbort).unwrap());
}

#[test]
fn a_chosen_direct_solve_is_taken_past_the_auto_switch_and_holds_no_dense_budget() {
    let mut basis = QuasiPeriodicGridConfig::new(vec![1.0, std::f64::consts::SQRT_2], vec![16, 16]);
    basis.max_mixing_order = Some(16);
    let grid = Arc::new(
        QuasiPeriodicGrid::new_with_abort(basis, &ResourceLimits::default(), &NoAbort).unwrap(),
    );
    // One unknown on 545 grid points: past the point at which `Auto` takes
    // Krylov. A full solve of this size (a cubic shunt driven at DC) gives
    // 1.3413194066709104 on both backends, bit for bit, and
    // x - 0.1 x^3 = 1.1 holds to 2.4e-6. The direct solve's sparse factor is
    // budgeted from the derivative pattern once the devices are sampled, so
    // its preflight holds less than the Krylov blocks and basis do.
    assert_eq!(grid.len(), 545);
    let direct = QuasiPeriodicLinearConfig {
        method: QuasiPeriodicLinearMethod::Direct,
        ..QuasiPeriodicLinearConfig::default()
    };
    assert!(!direct.uses_krylov(grid.len()));
    let automatic = QuasiPeriodicLinearConfig::default();
    assert!(automatic.uses_krylov(grid.len()));
    let limits = ResourceLimits::default();
    let (base_values, _) = check_workload(1, &grid, &direct, &limits)
        .expect("a chosen direct solve is taken at any size");
    let (krylov, _) = check_workload(1, &grid, &automatic, &limits).unwrap();
    assert!(base_values < krylov, "{base_values} >= {krylov}");
}
