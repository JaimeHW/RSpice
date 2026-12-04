//! Autonomous response with an explicit phase integrator.
//!
//! For t = dx/dtheta_free and r = A(0)t, qualify r, then preserve the neutral
//! mode of A(f) - r p, where p t = 1. Solve [A(f) q; p 0] [z; beta] = [b; 0]
//! with q = (A(f)-A(0))t/(j 2 pi f). The physical response is z+t beta/(j 2 pi f).
//! Keeping the divided difference analytic avoids losing phase diffusion when
//! the offset is smaller than one ulp of a carrier. Adjoint RHS transformation
//! gives exactly the same transfer for arbitrary complex sources/observations.
use super::*;
use crate::numerics::krylov::{GmresError, GmresOutcome, try_gmres_with_abort};
use crate::solver::SolverError;

mod certificate;
#[cfg(test)]
mod tests;

pub(super) struct PhaseTangent {
    tangent: Vec<Complex64>,
    dual: Vec<Complex64>,
    charge: Vec<Complex64>,
    /// The offset, and its translated frequencies, whose Krylov bordered
    /// operator was last certified.
    certified: Option<(Value, Vec<Value>)>,
}

impl Linearization {
    pub(crate) fn prepare_autonomous(
        &mut self,
        circuit: &impl Circuit,
        orbit: &[Vec<Complex64>],
        tone: usize,
        tolerance: Value,
        limits: &ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<(), Error> {
        check_abort(abort)?;
        if tone >= self.grid.dimensions().len()
            || !tolerance.is_finite()
            || tolerance <= 0.0
            || tolerance >= 1.0
            || orbit.len() != self.unknowns
            || orbit.iter().any(|row| row.len() != self.grid.len())
        {
            return Err(Error::InvalidConfig(
                "invalid autonomous response phase coordinates or tolerance".into(),
            ));
        }
        let (old, _) = super::super::solve::check_workload(
            self.unknowns,
            &self.grid,
            &self.config.linear,
            limits,
        )?;
        let (bordered, _) = super::super::solve::check_bordered_workload(
            self.unknowns,
            &self.grid,
            &self.config.linear,
            limits,
            1,
        )?;
        let size = self.unknowns * self.grid.len();
        let budget = self
            .base_values
            .saturating_add(bordered.saturating_sub(old))
            .saturating_add(size.saturating_add(1).saturating_mul(64));
        ResourceLimitError::ensure(ResourceKind::ResultValues, budget, self.value_limit)?;
        let mut tangent: Vec<_> = orbit
            .iter()
            .flat_map(|row| {
                row.iter()
                    .zip(self.grid.indices())
                    .map(|(x, tuple)| Complex64::new(0.0, tuple[tone] as Value) * x)
            })
            .collect();
        let scale = tangent.iter().map(|v| v.norm()).fold(0.0_f64, Value::max);
        if !scale.is_finite() || scale == 0.0 {
            return Err(Error::InvalidConfig(
                "autonomous response requires a nonzero finite phase tangent".into(),
            ));
        }
        tangent.iter_mut().for_each(|v| *v /= scale);
        let norm: Value = tangent.iter().map(|v| v.norm_sqr()).sum();
        let dual = tangent.iter().map(|v| v.conj() / norm).collect();
        // The sum of retained coefficient magnitudes bounds the waveform of
        // each coordinate, including zeros caused by symmetry in a single bin.
        let scales: Vec<Value> = tangent
            .chunks_exact(self.grid.len())
            .map(|row| row.iter().map(|v| v.norm()).sum())
            .collect();
        let frequencies = self.grid.frequencies_hz().to_vec();
        let mut retained = budget;
        let linear = frequencies
            .iter()
            .map(|&f| {
                check_abort(abort)?;
                let entries = circuit.small_signal_entries(f)?;
                retained = retained.saturating_add(entries.len().saturating_mul(4));
                ResourceLimitError::ensure(ResourceKind::ResultValues, retained, self.value_limit)?;
                if entries
                    .iter()
                    .any(|&(r, c, v)| r >= self.unknowns || c >= self.unknowns || !finite(v))
                {
                    return Err(Error::InvalidCircuit(
                        "invalid autonomous response linear entry".into(),
                    ));
                }
                Ok(entries)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let orientation = self.orientation;
        self.orientation = Orientation::Forward;
        let defect = self.apply(&frequencies, &linear, &tangent, abort);
        self.orientation = orientation;
        let defect = defect?;
        let mut g = vec![0.0_f64; self.unknowns];
        let mut c = g.clone();
        for sample in &self.derivatives {
            check_abort(abort)?;
            for (terms, bound) in [(&sample.conductance, &mut g), (&sample.capacitance, &mut c)] {
                let mut sums = vec![0.0; self.unknowns];
                for &(row, col, v) in terms {
                    sums[row] += v.abs() * scales[col];
                }
                for (maximum, sum) in bound.iter_mut().zip(sums) {
                    *maximum = maximum.max(sum);
                }
            }
        }
        for (terms, bound) in [
            (&self.stationary.conductance, &mut g),
            (&self.stationary.capacitance, &mut c),
        ] {
            for &(row, col, v) in terms {
                bound[row] += v.abs() * scales[col];
            }
        }
        for (k, &f) in frequencies.iter().enumerate() {
            let mut bounds: Vec<_> = g
                .iter()
                .zip(&c)
                .map(|(g, c)| g + std::f64::consts::TAU * f.abs() * c)
                .collect();
            for &(row, col, v) in &linear[k] {
                bounds[row] += v.norm() * scales[col];
            }
            for (row, bound) in bounds.into_iter().enumerate() {
                if !bound.is_finite()
                    || defect[row * self.grid.len() + k].norm()
                        > (tolerance + 1024.0 * Value::EPSILON) * bound
                {
                    return Err(Error::Numerical("autonomous QP phase tangent is unresolved; refine the QPSS tolerance, harmonics or sampling".into()));
                }
            }
        }
        let charge = self.phase_charge(&tangent, abort)?;
        if charge.iter().any(|v| !finite(*v)) {
            return Err(Error::Numerical(
                "autonomous phase charge overflowed".into(),
            ));
        }
        self.phase = Some(PhaseTangent {
            tangent,
            dual,
            charge,
            certified: None,
        });
        self.base_values = budget;
        Ok(())
    }

    fn phase_charge(
        &mut self,
        tangent: &[Complex64],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Complex64>, Error> {
        let waves = tangent
            .chunks_exact(self.grid.len())
            .map(|row| self.transform.to_samples_with_abort(row, abort))
            .collect::<Result<Vec<_>, _>>()?;
        let mut charge = vec![vec![Complex64::ZERO; self.grid.sample_count()]; self.unknowns];
        for (time, sample) in self.derivatives.iter().enumerate() {
            check_abort(abort)?;
            for &(row, col, v) in &sample.capacitance {
                charge[row][time] += v * waves[col][time];
            }
        }
        let mut result = Vec::with_capacity(tangent.len());
        for row in charge {
            result.extend(self.transform.to_spectrum_with_abort(&row, abort)?);
        }
        for &(row, col, v) in &self.stationary.capacitance {
            for k in 0..self.grid.len() {
                result[row * self.grid.len() + k] += v * tangent[col * self.grid.len() + k];
            }
        }
        Ok(result)
    }

    fn phase_action(
        &mut self,
        frequencies: &[Value],
        linear: &[Vec<LinearEntry>],
        rate: &[Complex64],
        direction: &[Complex64],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Complex64>, Error> {
        let n = rate.len();
        let mut applied = self.apply(frequencies, linear, &direction[..n], abort)?;
        let phase = self.phase.as_ref().expect("prepared phase tangent");
        let mut constraint = Complex64::ZERO;
        for (i, a) in applied.iter_mut().enumerate() {
            let (column, row) = if self.orientation == Orientation::Forward {
                (rate[i], phase.dual[i])
            } else {
                (phase.dual[i].conj(), rate[i].conj())
            };
            *a += column * direction[n];
            constraint += row * direction[i];
        }
        applied.push(constraint);
        if applied.iter().any(|v| !finite(*v)) {
            return Err(Error::Numerical(
                "autonomous response border overflowed".into(),
            ));
        }
        Ok(applied)
    }

    pub(super) fn solve_phase(
        &mut self,
        circuit: &impl Circuit,
        offset: Value,
        frequencies: &[Value],
        linear: &[Vec<LinearEntry>],
        rhs: &[Complex64],
        abort: &dyn AbortSignal,
    ) -> Result<QuasiPeriodicAcSolution, Error> {
        let jw = Complex64::new(0.0, std::f64::consts::TAU * offset);
        if offset == 0.0 || !finite(jw) || jw == Complex64::ZERO {
            return Err(Error::InvalidConfig("autonomous QP response requires a nonzero representable offset; absolute oscillator phase has no finite DC response".into()));
        }
        let phase = self.phase.as_ref().expect("prepared phase tangent");
        let mut rate = phase.charge.clone();
        let n = rate.len();
        for (k, &f) in self.grid.frequencies_hz().iter().enumerate() {
            check_abort(abort)?;
            if (0..self.unknowns)
                .all(|row| phase.tangent[row * self.grid.len() + k] == Complex64::ZERO)
            {
                continue;
            }
            for (row, col, v) in circuit.small_signal_frequency_difference(f, offset)? {
                if row >= self.unknowns || col >= self.unknowns || !finite(v) {
                    return Err(Error::InvalidCircuit(
                        "invalid autonomous response frequency difference".into(),
                    ));
                }
                rate[row * self.grid.len() + k] += v * phase.tangent[col * self.grid.len() + k];
            }
        }
        let mut rhs = rhs.to_vec();
        rhs.push(if self.orientation == Orientation::Adjoint {
            phase
                .tangent
                .iter()
                .zip(&rhs)
                .map(|(t, c)| t.conj() * c)
                .sum::<Complex64>()
                / jw.conj()
        } else {
            Complex64::ZERO
        });
        if rhs.iter().chain(&rate).any(|v| !finite(*v)) {
            return Err(Error::Numerical(
                "autonomous phase response is not representable".into(),
            ));
        }
        let (divisors, scales) = self.phase_scaling(frequencies, linear, &rate, abort)?;
        let mut operator = if self.config.linear.uses_krylov(n + 1) {
            let mut blocks = linear::Blocks::build(self, frequencies, linear, abort)?;
            // A compatible forcing cannot certify that the only free mode is
            // phase. The bordered operator does not depend on the drive, so
            // each offset is certified once.
            let certified = self
                .phase
                .as_ref()
                .and_then(|phase| phase.certified.as_ref())
                .is_some_and(|(at, translated)| *at == offset && translated == frequencies);
            if !certified {
                self.certify_phase_border(
                    frequencies,
                    linear,
                    &rate,
                    &divisors,
                    &scales,
                    &mut blocks,
                    abort,
                )?;
                self.phase
                    .as_mut()
                    .expect("prepared phase tangent")
                    .certified = Some((offset, frequencies.to_vec()));
            }
            linear::Operator::Krylov(blocks)
        } else {
            // The rate column and the phase row border the operator.
            self.reserve_direct(
                self.structural_nonzeros(linear, abort)?
                    .saturating_add(2 * (n + 1)),
            )?;
            let mut entries = self.phase_entries(frequencies, linear, &rate, abort)?;
            for (row, _, value) in &mut entries {
                *value /= scales[*row];
            }
            linear::Operator::Direct(Box::new(linear::matrix(n + 1, &entries)?))
        };
        let mut solution = self.solve_bordered(
            &mut operator,
            frequencies,
            linear,
            &rate,
            &divisors,
            &scales,
            &rhs,
            abort,
        )?;
        let mut applied = self.phase_action(frequencies, linear, &rate, &solution, abort)?;
        let mut merit = self.phase_merit(&applied, &rhs, &solution, &scales)?;
        // A Krylov solve stops on the 2-norm of its scaled residual relative
        // to the whole right-hand side, but every equation is accepted
        // against its own scale: a 1 A probe at DC let GMRES leave 1.7e-11 A
        // on the carrier's KCL rows, which it does not drive, where the
        // default current tolerance is 1e-12 A. Correct the candidate by its
        // actual residual through the same operator while that halves the
        // merit, as a driven response is corrected.
        while merit > 1.0 {
            let residual: Vec<_> = rhs.iter().zip(&applied).map(|(b, a)| *b - *a).collect();
            let correction = self.solve_bordered(
                &mut operator,
                frequencies,
                linear,
                &rate,
                &divisors,
                &scales,
                &residual,
                abort,
            )?;
            let refined: Vec<_> = solution
                .iter()
                .zip(&correction)
                .map(|(x, d)| *x + *d)
                .collect();
            let refined_applied = self.phase_action(frequencies, linear, &rate, &refined, abort)?;
            let refined_merit = self.phase_merit(&refined_applied, &rhs, &refined, &scales)?;
            if refined_merit >= 0.5 * merit {
                break;
            }
            (solution, applied, merit) = (refined, refined_applied, refined_merit);
        }
        if merit > 1.0 {
            return Err(Error::Numerical(format!(
                "autonomous QP bordered residual exceeds tolerance ({merit:e})"
            )));
        }
        let mut response = solution[..n].to_vec();
        if self.orientation == Orientation::Forward {
            for (x, t) in response
                .iter_mut()
                .zip(&self.phase.as_ref().unwrap().tangent)
            {
                *x += t * (solution[n] / jw);
            }
        }
        if response.iter().any(|v| !finite(*v)) {
            return Err(Error::Numerical("autonomous response overflowed".into()));
        }
        Ok(QuasiPeriodicAcSolution {
            offset_hz: offset,
            spectra: response
                .chunks_exact(self.grid.len())
                .map(<[_]>::to_vec)
                .collect(),
            normalized_residual: merit,
        })
    }

    /// This orientation's equation divisors, one per unknown, widened by its
    /// border column, and its bordered equation scales S, one per coordinate
    /// and one for the border: its Krylov operator is S^-1 A.
    fn phase_scaling(
        &self,
        frequencies: &[Value],
        linear: &[Vec<LinearEntry>],
        rate: &[Complex64],
        abort: &dyn AbortSignal,
    ) -> Result<(Vec<Value>, Vec<Value>), Error> {
        let phase = self.phase.as_ref().expect("prepared phase tangent");
        let mut divisors = self.equation_divisors(frequencies, linear, abort)?;
        let border_column: Vec<_> = if self.orientation == Orientation::Forward {
            rate.to_vec()
        } else {
            phase.dual.iter().map(|v| v.conj()).collect()
        };
        for (row, values) in border_column.chunks_exact(self.grid.len()).enumerate() {
            divisors[row] =
                divisors[row].max(values.iter().map(|v| v.norm()).fold(0.0_f64, Value::max));
        }
        let mut scales: Vec<_> = (0..rate.len())
            .map(|i| divisors[i / self.grid.len()])
            .collect();
        scales.push(if self.orientation == Orientation::Forward {
            1.0
        } else {
            rate.iter().map(|v| v.norm()).fold(1.0_f64, Value::max)
        });
        Ok((divisors, scales))
    }

    /// The bordered operator's nonzero entries in this orientation, formed
    /// one column at a time.
    fn phase_entries(
        &mut self,
        frequencies: &[Value],
        linear: &[Vec<LinearEntry>],
        rate: &[Complex64],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<LinearEntry>, Error> {
        let size = rate.len() + 1;
        let mut entries = Vec::new();
        let mut unit = vec![Complex64::ZERO; size];
        for column in 0..size {
            unit[column] = Complex64::ONE;
            for (row, v) in self
                .phase_action(frequencies, linear, rate, &unit, abort)?
                .into_iter()
                .enumerate()
            {
                if v != Complex64::ZERO {
                    entries.push((row, column, v));
                }
            }
            unit[column] = Complex64::ZERO;
        }
        check_abort(abort)?;
        Ok(entries)
    }

    /// Solve the bordered system for an unscaled right-hand side with an
    /// offset's operator: its probed factor, or GMRES on its scaled form.
    #[expect(
        clippy::too_many_arguments,
        reason = "independent bordered operator, scaling and preconditioner inputs"
    )]
    fn solve_bordered(
        &mut self,
        operator: &mut linear::Operator,
        frequencies: &[Value],
        linear: &[Vec<LinearEntry>],
        rate: &[Complex64],
        divisors: &[Value],
        scales: &[Value],
        rhs: &[Complex64],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Complex64>, Error> {
        let scaled: Vec<_> = rhs.iter().zip(scales).map(|(v, s)| v / s).collect();
        let solution = match operator {
            linear::Operator::Direct(matrix) => match matrix.solve(&scaled) {
                Ok(solution) => solution,
                Err(SolverError::InaccurateSolution(_)) => {
                    ResourceLimitError::ensure(
                        ResourceKind::ResultValues,
                        self.base_values.saturating_add(
                            scaled.len().saturating_mul(scaled.len()).saturating_mul(24),
                        ),
                        self.value_limit,
                    )?;
                    matrix.solve_dense_extended(&scaled)?
                }
                Err(error) => return Err(error.into()),
            },
            linear::Operator::Krylov(blocks) => {
                self.phase_gmres(
                    frequencies,
                    linear,
                    rate,
                    scales,
                    divisors,
                    blocks,
                    &scaled,
                    abort,
                )?
                .solution
            }
        };
        if solution.iter().any(|v| !finite(*v)) {
            return Err(Error::Numerical(
                "nonfinite autonomous bordered response".into(),
            ));
        }
        check_abort(abort)?;
        Ok(solution)
    }

    /// A bordered candidate's residual against its acceptance, at most one
    /// when it is accepted. A forward solve is accepted per physical
    /// equation, as a driven response is, and its phase row relative to the
    /// candidate's largest entry; an adjoint solve by its scaled residual
    /// relative to the larger side's norm.
    fn phase_merit(
        &self,
        applied: &[Complex64],
        rhs: &[Complex64],
        solution: &[Complex64],
        scales: &[Value],
    ) -> Result<Value, Error> {
        let config = &self.config;
        let n = rhs.len() - 1;
        let norm = |v: &[Complex64]| {
            v.iter()
                .zip(scales)
                .map(|(v, s)| v.norm() / s)
                .fold(0.0_f64, Value::max)
        };
        let adjoint_scale = config.linear.relative_tolerance * norm(rhs).max(norm(applied));
        let mut merit = 0.0_f64;
        for (i, (a, b)) in applied.iter().zip(rhs).enumerate() {
            let scale = if self.orientation == Orientation::Adjoint {
                adjoint_scale * scales[i]
            } else if i == n {
                config.linear.relative_tolerance
                    * solution.iter().map(|v| v.norm()).fold(1.0_f64, Value::max)
            } else {
                (if self.voltage_rows[i / self.grid.len()] {
                    config.voltage_absolute_tolerance
                } else {
                    config.current_absolute_tolerance
                }) + config.linear.relative_tolerance * a.norm().max(b.norm())
            };
            let residual = (*a - *b).norm() / scale;
            if !residual.is_finite() || !scale.is_finite() {
                return Err(Error::Numerical(
                    "autonomous response certificate overflowed".into(),
                ));
            }
            merit = merit.max(residual);
        }
        Ok(merit)
    }

    /// GMRES on this orientation's scaled bordered operator S^-1 A, right
    /// preconditioned by its frequency blocks and the border's scale, for a
    /// right-hand side already divided by S. The caller judges convergence.
    #[expect(
        clippy::too_many_arguments,
        reason = "independent bordered operator, scaling and preconditioner inputs"
    )]
    fn phase_gmres(
        &mut self,
        frequencies: &[Value],
        linear: &[Vec<LinearEntry>],
        rate: &[Complex64],
        scales: &[Value],
        divisors: &[Value],
        blocks: &mut linear::Blocks,
        rhs: &[Complex64],
        abort: &dyn AbortSignal,
    ) -> Result<GmresOutcome, Error> {
        let n = rate.len();
        let config = self.config.linear.clone();
        try_gmres_with_abort(
            &mut |v| {
                let mut a = self.phase_action(frequencies, linear, rate, v, abort)?;
                for (a, s) in a.iter_mut().zip(scales) {
                    *a /= s;
                }
                Ok(a)
            },
            &mut |v| {
                let mut p = blocks.apply(&v[..n], divisors, abort)?;
                p.push(v[n] * scales[n]);
                Ok(p)
            },
            rhs,
            config.restart,
            config.max_cycles,
            config.relative_tolerance,
            &|| abort.is_aborted(),
        )
        .map_err(|e| match e {
            GmresError::Aborted => Error::Aborted,
            GmresError::Operator(e) => e,
            GmresError::InvalidData(s) => Error::Numerical(s.into()),
        })
    }
}
