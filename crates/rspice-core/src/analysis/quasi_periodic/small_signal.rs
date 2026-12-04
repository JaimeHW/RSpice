//! Complex translated F/Q linearization around a real independent-phase orbit.
mod adjoint;
mod certificate;
mod linear;
mod operator;
mod phase;
mod stationary;
#[cfg(test)]
mod tests;

use super::solve::{Circuit, JacobianEntry, LinearEntry};
use super::{
    QuasiPeriodicError as Error, QuasiPeriodicGrid, QuasiPeriodicLinearConfig,
    QuasiPeriodicTransform, check_abort, finite,
};
use crate::abort_signal::AbortSignal;
use crate::{Complex64, ResourceKind, ResourceLimitError, ResourceLimits, Value};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct QuasiPeriodicAcConfig {
    pub linear: QuasiPeriodicLinearConfig,
    /// Absolute KCL residual tolerance, in amperes.
    pub current_absolute_tolerance: Value,
    /// Absolute branch-equation residual tolerance, in volts.
    pub voltage_absolute_tolerance: Value,
}

impl Default for QuasiPeriodicAcConfig {
    fn default() -> Self {
        Self {
            linear: QuasiPeriodicLinearConfig::default(),
            current_absolute_tolerance: 1e-12,
            voltage_absolute_tolerance: 1e-9,
        }
    }
}

impl QuasiPeriodicAcConfig {
    pub fn validate(&self) -> Result<(), Error> {
        self.linear.validate()?;
        if !self.current_absolute_tolerance.is_finite()
            || self.current_absolute_tolerance <= 0.0
            || !self.voltage_absolute_tolerance.is_finite()
            || self.voltage_absolute_tolerance <= 0.0
        {
            return Err(Error::InvalidConfig(
                "QPAC requires positive finite current and voltage absolute tolerances".into(),
            ));
        }
        Ok(())
    }
}

/// Complex phasors for one probe offset. Neither an implicit factor of two
/// nor conjugate reflection is applied: every signed tuple is independent.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuasiPeriodicAcSolution {
    pub offset_hz: Value,
    /// MNA-coordinate order, then the operating point's signed tuple order.
    pub spectra: Vec<Vec<Complex64>>,
    /// Physical residual for a driven orbit; for an autonomous orbit this
    /// certifies the phase-bordered equations before reconstructing the pole.
    pub normalized_residual: Value,
}

/// Adjoint sensitivities solve Aᴴ λ = c for an output y = cᴴ x.
/// A source direction b contributes λᴴ b, without assuming conjugate symmetry.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuasiPeriodicAdjointSolution {
    pub frequency_hz: Value,
    pub frequency_lattice: Vec<i32>,
    pub sensitivities: Vec<Vec<Complex64>>,
    /// Infinity-norm equilibrated adjoint residual divided by the relative tolerance.
    /// This is an algebraic adjoint certificate, not a KCL/KVL residual.
    /// Autonomous orbits certify the complete phase-bordered adjoint.
    pub normalized_residual: Value,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Orientation {
    Forward,
    Adjoint,
}

struct Derivatives {
    conductance: Vec<JacobianEntry>,
    capacitance: Vec<JacobianEntry>,
}

pub(crate) struct Linearization {
    orientation: Orientation,
    grid: Arc<QuasiPeriodicGrid>,
    config: QuasiPeriodicAcConfig,
    transform: QuasiPeriodicTransform,
    unknowns: usize,
    voltage_rows: Vec<bool>,
    derivatives: Vec<Derivatives>,
    stationary: Derivatives,
    base_values: usize,
    value_limit: usize,
    phase: Option<phase::PhaseTangent>,
}

/// One offset's translated forward operator, built once so that every drive
/// at that offset is solved against the same factors or preconditioner.
pub(crate) struct Translated {
    offset_hz: Value,
    frequencies: Vec<Value>,
    linear: Vec<Vec<LinearEntry>>,
    divisors: Vec<Value>,
    operator: linear::Operator,
}

impl Linearization {
    pub(crate) fn prepare(
        circuit: &mut impl Circuit,
        grid: Arc<QuasiPeriodicGrid>,
        orbit: &[Vec<Complex64>],
        config: &QuasiPeriodicAcConfig,
        limits: &ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<Self, Error> {
        check_abort(abort)?;
        config.validate()?;
        let unknowns = circuit.unknowns();
        let (mut base_values, value_limit) =
            super::solve::check_workload(unknowns, &grid, &config.linear, limits)?;
        if orbit.len() != unknowns {
            return Err(Error::InvalidConfig(
                "QPAC orbit differs from its MNA coordinates".into(),
            ));
        }
        let mut transform = QuasiPeriodicTransform::new_with_abort(grid.clone(), abort)?;
        let waves = orbit
            .iter()
            .map(|spectrum| transform.to_real_samples_with_abort(spectrum, abort))
            .collect::<Result<Vec<_>, _>>()?;
        let mut derivatives = Vec::with_capacity(grid.sample_count());
        let mut state = vec![0.0; unknowns];
        #[expect(
            clippy::needless_range_loop,
            reason = "the collocation index addresses every state waveform and grid phase"
        )]
        for time in 0..grid.sample_count() {
            check_abort(abort)?;
            for (row, value) in state.iter_mut().enumerate() {
                *value = waves[row][time];
            }
            let phases = grid.phases(time).expect("bounded collocation index");
            let sample = circuit.small_signal_sample_at_phases(&state, &phases)?;
            base_values = base_values.saturating_add(
                sample
                    .conductance
                    .len()
                    .saturating_add(sample.capacitance.len())
                    .saturating_mul(6),
            );
            ResourceLimitError::ensure(ResourceKind::ResultValues, base_values, value_limit)?;
            for &(row, col, value) in sample.conductance.iter().chain(&sample.capacitance) {
                if row >= unknowns || col >= unknowns || !value.is_finite() {
                    return Err(Error::InvalidCircuit(
                        "QPAC device derivative has an invalid MNA coordinate or non-finite value"
                            .into(),
                    ));
                }
            }
            derivatives.push(Derivatives {
                conductance: sample.conductance,
                capacitance: sample.capacitance,
            });
        }
        let first = &derivatives[0];
        base_values = base_values
            .saturating_add((first.conductance.len() + first.capacitance.len()).saturating_mul(8));
        ResourceLimitError::ensure(ResourceKind::ResultValues, base_values, value_limit)?;
        let stationary = stationary::separate(&mut derivatives, abort)?;
        Ok(Self {
            orientation: Orientation::Forward,
            config: config.clone(),
            grid,
            transform,
            unknowns,
            derivatives,
            stationary,
            base_values,
            value_limit,
            phase: None,
            voltage_rows: (0..unknowns)
                .map(|row| circuit.voltage_equation(row))
                .collect(),
        })
    }

    pub(crate) fn prepare_adjoint(
        circuit: &mut impl Circuit,
        grid: Arc<QuasiPeriodicGrid>,
        orbit: &[Vec<Complex64>],
        linear: &QuasiPeriodicLinearConfig,
        limits: &ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<Self, Error> {
        let config = QuasiPeriodicAcConfig {
            linear: linear.clone(),
            ..Default::default()
        };
        let mut work = Self::prepare(circuit, grid, orbit, &config, limits, abort)?;
        work.orientation = Orientation::Adjoint;
        Ok(work)
    }

    #[cfg(test)]
    pub(crate) fn solve_adjoint(
        &mut self,
        circuit: &impl Circuit,
        offset_hz: Value,
        observation: &[Vec<Complex64>],
        abort: &dyn AbortSignal,
    ) -> Result<QuasiPeriodicAdjointSolution, Error> {
        if self.orientation != Orientation::Adjoint {
            return Err(Error::InvalidConfig(
                "an adjoint solve requires an adjoint linearization".into(),
            ));
        }
        let result = self.solve(circuit, offset_hz, observation, abort)?;
        Ok(QuasiPeriodicAdjointSolution {
            frequency_hz: result.offset_hz,
            frequency_lattice: vec![0; self.grid.dimensions().len()],
            sensitivities: result.spectra,
            normalized_residual: result.normalized_residual,
        })
    }

    pub(crate) fn solve_adjoint_at_frequency(
        &mut self,
        circuit: &impl Circuit,
        frequency_hz: Value,
        anchor: &[i32],
        observation: &[Vec<Complex64>],
        abort: &dyn AbortSignal,
    ) -> Result<QuasiPeriodicAdjointSolution, Error> {
        if self.orientation != Orientation::Adjoint {
            return Err(Error::InvalidConfig(
                "an adjoint solve requires an adjoint linearization".into(),
            ));
        }
        let frequencies = self
            .grid
            .indices()
            .iter()
            .map(|tuple| {
                check_abort(abort)?;
                self.grid.frequency_relative_to(frequency_hz, anchor, tuple)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let result = self.solve_impl(
            circuit,
            frequencies[self.grid.dc_index()],
            observation,
            Some(&frequencies),
            abort,
        )?;
        Ok(QuasiPeriodicAdjointSolution {
            frequency_hz,
            frequency_lattice: anchor.to_vec(),
            sensitivities: result.spectra,
            normalized_residual: result.normalized_residual,
        })
    }

    pub(crate) fn solve(
        &mut self,
        circuit: &impl Circuit,
        offset_hz: Value,
        sources: &[Vec<Complex64>],
        abort: &dyn AbortSignal,
    ) -> Result<QuasiPeriodicAcSolution, Error> {
        self.solve_impl(circuit, offset_hz, sources, None, abort)
    }

    /// Build one offset's forward operator for a driven orbit, so that every
    /// drive at that offset is solved against the same matrix or the same
    /// certified preconditioner.
    pub(crate) fn translate(
        &mut self,
        circuit: &impl Circuit,
        offset_hz: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Translated, Error> {
        check_abort(abort)?;
        if self.phase.is_some() || self.orientation != Orientation::Forward {
            return Err(Error::InvalidConfig(
                "QPAC shares one translated operator only among drives of a driven orbit".into(),
            ));
        }
        if !offset_hz.is_finite() {
            return Err(Error::InvalidConfig(
                "QPAC requires a finite offset and complete finite complex MNA source spectra"
                    .into(),
            ));
        }
        let (frequencies, linear) = self.translated_entries(circuit, offset_hz, None, abort)?;
        self.factor(offset_hz, frequencies, linear, abort)
    }

    /// Solve one drive against an operator [`Self::translate`] built.
    pub(crate) fn solve_translated(
        &mut self,
        translated: &mut Translated,
        sources: &[Vec<Complex64>],
        abort: &dyn AbortSignal,
    ) -> Result<QuasiPeriodicAcSolution, Error> {
        check_abort(abort)?;
        self.check_sources(translated.offset_hz, sources)?;
        let rhs: Vec<_> = sources.iter().flatten().copied().collect();
        self.solve_factored(translated, &rhs, abort)
    }

    fn solve_impl(
        &mut self,
        circuit: &impl Circuit,
        offset_hz: Value,
        sources: &[Vec<Complex64>],
        translated_frequencies: Option<&[Value]>,
        abort: &dyn AbortSignal,
    ) -> Result<QuasiPeriodicAcSolution, Error> {
        check_abort(abort)?;
        self.check_sources(offset_hz, sources)?;
        let (frequencies, linear) =
            self.translated_entries(circuit, offset_hz, translated_frequencies, abort)?;
        let rhs: Vec<_> = sources.iter().flatten().copied().collect();
        if self.phase.is_some() {
            return self.solve_phase(circuit, offset_hz, &frequencies, &linear, &rhs, abort);
        }
        let mut translated = self.factor(offset_hz, frequencies, linear, abort)?;
        self.solve_factored(&mut translated, &rhs, abort)
    }

    fn check_sources(&self, offset_hz: Value, sources: &[Vec<Complex64>]) -> Result<(), Error> {
        if !offset_hz.is_finite()
            || sources.len() != self.unknowns
            || sources
                .iter()
                .any(|row| row.len() != self.grid.len() || row.iter().any(|v| !finite(*v)))
        {
            return Err(Error::InvalidConfig(
                "QPAC requires a finite offset and complete finite complex MNA source spectra"
                    .into(),
            ));
        }
        Ok(())
    }

    /// The frequency-domain MNA entries at every lattice tuple's translated
    /// frequency, charged against the retained-value budget.
    fn translated_entries(
        &self,
        circuit: &impl Circuit,
        offset_hz: Value,
        translated_frequencies: Option<&[Value]>,
        abort: &dyn AbortSignal,
    ) -> Result<(Vec<Value>, Vec<Vec<LinearEntry>>), Error> {
        let mut linear = Vec::with_capacity(self.grid.len());
        let mut frequencies = Vec::with_capacity(self.grid.len());
        let mut retained = self.base_values;
        for (index, &frequency) in self.grid.frequencies_hz().iter().enumerate() {
            check_abort(abort)?;
            let frequency = translated_frequencies.map_or(offset_hz + frequency, |f| f[index]);
            if !frequency.is_finite() || !(std::f64::consts::TAU * frequency).is_finite() {
                return Err(Error::InvalidConfig(
                    "QPAC translated frequency overflowed".into(),
                ));
            }
            let entries = circuit.small_signal_entries(frequency)?;
            if entries
                .iter()
                .any(|&(r, c, v)| r >= self.unknowns || c >= self.unknowns || !finite(v))
            {
                return Err(Error::InvalidCircuit(
                    "QPAC frequency-domain MNA entry is invalid".into(),
                ));
            }
            retained = retained.saturating_add(entries.len().saturating_mul(4));
            ResourceLimitError::ensure(ResourceKind::ResultValues, retained, self.value_limit)?;
            linear.push(entries);
            frequencies.push(frequency);
        }
        Ok((frequencies, linear))
    }

    fn factor(
        &mut self,
        offset_hz: Value,
        frequencies: Vec<Value>,
        linear: Vec<Vec<LinearEntry>>,
        abort: &dyn AbortSignal,
    ) -> Result<Translated, Error> {
        let config = self.config.clone();
        let divisors = self.equation_divisors(&frequencies, &linear, abort)?;
        let operator = self.operator(&frequencies, &linear, &divisors, &config, abort)?;
        Ok(Translated {
            offset_hz,
            frequencies,
            linear,
            divisors,
            operator,
        })
    }

    fn solve_factored(
        &mut self,
        translated: &mut Translated,
        rhs: &[Complex64],
        abort: &dyn AbortSignal,
    ) -> Result<QuasiPeriodicAcSolution, Error> {
        let config = self.config.clone();
        let Translated {
            offset_hz,
            frequencies,
            linear,
            divisors,
            operator,
        } = translated;
        let mut solution =
            self.solve_operator(operator, frequencies, linear, divisors, rhs, &config, abort)?;
        let mut applied = self.apply(frequencies, linear, &solution, abort)?;
        let mut merit = self.residual_merit(&applied, rhs, divisors, &config)?;
        // A Krylov solve stops on the 2-norm of its equilibrated residual
        // relative to the whole right-hand side, but every equation is
        // accepted against its own scale. The equilibrated KCL and branch
        // rows share one unit, so a 1 V drive lets GMRES leave up to 1e-10 A
        // on the KCL rows of undriven tones, where the default current
        // tolerance is 1e-12 A. Correct the candidate by its actual residual
        // through the same operator while that halves the merit: a
        // correction solved to the linear tolerance gains orders of
        // magnitude until the floor of the arithmetic, and one that no
        // longer halves the merit has reached it.
        while merit > 1.0 {
            let residual: Vec<_> = rhs.iter().zip(&applied).map(|(b, a)| *b - *a).collect();
            let correction = self.solve_operator(
                operator,
                frequencies,
                linear,
                divisors,
                &residual,
                &config,
                abort,
            )?;
            let refined: Vec<_> = solution
                .iter()
                .zip(&correction)
                .map(|(x, d)| *x + *d)
                .collect();
            let refined_applied = self.apply(frequencies, linear, &refined, abort)?;
            let refined_merit = self.residual_merit(&refined_applied, rhs, divisors, &config)?;
            if refined_merit >= 0.5 * merit {
                break;
            }
            (solution, applied, merit) = (refined, refined_applied, refined_merit);
        }
        if merit > 1.0 {
            return Err(Error::Numerical(
                if self.orientation == Orientation::Adjoint {
                    format!("QPXF adjoint equation residual exceeds tolerance ({merit:e})")
                } else {
                    format!("QPAC physical equation residual exceeds tolerance ({merit:e})")
                },
            ));
        }
        check_abort(abort)?;
        Ok(QuasiPeriodicAcSolution {
            offset_hz: *offset_hz,
            spectra: solution
                .chunks_exact(self.grid.len())
                .map(<[_]>::to_vec)
                .collect(),
            normalized_residual: merit,
        })
    }

    /// A candidate's residual against its acceptance, at most one when it
    /// is accepted. A forward solve is accepted per physical equation, at
    /// its current or voltage floor plus the linear tolerance relative to
    /// the larger side; an adjoint solve by its equilibrated residual
    /// relative to the larger side's norm.
    fn residual_merit(
        &self,
        applied: &[Complex64],
        rhs: &[Complex64],
        divisors: &[Value],
        config: &QuasiPeriodicAcConfig,
    ) -> Result<Value, Error> {
        if self.orientation == Orientation::Adjoint {
            let norm = |values: &[Complex64]| {
                values
                    .iter()
                    .enumerate()
                    .map(|(i, v)| v.norm() / divisors[i / self.grid.len()])
                    .fold(0.0_f64, Value::max)
            };
            let scale = config.linear.relative_tolerance * norm(rhs).max(norm(applied));
            let residual = applied
                .iter()
                .zip(rhs)
                .enumerate()
                .map(|(i, (a, b))| (*a - *b).norm() / divisors[i / self.grid.len()])
                .fold(0.0_f64, Value::max);
            if !scale.is_finite() || scale <= 0.0 || !residual.is_finite() {
                return Err(Error::Numerical(
                    "QPXF requires a nonzero finite output observation and finite adjoint residual"
                        .into(),
                ));
            }
            return Ok(residual / scale);
        }
        let mut merit: Value = 0.0;
        for (index, (actual, expected)) in applied.iter().zip(rhs).enumerate() {
            let absolute = if self.voltage_rows[index / self.grid.len()] {
                config.voltage_absolute_tolerance
            } else {
                config.current_absolute_tolerance
            };
            let scale =
                absolute + config.linear.relative_tolerance * actual.norm().max(expected.norm());
            let residual = (*actual - *expected).norm() / scale;
            if !residual.is_finite() || !scale.is_finite() {
                return Err(Error::Numerical(
                    "QPAC residual certificate overflowed".into(),
                ));
            }
            merit = merit.max(residual);
        }
        Ok(merit)
    }
}
