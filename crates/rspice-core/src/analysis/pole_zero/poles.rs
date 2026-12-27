use super::*;

impl PoleZeroAnalyzer {
    /// Create analyzer from G and C matrices
    ///
    /// The MNA equation is: (G + s·C)·x = b
    /// Poles are values of s where det(G + s·C) = 0
    pub fn new(g_matrix: Matrix, c_matrix: Matrix) -> Self {
        let num_nodes = g_matrix.dims().0;
        Self {
            g_matrix,
            c_matrix,
            num_nodes,
            limits: crate::resource::ResourceLimits::default(),
        }
    }

    /// Extract every natural pole without selecting ports, calculating zeros,
    /// or requiring a representable transfer gain.
    pub fn pole_spectrum(&self) -> Result<PoleSpectrum, PoleZeroAnalysisError> {
        self.pole_spectrum_with_abort(&NoAbort)
    }

    /// Cancellable form of [`Self::pole_spectrum`], using the same descriptor
    /// closure and eigenspectrum qualification as pole-zero analysis.
    pub fn pole_spectrum_with_abort(
        &self,
        abort: &dyn AbortSignal,
    ) -> Result<PoleSpectrum, PoleZeroAnalysisError> {
        self.validate_descriptor_with_abort(abort)?;
        let spectrum = self.compute_pole_spectrum(abort)?;
        ensure_pole_zero_not_aborted(abort)?;
        let mut poles = spectrum.finite;
        PoleZeroResult::sort_by_magnitude_canonical(&mut poles);
        Ok(PoleSpectrum {
            poles,
            evidence: spectrum.evidence,
        })
    }

    pub(super) fn validate_descriptor_with_abort(
        &self,
        abort: &dyn AbortSignal,
    ) -> Result<(), PoleZeroAnalysisError> {
        ensure_pole_zero_not_aborted(abort)?;
        let n = self.num_nodes;
        if n == 0 || self.g_matrix.dims() != (n, n) || self.c_matrix.dims() != (n, n) {
            return Err(PoleZeroAnalysisError::InvalidSystem(
                "G and C must be finite square matrices with equal dimensions".into(),
            ));
        }
        crate::resource::ResourceLimitError::ensure(
            crate::resource::ResourceKind::MatrixUnknowns,
            n,
            self.limits.max_matrix_unknowns,
        )?;
        // Match the engine's dense PZ admission floor. Exact descriptor closure
        // separately accounts for its live coefficient workspace while it grows.
        let workspace = n
            .checked_mul(8)
            .and_then(|v| v.checked_add(1))
            .and_then(|v| n.checked_mul(v))
            .ok_or(PoleZeroAnalysisError::ResourceLimit(
                crate::resource::ResourceLimitError {
                    resource: crate::resource::ResourceKind::ResultValues,
                    requested: usize::MAX,
                    limit: self.limits.max_result_values,
                },
            ))?;
        crate::resource::ResourceLimitError::ensure(
            crate::resource::ResourceKind::ResultValues,
            workspace,
            self.limits.max_result_values,
        )?;
        for matrix in [&self.g_matrix, &self.c_matrix] {
            for row in &matrix.data {
                ensure_pole_zero_not_aborted(abort)?;
                if row.len() != n || row.iter().any(|value| !value.is_finite()) {
                    return Err(PoleZeroAnalysisError::InvalidSystem(
                        "G and C must be finite square matrices with equal dimensions".into(),
                    ));
                }
            }
        }
        Ok(())
    }

    pub(in crate::analysis::pole_zero) fn find_poles(
        &self,
        config: &PoleZeroConfig,
        abort: &dyn AbortSignal,
    ) -> Result<ComputedSpectrum, PoleZeroAnalysisError> {
        let spectrum = self.compute_pole_spectrum(abort)?;
        self.ensure_roots_within_frequency_limit(&spectrum.finite, config, "pole")?;
        Ok(spectrum)
    }

    /// Extract the descriptor's complete natural-mode spectrum.
    ///
    /// Poles are eigenvalues of -C⁻¹·G (if C is invertible)
    /// For singular C, use generalized eigenvalue: G·x = -s·C·x
    fn compute_pole_spectrum(
        &self,
        abort: &dyn AbortSignal,
    ) -> Result<ComputedSpectrum, PoleZeroAnalysisError> {
        ensure_pole_zero_not_aborted(abort)?;
        let n = self.num_nodes;
        if n == 0 {
            return ComputedSpectrum::exact(Vec::new(), 0, 0);
        }

        // For single-node RC circuit:
        // G + s·C = 0 → s = -G/C
        if n == 1 {
            let g = self.g_matrix.get(0, 0);
            let c = self.c_matrix.get(0, 0);
            if c != 0.0 {
                let pole = -g / c;
                if g != 0.0 && pole == 0.0 {
                    return Err(PoleZeroAnalysisError::EigenvalueFailure {
                        problem: "unrepresentable scalar descriptor pole",
                    });
                }
                if !pole.is_finite() {
                    return Err(PoleZeroAnalysisError::NonFiniteEigenvalue {
                        problem: "scalar descriptor",
                        index: 0,
                    });
                }
                let poles = vec![Complex64::new(pole, 0.0)];
                let mut spectrum = ComputedSpectrum::exact(poles, 1, 0)?;
                spectrum.evidence.set_asymptotic_stability(
                    g != 0.0 && g.is_sign_positive() == c.is_sign_positive(),
                );
                return Ok(spectrum);
            }
            if g != 0.0 {
                return ComputedSpectrum::exact(Vec::new(), 1, 1);
            }
            return Err(PoleZeroAnalysisError::IrregularDescriptor {
                index: 0,
                alpha_norm: g.abs(),
                beta_norm: c.abs(),
            });
        }

        // Retain the exact finite equations through stability classification;
        // rounding C^-1*G before that decision can erase or invent damping.
        let mut spectrum = self.generalized_eigenvalues(
            &self.g_matrix,
            &self.c_matrix,
            abort,
            Pencil::Poles {
                certify_stability: true,
            },
        )?;
        spectrum
            .finite
            .sort_by(|a, b| a.norm().total_cmp(&b.norm()));
        Ok(spectrum)
    }
}
