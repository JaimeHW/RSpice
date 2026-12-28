//! Analytic real-coordinate Jacobian actions without assembling coupled columns.
use super::evaluation::Evaluation;
use super::*;
use crate::analysis::quasi_periodic::{check_abort, finite};

/// Constant derivatives are diagonal in the tone lattice. Sending them
/// through an inverse/forward transform introduces cross-tone roundoff in
/// otherwise exact constraints, which can stall tight Krylov solves. Match
/// each slot of the first sample across every sample, conductances then
/// capacitances; changing sparse term order or count simply keeps the
/// affected term on the general sampled path.
pub(super) fn constant_slots(
    evaluation: &Evaluation,
    abort: &dyn AbortSignal,
) -> Result<(Vec<bool>, Vec<bool>), Error> {
    let constant = |charge: bool| -> Result<Vec<bool>, Error> {
        let first = if charge {
            &evaluation.jacobian[0].capacitance
        } else {
            &evaluation.jacobian[0].conductance
        };
        let mut fixed = vec![true; first.len()];
        for (time, sample) in evaluation.jacobian.iter().enumerate() {
            if time.is_multiple_of(256) {
                check_abort(abort)?;
            }
            let terms = if charge {
                &sample.capacitance
            } else {
                &sample.conductance
            };
            for (index, (flag, entry)) in fixed.iter_mut().zip(first).enumerate() {
                *flag &= terms.get(index) == Some(entry);
            }
        }
        Ok(fixed)
    };
    Ok((constant(false)?, constant(true)?))
}

impl Workspace<'_> {
    fn check_direction(&self, evaluation: &Evaluation, direction: &[Value]) -> Result<(), Error> {
        if direction.len() != self.unknowns.saturating_mul(self.grid.len())
            || direction.iter().any(|value| !value.is_finite())
        {
            return Err(Error::InvalidConfig(
                "Jacobian direction differs from the finite real MNA tone coordinates".into(),
            ));
        }
        if evaluation.jacobian.len() != self.grid.sample_count() {
            return Err(Error::InvalidConfig(
                "Jacobian samples do not cover the phase grid".into(),
            ));
        }
        Ok(())
    }

    /// Apply d(F + dQ/dt)/dx to an arbitrary real Fourier direction. Device
    /// derivatives multiply phase-domain perturbations before projection, so
    /// couplings outside the retained difference lattice are not discarded.
    pub(super) fn jacobian_action(
        &mut self,
        evaluation: &Evaluation,
        direction: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, Error> {
        check_abort(abort)?;
        let entries = self.grid.len();
        let count = self.grid.sample_count();
        self.check_direction(evaluation, direction)?;
        let spectra = coordinates::decode(direction, entries);
        let (constant_g, constant_c) = constant_slots(evaluation, abort)?;
        let mut output = vec![vec![Complex64::ZERO; entries]; self.unknowns];
        for (terms, fixed, charge) in [
            (&evaluation.jacobian[0].conductance, &constant_g, false),
            (&evaluation.jacobian[0].capacitance, &constant_c, true),
        ] {
            for (&(row, col, derivative), &fixed) in terms.iter().zip(fixed) {
                check_abort(abort)?;
                if fixed {
                    for k in 0..entries {
                        let value = if charge {
                            Complex64::new(
                                0.0,
                                std::f64::consts::TAU * self.grid.frequencies_hz()[k] * derivative,
                            )
                        } else {
                            Complex64::new(derivative, 0.0)
                        };
                        output[row][k] += value * spectra[col][k];
                    }
                }
            }
        }
        // A direct-solve column activates only one MNA coordinate; preserve
        // that transform cost while also accepting dense Krylov directions.
        let mut perturbations = Vec::with_capacity(self.unknowns);
        for spectrum in &spectra {
            check_abort(abort)?;
            perturbations.push(if spectrum.iter().any(|value| *value != Complex64::ZERO) {
                Some(self.transform.to_real_samples_with_abort(spectrum, abort)?)
            } else {
                None
            });
        }
        let mut conductance = vec![vec![Complex64::ZERO; count]; self.unknowns];
        let mut capacitance = vec![vec![Complex64::ZERO; count]; self.unknowns];
        for (time, sample) in evaluation.jacobian.iter().enumerate() {
            if time.is_multiple_of(256) {
                check_abort(abort)?;
            }
            for (terms, values, fixed) in [
                (&sample.conductance, &mut conductance, &constant_g),
                (&sample.capacitance, &mut capacitance, &constant_c),
            ] {
                for (index, &(row, col, derivative)) in terms.iter().enumerate() {
                    if fixed.get(index) == Some(&true) {
                        continue;
                    }
                    if let Some(perturbation) = &perturbations[col] {
                        values[row][time].re += derivative * perturbation[time];
                    }
                }
            }
        }
        for row in 0..self.unknowns {
            let g = self
                .transform
                .to_spectrum_with_abort(&conductance[row], abort)?;
            let c = self
                .transform
                .to_spectrum_with_abort(&capacitance[row], abort)?;
            for k in 0..entries {
                output[row][k] += g[k]
                    + Complex64::new(0.0, std::f64::consts::TAU * self.grid.frequencies_hz()[k])
                        * c[k];
            }
        }
        for (k, matrix) in self.linear.iter().enumerate() {
            check_abort(abort)?;
            for &(row, col, value) in matrix {
                output[row][k] += value * spectra[col][k];
            }
        }
        let dc = self.grid.dc_index();
        for &(row, col, line, value) in &evaluation.origin {
            output[row][dc].re += (value * spectra[col][dc + line]).re;
        }
        if output.iter().flatten().any(|value| !finite(*value)) {
            return Err(Error::Numerical(
                "quasi-periodic Jacobian projection overflowed".into(),
            ));
        }
        Ok(coordinates::encode(&output))
    }

    /// The direct backend and iterative operators share the exact same
    /// derivative; selecting a linear solver cannot change the physical model.
    pub(super) fn jacobian_column(
        &mut self,
        evaluation: &Evaluation,
        column: usize,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, Error> {
        let size = self.unknowns.saturating_mul(self.grid.len());
        if column >= size {
            return Err(Error::InvalidConfig(
                "Jacobian column is out of range".into(),
            ));
        }
        let mut direction = vec![0.0; size];
        direction[column] = 1.0;
        self.jacobian_action(evaluation, &direction, abort)
    }

    /// Apply the transpose of [`Self::jacobian_action`] in the same real
    /// coordinates, for condition estimates that need both orientations.
    ///
    /// A real coordinate vector a encodes the spectra p = decode(a), and
    /// a . encode(w) = <W p, w> with <u, v> = Re sum conj(u_k) v_k over every
    /// signed tuple and W one at DC and one half elsewhere. Hence
    /// J^T a = encode(W^-1 J^H W decode(a)). The uniform phase grid makes the
    /// forward transform the scaled adjoint of synthesis, so the adjoint of a
    /// projected derivative is the projection of its transpose, and
    /// (j Omega C)^H = C^T (-j Omega) multiplies before the transposed charge
    /// convolution.
    pub(super) fn jacobian_transpose_action(
        &mut self,
        evaluation: &Evaluation,
        direction: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Value>, Error> {
        check_abort(abort)?;
        let entries = self.grid.len();
        let count = self.grid.sample_count();
        let dc = entries / 2;
        self.check_direction(evaluation, direction)?;
        let mut spectra = coordinates::decode(direction, entries);
        for spectrum in &mut spectra {
            for (k, value) in spectrum.iter_mut().enumerate() {
                if k != dc {
                    *value *= 0.5;
                }
            }
        }
        let omega = |k: usize| std::f64::consts::TAU * self.grid.frequencies_hz()[k];
        let (constant_g, constant_c) = constant_slots(evaluation, abort)?;
        let mut output = vec![vec![Complex64::ZERO; entries]; self.unknowns];
        for (terms, fixed, charge) in [
            (&evaluation.jacobian[0].conductance, &constant_g, false),
            (&evaluation.jacobian[0].capacitance, &constant_c, true),
        ] {
            for (&(row, col, derivative), &fixed) in terms.iter().zip(fixed) {
                check_abort(abort)?;
                if fixed {
                    for k in 0..entries {
                        let value = if charge {
                            Complex64::new(0.0, -omega(k) * derivative)
                        } else {
                            Complex64::new(derivative, 0.0)
                        };
                        output[col][k] += value * spectra[row][k];
                    }
                }
            }
        }
        let mut waves = Vec::with_capacity(self.unknowns);
        let mut charge_waves = Vec::with_capacity(self.unknowns);
        for spectrum in &spectra {
            check_abort(abort)?;
            if spectrum.iter().any(|value| *value != Complex64::ZERO) {
                let weighted: Vec<_> = spectrum
                    .iter()
                    .enumerate()
                    .map(|(k, value)| *value * Complex64::new(0.0, -omega(k)))
                    .collect();
                waves.push(Some(
                    self.transform.to_real_samples_with_abort(spectrum, abort)?,
                ));
                charge_waves.push(Some(
                    self.transform
                        .to_real_samples_with_abort(&weighted, abort)?,
                ));
            } else {
                waves.push(None);
                charge_waves.push(None);
            }
        }
        let mut products = vec![vec![Complex64::ZERO; count]; self.unknowns];
        for (time, sample) in evaluation.jacobian.iter().enumerate() {
            if time.is_multiple_of(256) {
                check_abort(abort)?;
            }
            for (terms, values, fixed) in [
                (&sample.conductance, &waves, &constant_g),
                (&sample.capacitance, &charge_waves, &constant_c),
            ] {
                for (index, &(row, col, derivative)) in terms.iter().enumerate() {
                    if fixed.get(index) == Some(&true) {
                        continue;
                    }
                    if let Some(wave) = &values[row] {
                        products[col][time].re += derivative * wave[time];
                    }
                }
            }
        }
        for (col, product) in products.iter().enumerate() {
            let projected = self.transform.to_spectrum_with_abort(product, abort)?;
            for (k, value) in projected.into_iter().enumerate() {
                output[col][k] += value;
            }
        }
        for (k, matrix) in self.linear.iter().enumerate() {
            check_abort(abort)?;
            for &(row, col, value) in matrix {
                output[col][k] += value.conj() * spectra[row][k];
            }
        }
        for spectrum in &mut output {
            for (k, value) in spectrum.iter_mut().enumerate() {
                if k != dc {
                    *value *= 2.0;
                }
            }
        }
        for &(row, col, line, value) in &evaluation.origin {
            output[col][dc + line] += value.conj() * direction[row * entries];
        }
        if output.iter().flatten().any(|value| !finite(*value)) {
            return Err(Error::Numerical(
                "quasi-periodic transposed Jacobian projection overflowed".into(),
            ));
        }
        Ok(coordinates::encode(&output))
    }
}
