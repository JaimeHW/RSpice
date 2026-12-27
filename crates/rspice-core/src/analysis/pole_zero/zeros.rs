use super::factors::quadratic_roots;
use super::*;
use crate::numerics::exact_constraints::{coefficient_ratio, integer_coefficient};
use num_bigint::Sign;

impl PoleZeroAnalyzer {
    pub(in crate::analysis::pole_zero) fn numerator_roots_raw(
        &self,
        input_vec: &[Value],
        output_vec: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<ComputedSpectrum, PoleZeroAnalysisError> {
        if self.num_nodes == 0 {
            return Err(PoleZeroAnalysisError::InvalidSystem(
                "zero extraction requires a non-empty descriptor".to_string(),
            ));
        }
        if self.num_nodes == 1 {
            return ComputedSpectrum::exact(Vec::new(), 2, 2);
        }
        if self.num_nodes == 2 {
            let zeros: Vec<_> = self
                .numerator_root_2x2(input_vec, output_vec)?
                .into_iter()
                .collect();
            let infinite = 3 - zeros.len();
            return ComputedSpectrum::exact(zeros, 3, infinite);
        }

        let n = self.num_nodes;
        let mut g_aug = Matrix::zeros(n + 1, n + 1);
        let mut c_aug = Matrix::zeros(n + 1, n + 1);

        for i in 0..n {
            for j in 0..n {
                g_aug.set(i, j, self.g_matrix.get(i, j));
                c_aug.set(i, j, self.c_matrix.get(i, j));
            }
            g_aug.set(i, n, -input_vec[i]);
            g_aug.set(n, i, output_vec[i]);
        }

        match self.generalized_eigenvalues(&g_aug, &c_aug, abort, Pencil::TransmissionZeros) {
            Err(PoleZeroAnalysisError::IrregularDescriptor { .. }) => Err(
                PoleZeroAnalysisError::TransferExtraction("transfer numerator is identically zero"),
            ),
            result => result,
        }
    }

    pub(in crate::analysis::pole_zero) fn generalized_eigenvalues(
        &self,
        g_matrix: &Matrix,
        c_matrix: &Matrix,
        abort: &dyn AbortSignal,
        pencil: Pencil,
    ) -> Result<ComputedSpectrum, PoleZeroAnalysisError> {
        let order = g_matrix.rows;
        let project =
            |basis| finite::project(&g_matrix.data, &c_matrix.data, self.limits, abort, basis);
        let initial = match pencil {
            Pencil::TransmissionZeros => Pencil::Poles {
                certify_stability: false,
            },
            _ => pencil,
        };
        let dynamics = project(initial)?;
        let finite_count = dynamics.order();
        if finite_count == 0 {
            return ComputedSpectrum::exact(Vec::new(), order, order);
        }
        ensure_pole_zero_not_aborted(abort)?;
        let asymptotically_stable = dynamics.asymptotically_stable();
        let mut projection_error = dynamics.projection_error();
        let (data, mut factors) = dynamics.into_spectrum();
        let mut matrix = Matrix::from_dense(data);
        let mut triangular = Self::diagonal_blocks(&matrix, abort)?.len() == matrix.rows;
        let mut origin = 0;
        // In physical coordinates a cascade can already be triangular.
        // Otherwise use magnitude pivoting to avoid dividing by a tiny
        // direct feedthrough and deflate the exact zeros at the origin.
        if !triangular && matches!(pencil, Pencil::TransmissionZeros) {
            drop(matrix);
            let dynamics = project(pencil)?;
            origin = dynamics.deflated_origin();
            if origin + dynamics.order() != finite_count {
                return Err(PoleZeroAnalysisError::TransferExtraction(
                    "finite mode count mismatch",
                ));
            }
            projection_error = dynamics.projection_error();
            let (data, groups) = dynamics.into_spectrum();
            factors = groups;
            matrix = Matrix::from_dense(data);
            triangular = Self::diagonal_blocks(&matrix, abort)?.len() == matrix.rows;
        }

        let mut roots = Vec::with_capacity(finite_count);
        let mut error = projection_error;
        if matrix.rows > 0 {
            let spectrum = self.eigenvalues_from_matrix(&matrix, abort)?;
            error = error.max(spectrum.evidence.certificate().unwrap().max_backward_error);
            roots.extend(spectrum.finite);
        }
        ensure_pole_zero_not_aborted(abort)?;
        let mut factored = Vec::new();
        for (count, coefficients) in factors {
            ensure_pole_zero_not_aborted(abort)?;
            let (values, bound) = self.factor_roots(coefficients, abort)?;
            error = error.max(bound);
            for _ in 0..count {
                factored.extend_from_slice(&values);
            }
        }
        if !projection_error.is_finite()
            || !error.is_finite()
            || error > Self::APPROXIMATE_BACKWARD_ERROR_LIMIT
        {
            return Err(PoleZeroAnalysisError::NumericalQualification {
                problem: "finite descriptor projection",
                index: 0,
                backward_error: error,
                maximum: Self::APPROXIMATE_BACKWARD_ERROR_LIMIT,
            });
        }
        let certificate = SpectrumCertificate::new(
            order,
            order - finite_count,
            error,
            Self::qualification_tolerance(order),
        )
        .ok_or_else(|| {
            PoleZeroAnalysisError::InvalidSystem(
                "finite descriptor certificate is internally inconsistent".to_owned(),
            )
        })?;
        // A triangular projection has already rounded its diagonal
        // exactly once. An LU correction can only degrade those roots.
        if !triangular {
            Self::polish_pencil_roots(g_matrix, c_matrix, &mut roots);
            self.refine_pencil_pairs(g_matrix, c_matrix, &mut roots, &factored, abort)?;
        }
        roots.extend(factored);
        // Append only the proved zeros. The certificate checks the total.
        roots.extend(std::iter::repeat_n(Complex64::ZERO, origin));
        let mut spectrum = ComputedSpectrum::from_certificate(roots, certificate)?;
        if let Some(stable) = asymptotically_stable {
            spectrum.evidence.set_asymptotic_stability(stable);
        }
        Ok(spectrum)
    }

    pub(in crate::analysis::pole_zero) fn zeros_from_state_space(
        &self,
        model: &StateSpaceModel,
        config: &PoleZeroConfig,
        abort: &dyn AbortSignal,
    ) -> Result<ComputedSpectrum, PoleZeroAnalysisError> {
        let n = model.a.rows;
        if n == 0 {
            return Err(PoleZeroAnalysisError::InvalidSystem(
                "state-space zero extraction requires at least one state".to_string(),
            ));
        }
        if n == 2 {
            let zeros = self.state_space_zeros_2x2(model)?;
            let infinite_count = 3usize.checked_sub(zeros.len()).ok_or(
                PoleZeroAnalysisError::TransferExtraction(
                    "second-order numerator degree exceeds its system pencil",
                ),
            )?;
            return self
                .finalize_zero_roots(ComputedSpectrum::exact(zeros, 3, infinite_count)?, config);
        }

        let mut g_zero = Matrix::zeros(n + 1, n + 1);
        let mut c_zero = Matrix::zeros(n + 1, n + 1);

        for row in 0..n {
            for col in 0..n {
                g_zero.set(row, col, -model.a.get(row, col));
            }
            g_zero.set(row, n, -model.b[row]);
            c_zero.set(row, row, 1.0);
        }
        for col in 0..n {
            g_zero.set(n, col, model.c[col]);
        }
        g_zero.set(n, n, model.d);

        let spectrum = match self.generalized_eigenvalues(
            &g_zero,
            &c_zero,
            abort,
            Pencil::TransmissionZeros,
        ) {
            Err(PoleZeroAnalysisError::IrregularDescriptor { .. }) => {
                return Err(PoleZeroAnalysisError::TransferExtraction(
                    "transfer numerator is identically zero",
                ));
            }
            result => result?,
        };
        self.finalize_zero_roots(spectrum, config)
    }

    /// Form det(sI - A) H(s) directly. Each term has three factors in
    /// units of 2^-1074, counting a missing factor as the number one.
    /// Rounding the individual products can split a double zero at DC.
    fn state_space_zeros_2x2(
        &self,
        model: &StateSpaceModel,
    ) -> Result<Vec<Complex64>, PoleZeroAnalysisError> {
        let coefficient = |v| {
            integer_coefficient(v).ok_or(PoleZeroAnalysisError::TransferExtraction(
                "second-order numerator coefficients are non-finite",
            ))
        };
        let a00 = coefficient(model.a.get(0, 0))?;
        let a01 = coefficient(model.a.get(0, 1))?;
        let a10 = coefficient(model.a.get(1, 0))?;
        let a11 = coefficient(model.a.get(1, 1))?;
        let b0 = coefficient(model.b[0])?;
        let b1 = coefficient(model.b[1])?;
        let c0 = coefficient(model.c[0])?;
        let c1 = coefficient(model.c[1])?;
        let d = coefficient(model.d)?;
        let unit = coefficient(1.0)?;
        let q2 = &d * &unit * &unit;
        let q1 = (&c0 * &b0 + &c1 * &b1 - &d * (&a00 + &a11)) * unit;
        let q0 = c0 * (&a01 * &b1 - &a11 * &b0)
            + c1 * (&a10 * b0 - &a00 * b1)
            + d * (a00 * a11 - a01 * a10);
        if [&q2, &q1, &q0].iter().all(|q| q.sign() == Sign::NoSign) {
            return Err(PoleZeroAnalysisError::TransferExtraction(
                "transfer numerator is identically zero",
            ));
        }
        quadratic_roots(q2, q1, q0).ok_or(PoleZeroAnalysisError::TransferExtraction(
            "second-order numerator roots are not representable",
        ))
    }

    pub(in crate::analysis::pole_zero) fn build_voltage_input_transfer_system(
        &self,
        config: &PoleZeroConfig,
        output_vec: &[Value],
    ) -> Option<(PoleZeroAnalyzer, Vec<Value>, Vec<Value>)> {
        if let Some(input_voltage_branch) = config.input_voltage_branch {
            if input_voltage_branch >= self.num_nodes
                || output_vec.len() != self.num_nodes
                || !config.input_voltage_gain.is_finite()
                || config.input_voltage_gain == 0.0
            {
                return None;
            }

            let mut drive_vec = vec![0.0; self.num_nodes];
            drive_vec[input_voltage_branch] = config.input_voltage_gain;
            return Some((
                PoleZeroAnalyzer::new(self.g_matrix.clone(), self.c_matrix.clone())
                    .with_resource_limits(self.limits),
                drive_vec,
                output_vec.to_vec(),
            ));
        }

        let n = self.num_nodes;
        if output_vec.len() != n || config.input_pos >= n {
            return None;
        }

        let mut g_ext = Matrix::zeros(n + 1, n + 1);
        let mut c_ext = Matrix::zeros(n + 1, n + 1);

        for i in 0..n {
            for j in 0..n {
                g_ext.set(i, j, self.g_matrix.get(i, j));
                c_ext.set(i, j, self.c_matrix.get(i, j));
            }
        }

        let branch = n;
        g_ext.add(config.input_pos, branch, 1.0);
        g_ext.add(branch, config.input_pos, 1.0);
        if let Some(input_neg) = config.input_neg {
            if input_neg >= n {
                return None;
            }
            g_ext.add(input_neg, branch, -1.0);
            g_ext.add(branch, input_neg, -1.0);
        }

        let mut drive_vec = vec![0.0; n + 1];
        drive_vec[branch] = 1.0;

        let mut output_ext = vec![0.0; n + 1];
        output_ext[..n].copy_from_slice(output_vec);

        Some((
            PoleZeroAnalyzer::new(g_ext, c_ext).with_resource_limits(self.limits),
            drive_vec,
            output_ext,
        ))
    }

    pub(in crate::analysis::pole_zero) fn finalize_zero_roots(
        &self,
        mut spectrum: ComputedSpectrum,
        config: &PoleZeroConfig,
    ) -> Result<ComputedSpectrum, PoleZeroAnalysisError> {
        self.ensure_roots_within_frequency_limit(&spectrum.finite, config, "zero")?;
        // Do not cancel nearby pole/zero pairs solely by geometric distance.
        // Legitimate near-cancellations are important conditioning evidence;
        // cancellation requires a certified common factor, which the current
        // numerical root lists do not provide.
        self.sort_roots(&mut spectrum.finite);
        Ok(spectrum)
    }

    pub(in crate::analysis::pole_zero) fn numerator_root_2x2(
        &self,
        input_vec: &[Value],
        output_vec: &[Value],
    ) -> Result<Option<Complex64>, PoleZeroAnalysisError> {
        if input_vec.len() != 2 || output_vec.len() != 2 {
            return Err(PoleZeroAnalysisError::TransferExtraction(
                "2x2 numerator vectors have inconsistent dimensions",
            ));
        }
        if input_vec
            .iter()
            .chain(output_vec)
            .any(|value| !value.is_finite())
        {
            return Err(PoleZeroAnalysisError::TransferExtraction(
                "2x2 numerator vectors contain a non-finite value",
            ));
        }

        // N(s) = lᵀ adj(G+sC) b. Preserve small, nonzero differences
        // between parallel paths even when another term is much larger.
        let project = |m: &Matrix| {
            let b0 = integer_coefficient(input_vec[0])?;
            let b1 = integer_coefficient(input_vec[1])?;
            let l0 = integer_coefficient(output_vec[0])?;
            let l1 = integer_coefficient(output_vec[1])?;
            Some(
                l0 * (integer_coefficient(m.get(1, 1))? * &b0
                    - integer_coefficient(m.get(0, 1))? * &b1)
                    + l1 * (integer_coefficient(m.get(0, 0))? * b1
                        - integer_coefficient(m.get(1, 0))? * b0),
            )
        };
        let (Some(a), Some(b)) = (project(&self.g_matrix), project(&self.c_matrix)) else {
            return Err(PoleZeroAnalysisError::TransferExtraction(
                "2x2 numerator coefficients are non-finite",
            ));
        };
        if b.sign() == Sign::NoSign {
            return if a.sign() == Sign::NoSign {
                Err(PoleZeroAnalysisError::TransferExtraction(
                    "2x2 transfer numerator is identically zero",
                ))
            } else {
                Ok(None)
            };
        }
        let zero = coefficient_ratio(&-a, &b).ok_or(PoleZeroAnalysisError::TransferExtraction(
            "2x2 numerator root is not representable",
        ))?;
        Ok(Some(Complex64::new(zero, 0.0)))
    }
}
