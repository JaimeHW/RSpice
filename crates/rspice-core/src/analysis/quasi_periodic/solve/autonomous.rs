//! One unknown tone frequency and a Fourier phase condition on a real torus.
use super::evaluation::Evaluation;
use super::iterative::{correction_is_usable, real};
use super::*;
use crate::analysis::quasi_periodic::{check_abort, finite};
use crate::solver::{SolverError, StaticMatrix};

mod bordered;
use bordered::BorderedBlocks;

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuasiPeriodicAutonomousConfig {
    /// Zero-based independent frequency to solve; the other clocks stay fixed.
    pub tone: usize,
    /// Physical MNA coordinate observed by the phase condition.
    pub phase_coordinate: usize,
    /// Retained mixing tuple whose imaginary coefficient is pinned to zero.
    pub phase_tuple: Vec<i32>,
    /// Minimum peak amplitude of this Fourier component, in coordinate units.
    pub minimum_amplitude: Value,
    /// Bound each accepted frequency ratio and its reciprocal by 1 + this value.
    pub max_relative_frequency_step: Value,
}

impl QuasiPeriodicAutonomousConfig {
    pub(crate) fn phase_index(
        &self,
        grid: &QuasiPeriodicGrid,
        unknowns: usize,
    ) -> Result<usize, Error> {
        if self.tone >= grid.config().frequencies_hz.len()
            || self.phase_coordinate >= unknowns
            || self.phase_tuple.len() != grid.config().frequencies_hz.len()
            || self.phase_tuple[self.tone] == 0
            || !self.minimum_amplitude.is_finite()
            || self.minimum_amplitude <= 0.0
            || !self.max_relative_frequency_step.is_finite()
            || self.max_relative_frequency_step <= 0.0
            || self.max_relative_frequency_step > 1.0
        {
            return Err(Error::InvalidConfig(
                "invalid autonomous tone, phase coordinate, amplitude or frequency-step limit"
                    .into(),
            ));
        }
        grid.index_of(&self.phase_tuple)
            .filter(|&index| index != grid.dc_index())
            .ok_or_else(|| {
                Error::InvalidConfig("the oscillator phase tuple is not retained".into())
            })
    }
}

fn phase_column(
    config: &QuasiPeriodicAutonomousConfig,
    grid: &QuasiPeriodicGrid,
    index: usize,
) -> (usize, Value) {
    let dc = grid.dc_index();
    let positive = index.max(grid.len() - 1 - index);
    (
        config.phase_coordinate * grid.len() + 2 * (positive - dc),
        if index > dc { 1.0 } else { -1.0 },
    )
}

impl Workspace<'_> {
    /// d(F + dQ/dt)/d(log f_free). Charge is differentiated symbolically, so
    /// large cancelling static terms do not contaminate the frequency column.
    fn frequency_column(
        &self,
        circuit: &impl Circuit,
        evaluation: &Evaluation,
        spectra: &[Vec<Complex64>],
        tone: usize,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, Error> {
        let mut column = vec![vec![Complex64::ZERO; self.grid.len()]; self.unknowns];
        for (k, tuple) in self.grid.indices().iter().enumerate() {
            check_abort(abort)?;
            let rate = tuple[tone] as Value * self.grid.config().frequencies_hz[tone];
            if rate == 0.0 {
                continue;
            }
            for (row, output) in column.iter_mut().enumerate() {
                output[k] =
                    -Complex64::new(0.0, std::f64::consts::TAU * rate) * evaluation.charge[row][k];
            }
            for (row, col, derivative) in
                circuit.linear_frequency_derivative(self.grid.frequencies_hz()[k])?
            {
                if row >= self.unknowns || col >= self.unknowns || !finite(derivative) {
                    return Err(Error::InvalidCircuit(
                        "invalid autonomous frequency derivative".into(),
                    ));
                }
                column[row][k] += rate * derivative * spectra[col][k];
            }
        }
        if column.iter().flatten().any(|value| !finite(*value)) {
            return Err(Error::Numerical(
                "autonomous frequency column overflowed".into(),
            ));
        }
        Ok(coordinates::encode(&column))
    }

    fn bordered_action(
        &mut self,
        evaluation: &Evaluation,
        frequency: &[Value],
        phase: (usize, Value),
        direction: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, Error> {
        let size = frequency.len();
        let mut result = self.jacobian_action(evaluation, &direction[..size], abort)?;
        for (value, derivative) in result.iter_mut().zip(frequency) {
            *value += derivative * direction[size];
        }
        result.push(phase.1 * direction[phase.0]);
        Ok(result)
    }

    /// The transpose of [`Self::bordered_action`]: [J^T p^T; f^T 0].
    fn bordered_transpose_action(
        &mut self,
        evaluation: &Evaluation,
        frequency: &[Value],
        phase: (usize, Value),
        direction: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, Error> {
        let size = frequency.len();
        let mut result = self.jacobian_transpose_action(evaluation, &direction[..size], abort)?;
        result[phase.0] += phase.1 * direction[size];
        result.push(
            frequency
                .iter()
                .zip(&direction[..size])
                .map(|(f, d)| f * d)
                .sum(),
        );
        Ok(result)
    }

    /// Every column of the bordered operator, its diagonal always stored.
    fn bordered_triplets(
        &mut self,
        evaluation: &Evaluation,
        frequency: &[Value],
        phase: (usize, Value),
        abort: &dyn AbortSignal,
    ) -> Result<Vec<JacobianEntry>, Error> {
        let size = frequency.len() + 1;
        let mut triplets = Vec::new();
        let mut direction = vec![0.0; size];
        for col in 0..size {
            direction[col] = 1.0;
            let values = self.bordered_action(evaluation, frequency, phase, &direction, abort)?;
            direction[col] = 0.0;
            triplets.extend(values.into_iter().enumerate().filter_map(|(row, value)| {
                (row == col || value != 0.0).then_some((row, col, value))
            }));
        }
        Ok(triplets)
    }

    /// Budget the bordered sparse factor beside the workspace and probe that
    /// this machine can reserve it: the frequency column and the phase row
    /// border the Jacobian.
    fn reserve_bordered_direct(
        &self,
        evaluation: &Evaluation,
        size: usize,
        abort: &dyn AbortSignal,
    ) -> Result<(), Error> {
        let nonzeros = self
            .structural_nonzeros(evaluation, abort)?
            .saturating_add(size.saturating_mul(2));
        let values = direct_values(nonzeros, 1);
        self.budget(values)?;
        crate::analysis::confirm_working_values("quasi-periodic sparse factor", values)?;
        Ok(())
    }

    fn bordered_correction(
        &mut self,
        evaluation: &Evaluation,
        frequency: &[Value],
        phase: (usize, Value),
        phase_residual: Value,
        certify: bool,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, Error> {
        let size = frequency.len() + 1;
        let mut rhs = coordinates::encode(&evaluation.residual);
        rhs.push(-phase_residual);
        if !self.config.linear.uses_krylov(size) {
            self.reserve_bordered_direct(evaluation, size, abort)?;
            let triplets = self.bordered_triplets(evaluation, frequency, phase, abort)?;
            let mut matrix = StaticMatrix::from_triplets(size, size, &triplets)?;
            drop(triplets);
            let result = match matrix.solve(&rhs) {
                // The sparse bordered factorization can lose accuracy for a
                // near-neutral oscillator mode. Keep the extended-precision
                // fallback bounded while covering moderate QP lattices.
                Err(SolverError::InaccurateSolution(_)) if size <= MAX_EXTENDED_UNKNOWNS => {
                    self.budget(extended_values(size))?;
                    matrix.solve_dense_extended(&rhs)?
                }
                other => other?,
            };
            check_abort(abort)?;
            return Ok(result);
        }
        let row_divisors = self.equation_divisors(evaluation, abort)?;
        let mut divisors = (0..frequency.len())
            .map(|i| row_divisors[i / self.grid.len()].max(frequency[i].abs()))
            .collect::<Vec<_>>();
        divisors.push(1.0);
        let mut blocks = BorderedBlocks::build(self, evaluation, frequency, phase, abort)?;
        if certify {
            self.certify_bordered(evaluation, frequency, phase, &mut blocks, &divisors, abort)?;
            return Ok(vec![0.0; size]);
        }
        for (value, divisor) in rhs.iter_mut().zip(&divisors) {
            *value /= divisor;
        }
        let outcome = self.bordered_gmres(
            evaluation,
            frequency,
            phase,
            &mut blocks,
            &divisors,
            &rhs,
            false,
            abort,
        )?;
        if !correction_is_usable(&outcome, self.config.linear.relative_tolerance) {
            return Err(Error::Numerical(format!(
                "autonomous QPSS Krylov solve did not converge after {} steps (relative residual {:e}); increase restart vectors or cycles, or use the direct solver for small systems",
                outcome.iterations, outcome.relative_residual
            )));
        }
        real(&outcome.solution)
    }
}

fn workspace<'a>(
    circuit: &impl Circuit,
    grid: Arc<QuasiPeriodicGrid>,
    config: &'a QuasiPeriodicSolveConfig,
    limits: &ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Workspace<'a>, Error> {
    let unknowns = circuit.unknowns();
    let size = unknowns.saturating_mul(grid.len()).saturating_add(1);
    ResourceLimitError::ensure(
        ResourceKind::MatrixUnknowns,
        size,
        limits.max_matrix_unknowns,
    )?;
    // Select and budget the backend for the bordered size, including its
    // frequency unknown. Auto can cross the direct cutoff at this extra row.
    let mut linear = config.linear.clone();
    linear.method = if linear.uses_krylov(size) {
        QuasiPeriodicLinearMethod::Krylov
    } else {
        QuasiPeriodicLinearMethod::Direct
    };
    let (base_values, value_limit) = check_workload(unknowns, &grid, &linear, limits)?;
    let mut work = Workspace {
        transform: QuasiPeriodicTransform::new_with_abort(grid.clone(), abort)?,
        grid,
        config,
        unknowns,
        linear: Vec::new(),
        voltage_rows: (0..unknowns)
            .map(|row| circuit.voltage_equation(row))
            .collect(),
        base_values: base_values.saturating_add(size.saturating_mul(64)),
        value_limit,
    };
    work.budget(0)?;
    for &frequency in work.grid.frequencies_hz() {
        check_abort(abort)?;
        let entries = circuit.linear_entries(frequency)?;
        if entries
            .iter()
            .any(|&(r, c, v)| r >= unknowns || c >= unknowns || !finite(v))
        {
            return Err(Error::InvalidCircuit(
                "invalid autonomous linear network".into(),
            ));
        }
        work.base_values = work
            .base_values
            .saturating_add(entries.len().saturating_mul(4));
        work.budget(0)?;
        work.linear.push(entries);
    }
    Ok(work)
}

#[expect(
    clippy::too_many_arguments,
    reason = "the autonomous solve keeps its numerical inputs explicit"
)]
pub(crate) fn solve_autonomous_with_abort(
    circuit: &mut impl Circuit,
    grid: Arc<QuasiPeriodicGrid>,
    config: &QuasiPeriodicSolveConfig,
    oscillator: &QuasiPeriodicAutonomousConfig,
    sources: &[Vec<Complex64>],
    seed: &[Vec<Complex64>],
    limits: &ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<QuasiPeriodicSolution, Error> {
    check_abort(abort)?;
    config.validate()?;
    let index = oscillator.phase_index(&grid, circuit.unknowns())?;
    coordinates::validate(sources, circuit.unknowns(), &grid, "source", abort)?;
    coordinates::validate(seed, circuit.unknowns(), &grid, "oscillator seed", abort)?;
    if sources.iter().any(|row| {
        row.iter()
            .zip(grid.indices())
            .any(|(value, tuple)| tuple[oscillator.tone] != 0 && *value != Complex64::ZERO)
    }) {
        return Err(Error::InvalidConfig(
            "the autonomous tone cannot be independently driven".into(),
        ));
    }
    if 2.0 * seed[oscillator.phase_coordinate][index].norm() < oscillator.minimum_amplitude {
        return Err(Error::InvalidConfig(
            "oscillator seed has insufficient phase-reference amplitude".into(),
        ));
    }
    let phase = phase_column(oscillator, &grid, index);
    let mut spectra = seed.to_vec();
    let mut work = workspace(circuit, grid, config, limits, abort)?;
    for iterations in 0..=config.max_iterations {
        check_abort(abort)?;
        let evaluation = work.evaluate(circuit, &spectra, sources, true, abort)?;
        let phase_residual = spectra[oscillator.phase_coordinate][index].im;
        let phase_scale = config.voltage_absolute_tolerance
            + config.relative_tolerance * spectra[oscillator.phase_coordinate][index].norm();
        let merit = evaluation.merit.max(phase_residual.abs() / phase_scale);
        let frequency =
            work.frequency_column(circuit, &evaluation, &spectra, oscillator.tone, abort)?;
        let correction = work.bordered_correction(
            &evaluation,
            &frequency,
            phase,
            phase_residual,
            merit <= 1.0,
            abort,
        )?;
        if merit <= 1.0 {
            if 2.0 * spectra[oscillator.phase_coordinate][index].norm()
                < oscillator.minimum_amplitude
            {
                return Err(Error::InvalidCircuit(
                    "autonomous QPSS converged to a non-oscillating state".into(),
                ));
            }
            return Ok(QuasiPeriodicSolution {
                grid: work.grid,
                spectra,
                iterations,
                normalized_residual: merit,
            });
        }
        if iterations == config.max_iterations {
            return Err(Error::ConvergenceFailed { iterations, merit });
        }
        let state = coordinates::encode(&spectra);
        let df = correction[state.len()];
        let mut damping = if df == 0.0 {
            1.0
        } else {
            ((1.0 + oscillator.max_relative_frequency_step).ln() / df.abs()).min(1.0)
        };
        let mut accepted = None;
        for _ in 0..=config.max_backtracks {
            check_abort(abort)?;
            let candidate = coordinates::decode(
                &state
                    .iter()
                    .zip(&correction)
                    .map(|(x, dx)| x + damping * dx)
                    .collect::<Vec<_>>(),
                work.grid.len(),
            );
            let mut basis = work.grid.config().clone();
            basis.frequencies_hz[oscillator.tone] *= (damping * df).exp();
            if candidate.iter().flatten().all(|v| finite(*v))
                && basis.frequencies_hz[oscillator.tone].is_finite()
            {
                let grid = Arc::new(QuasiPeriodicGrid::new_with_abort(basis, limits, abort)?);
                let mut trial = workspace(circuit, grid, config, limits, abort)?;
                match trial.evaluate(circuit, &candidate, sources, false, abort) {
                    Ok(value) => {
                        let phase_merit = candidate[oscillator.phase_coordinate][index].im.abs()
                            / (config.voltage_absolute_tolerance
                                + config.relative_tolerance
                                    * candidate[oscillator.phase_coordinate][index].norm());
                        let next = value.merit.max(phase_merit);
                        if next <= 1.0 || next < merit {
                            accepted = Some((candidate, trial));
                            break;
                        }
                    }
                    Err(Error::Numerical(_)) => {}
                    Err(error) => return Err(error),
                }
            }
            damping *= 0.5;
        }
        (spectra, work) = accepted.ok_or(Error::ConvergenceFailed { iterations, merit })?;
    }
    unreachable!("bounded autonomous iteration exits with a certificate or error")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::NoAbort;
    use crate::analysis::quasi_periodic::{QuasiPeriodicGridConfig, QuasiPeriodicSampling};
    use std::f64::consts::{SQRT_2, TAU};

    struct ModulatedOscillator {
        linear_charge: bool,
        floating: bool,
        /// Two more nodes joined only to each other by a unit conductance:
        /// a floating pair whose common voltage nothing sets.
        pair: bool,
    }
    impl Circuit for ModulatedOscillator {
        fn unknowns(&self) -> usize {
            2 + usize::from(self.floating) + 2 * usize::from(self.pair)
        }
        fn voltage_equation(&self, _: usize) -> bool {
            false
        }
        fn linear_entries(&self, frequency: Value) -> Result<Vec<LinearEntry>, Error> {
            Ok(if self.linear_charge {
                vec![
                    (0, 0, Complex64::new(0.0, TAU * frequency)),
                    (1, 1, Complex64::new(0.0, TAU * frequency)),
                ]
            } else {
                vec![]
            })
        }
        fn linear_frequency_derivative(&self, _: Value) -> Result<Vec<LinearEntry>, Error> {
            Ok(if self.linear_charge {
                vec![
                    (0, 0, Complex64::new(0.0, TAU)),
                    (1, 1, Complex64::new(0.0, TAU)),
                ]
            } else {
                vec![]
            })
        }
        fn sample(&mut self, state: &[Value], jacobian: bool) -> Result<Sample, Error> {
            self.sample_at_phases(state, &[0.0, 0.0], jacobian)
        }
        fn sample_at_phases(
            &mut self,
            state: &[Value],
            phases: &[Value],
            jacobian: bool,
        ) -> Result<Sample, Error> {
            let (x, y) = (state[0], state[1]);
            let radial = 1.0 - x * x - y * y;
            let omega = 1.0 + 0.1 * SQRT_2 * phases[1].cos();
            let mut sample = Sample {
                current: vec![(0, radial * x - omega * y), (1, radial * y + omega * x)],
                charge: if self.linear_charge {
                    vec![]
                } else {
                    vec![(0, -x), (1, -y)]
                },
                conductance: if jacobian {
                    vec![
                        (0, 0, -radial + 2.0 * x * x),
                        (0, 1, 2.0 * x * y + omega),
                        (1, 0, 2.0 * x * y - omega),
                        (1, 1, -radial + 2.0 * y * y),
                    ]
                } else {
                    vec![]
                },
                capacitance: if jacobian && !self.linear_charge {
                    vec![(0, 0, 1.0), (1, 1, 1.0)]
                } else {
                    vec![]
                },
            };
            if self.pair {
                let (a, b) = (self.unknowns() - 2, self.unknowns() - 1);
                let difference = state[a] - state[b];
                sample.current.extend([(a, -difference), (b, difference)]);
                if jacobian {
                    sample.conductance.extend([
                        (a, a, 1.0),
                        (a, b, -1.0),
                        (b, a, -1.0),
                        (b, b, 1.0),
                    ]);
                }
            }
            Ok(sample)
        }
    }

    #[test]
    fn autonomous_qpss_solves_unknown_frequency_and_modulated_torus() {
        for method in [
            QuasiPeriodicLinearMethod::Direct,
            QuasiPeriodicLinearMethod::Krylov,
        ] {
            let mut basis = QuasiPeriodicGridConfig::new(vec![1.2 / TAU, SQRT_2 / TAU], vec![2, 3]);
            basis.sampling = QuasiPeriodicSampling::Exact(vec![13, 25]);
            let limits = ResourceLimits::default();
            let grid =
                Arc::new(QuasiPeriodicGrid::new_with_abort(basis, &limits, &NoAbort).unwrap());
            let oscillator = QuasiPeriodicAutonomousConfig {
                tone: 0,
                phase_coordinate: 0,
                phase_tuple: vec![1, 0],
                minimum_amplitude: 0.01,
                max_relative_frequency_step: 0.2,
            };
            let mut seed = vec![vec![Complex64::ZERO; grid.len()]; 2];
            let k = grid.index_of(&[1, 0]).unwrap();
            seed[0][k] = Complex64::from_polar(0.4, 0.2);
            seed[1][k] = Complex64::new(0.0, -1.0) * seed[0][k];
            for row in &mut seed {
                row[grid.len() - 1 - k] = row[k].conj();
            }
            let sources = vec![vec![Complex64::ZERO; grid.len()]; 2];
            let mut config = QuasiPeriodicSolveConfig {
                relative_tolerance: 1e-8,
                ..Default::default()
            };
            config.linear.method = method;
            config.linear.restart = 64;
            config.linear.max_cycles = 40;
            let mut circuit = ModulatedOscillator {
                linear_charge: method == QuasiPeriodicLinearMethod::Krylov,
                floating: false,
                pair: false,
            };
            let solution = solve_autonomous_with_abort(
                &mut circuit,
                grid.clone(),
                &config,
                &oscillator,
                &sources,
                &seed,
                &limits,
                &NoAbort,
            )
            .unwrap();
            assert!((solution.grid().config().frequencies_hz[0] - 1.0 / TAU).abs() < 1e-8);
            assert_eq!(solution.grid().config().frequencies_hz[1], SQRT_2 / TAU);
            assert!(solution.normalized_residual() <= 1.0);
            let mut transform =
                QuasiPeriodicTransform::new_with_abort(solution.grid().clone(), &NoAbort).unwrap();
            let x = transform
                .to_real_samples_with_abort(&solution.spectra()[0], &NoAbort)
                .unwrap();
            let y = transform
                .to_real_samples_with_abort(&solution.spectra()[1], &NoAbort)
                .unwrap();
            for point in 0..grid.sample_count() {
                let phases = grid.phases(point).unwrap();
                let angle = phases[0] + 0.1 * phases[1].sin();
                assert!(
                    (x[point] - angle.cos()).abs() < 1e-5,
                    "{method:?} x at {point}"
                );
                assert!(
                    (y[point] - angle.sin()).abs() < 1e-5,
                    "{method:?} y at {point}"
                );
            }
            // Neither a zero seed nor a driven free tone is an oscillator.
            assert!(
                solve_autonomous_with_abort(
                    &mut circuit,
                    grid.clone(),
                    &config,
                    &oscillator,
                    &sources,
                    &sources,
                    &limits,
                    &NoAbort
                )
                .is_err()
            );
            let mut driven = sources.clone();
            driven[0][k] = Complex64::new(0.1, 0.0);
            driven[0][grid.len() - 1 - k] = driven[0][k];
            assert!(
                solve_autonomous_with_abort(
                    &mut circuit,
                    grid.clone(),
                    &config,
                    &oscillator,
                    &driven,
                    &seed,
                    &limits,
                    &NoAbort
                )
                .is_err()
            );
            circuit.floating = true;
            let mut floating_seed = solution.spectra().to_vec();
            floating_seed.push(vec![Complex64::ZERO; grid.len()]);
            let mut floating_sources = sources.clone();
            floating_sources.push(vec![Complex64::ZERO; grid.len()]);
            assert!(
                solve_autonomous_with_abort(
                    &mut circuit,
                    solution.grid().clone(),
                    &config,
                    &oscillator,
                    &floating_sources,
                    &floating_seed,
                    &limits,
                    &NoAbort
                )
                .is_err()
            );
        }
    }

    /// The modulated torus solved on the Krylov route at default linear
    /// settings, and its oscillator.
    fn krylov_torus(
        config: &QuasiPeriodicSolveConfig,
    ) -> (QuasiPeriodicSolution, QuasiPeriodicAutonomousConfig) {
        let mut basis = QuasiPeriodicGridConfig::new(vec![1.2 / TAU, SQRT_2 / TAU], vec![2, 3]);
        basis.sampling = QuasiPeriodicSampling::Exact(vec![13, 25]);
        let limits = ResourceLimits::default();
        let grid = Arc::new(QuasiPeriodicGrid::new_with_abort(basis, &limits, &NoAbort).unwrap());
        let oscillator = QuasiPeriodicAutonomousConfig {
            tone: 0,
            phase_coordinate: 0,
            phase_tuple: vec![1, 0],
            minimum_amplitude: 0.01,
            max_relative_frequency_step: 0.2,
        };
        let k = grid.index_of(&[1, 0]).unwrap();
        let mut seed = vec![vec![Complex64::ZERO; grid.len()]; 2];
        seed[0][k] = Complex64::from_polar(0.4, 0.2);
        seed[1][k] = Complex64::new(0.0, -1.0) * seed[0][k];
        for row in &mut seed {
            row[grid.len() - 1 - k] = row[k].conj();
        }
        let sources = vec![vec![Complex64::ZERO; grid.len()]; 2];
        let mut circuit = ModulatedOscillator {
            linear_charge: true,
            floating: false,
            pair: false,
        };
        let solution = solve_autonomous_with_abort(
            &mut circuit,
            grid,
            config,
            &oscillator,
            &sources,
            &seed,
            &limits,
            &NoAbort,
        )
        .unwrap();
        (solution, oscillator)
    }

    /// The correction a converged iteration asks of `work` for `circuit` at
    /// `spectra`: the bordered certificate, on the Krylov route.
    fn certify_at(
        work: &mut Workspace<'_>,
        circuit: &mut ModulatedOscillator,
        spectra: &[Vec<Complex64>],
        oscillator: &QuasiPeriodicAutonomousConfig,
    ) -> Result<Vec<Value>, Error> {
        let sources = vec![vec![Complex64::ZERO; work.grid.len()]; circuit.unknowns()];
        let evaluation = work.evaluate(circuit, spectra, &sources, true, &NoAbort)?;
        let index = oscillator.phase_index(&work.grid, circuit.unknowns())?;
        let phase = phase_column(oscillator, &work.grid, index);
        let frequency =
            work.frequency_column(circuit, &evaluation, spectra, oscillator.tone, &NoAbort)?;
        work.bordered_correction(
            &evaluation,
            &frequency,
            phase,
            spectra[oscillator.phase_coordinate][index].im,
            true,
            &NoAbort,
        )
    }

    /// Two floating nodes joined by a conductance leave the Jacobian a
    /// second free direction, their common voltage, beside the oscillator's
    /// phase. The phase row pins only one, so the bordered operator is
    /// singular, and the Krylov route refuses it by its certificate where
    /// the oscillator alone is certified.
    #[test]
    fn autonomous_krylov_certificate_refuses_a_second_free_direction() {
        let mut config = QuasiPeriodicSolveConfig {
            relative_tolerance: 1e-8,
            ..Default::default()
        };
        config.linear.method = QuasiPeriodicLinearMethod::Krylov;
        let (solution, oscillator) = krylov_torus(&config);
        let limits = ResourceLimits::default();
        for pair in [false, true] {
            let mut circuit = ModulatedOscillator {
                linear_charge: true,
                floating: false,
                pair,
            };
            let mut spectra = solution.spectra().to_vec();
            spectra.resize(
                circuit.unknowns(),
                vec![Complex64::ZERO; solution.grid().len()],
            );
            let mut work = workspace(
                &circuit,
                solution.grid().clone(),
                &config,
                &limits,
                &NoAbort,
            )
            .unwrap();
            let outcome = certify_at(&mut work, &mut circuit, &spectra, &oscillator);
            if pair {
                assert!(
                    matches!(
                        &outcome,
                        Err(Error::Numerical(reason))
                            if reason.contains("could not certify a nonsingular phase/frequency system")
                    ),
                    "{outcome:?}"
                );
            } else {
                assert_eq!(outcome.unwrap(), vec![0.0; 2 * solution.grid().len() + 1]);
            }
        }
    }

    /// The condition estimate certifies the converged bordered operator
    /// without its sparse factor. No GMRES solve meets a relative residual
    /// of 1e-300, so then the estimate cannot decide, and the factor decides
    /// when it fits the budget; the refusal names the budget when it does
    /// not.
    #[test]
    fn autonomous_krylov_certificate_falls_back_to_the_factor_when_an_estimate_solve_misses() {
        let mut config = QuasiPeriodicSolveConfig {
            relative_tolerance: 1e-8,
            ..Default::default()
        };
        config.linear.method = QuasiPeriodicLinearMethod::Krylov;
        let (solution, oscillator) = krylov_torus(&config);
        let mut tight = config.clone();
        tight.linear.relative_tolerance = 1e-300;
        let limits = ResourceLimits::default();
        let size = 2 * solution.grid().len() + 1;
        let mut circuit = ModulatedOscillator {
            linear_charge: true,
            floating: false,
            pair: false,
        };
        for (settings, short, certified) in [
            (&config, true, true),
            (&tight, false, true),
            (&tight, true, false),
        ] {
            let mut work = workspace(
                &circuit,
                solution.grid().clone(),
                settings,
                &limits,
                &NoAbort,
            )
            .unwrap();
            if short {
                // One value short of the bordered sparse factor.
                let sources = vec![vec![Complex64::ZERO; work.grid.len()]; 2];
                let evaluation = work
                    .evaluate(&mut circuit, solution.spectra(), &sources, true, &NoAbort)
                    .unwrap();
                let nonzeros = work.structural_nonzeros(&evaluation, &NoAbort).unwrap();
                work.value_limit = work.base_values + direct_values(nonzeros + 2 * size, 1) - 1;
            }
            let outcome = certify_at(&mut work, &mut circuit, solution.spectra(), &oscillator);
            if certified {
                assert_eq!(outcome.unwrap(), vec![0.0; size]);
            } else {
                assert!(
                    matches!(
                        &outcome,
                        Err(Error::Numerical(reason))
                            if reason.contains("could not certify a nonsingular phase/frequency system")
                                && reason.contains("does not fit the result-value budget")
                    ),
                    "{outcome:?}"
                );
            }
        }
    }
}
