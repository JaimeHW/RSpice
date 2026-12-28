use super::*;
use crate::numerics::exact_constraints::{
    ExactElimination, ExactRow, coefficient_ratio, integer_coefficient, transition,
};
use crate::resource::ResourceLimits;

fn gain_limit(
    g: &Matrix,
    c: &Matrix,
    input: &[Value],
    output: &[Value],
    quantity: &'static str,
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Option<Value>, PoleZeroAnalysisError> {
    transition::high_frequency_gain(&g.data, &c.data, input, output, limits, abort).map_err(
        |error| match error {
            transition::AsymptoteError::Unrepresentable => {
                PoleZeroAnalysisError::UnrepresentableGain { quantity }
            }
            transition::AsymptoteError::Constraint(error) => error.into(),
        },
    )
}

/// Observe d + lᵀx directly at Gx=b. A single global pivot threshold can
/// mistake a change of units for an open port. Keep the forcing and the
/// measurement exact until the final division, including cancellation of
/// common mode or direct feedthrough.
fn dc_observation(
    g: &Matrix,
    c: &Matrix,
    input: &[Value],
    output: &[Value],
    direct: Value,
    limits: ResourceLimits,
    abort: &dyn AbortSignal,
) -> Result<Option<Value>, PoleZeroAnalysisError> {
    let n = g.rows;
    ensure_pole_zero_not_aborted(abort)?;
    if input.len() != n || output.len() != n || g.data.iter().any(|row| row.len() != n) {
        return Err(PoleZeroAnalysisError::InvalidSystem(
            "inconsistent DC observation dimensions".into(),
        ));
    }
    if let Some(gain) = PoleZeroAnalyzer::regular_dc_gain(
        |i| Ok(g.data[i].iter().copied().enumerate()),
        input,
        output,
        direct,
        n.saturating_mul(n.saturating_mul(8).saturating_add(1)),
        limits,
        abort,
    )? {
        return Ok(Some(gain));
    }
    // Singular G alone does not determine the limit. A pole at zero
    // can cancel at the observed port. Substitute t=1/s and solve
    // (C + t G)x = t b u with u = 1 at t -> infinity. The existing
    // asymptote classifier distinguishes divergence from cancellation.
    if c.dims() != (n, n) || c.data.iter().any(|row| row.len() != n) {
        return Err(PoleZeroAnalysisError::InvalidSystem(
            "inconsistent DC descriptor".into(),
        ));
    }
    let size = n.saturating_add(1);
    ExactElimination::<()>::ensure_words(
        size.saturating_mul(size).saturating_mul(8),
        limits.max_result_values,
    )?;
    let mut a = Matrix::zeros(size, size);
    let mut e = Matrix::zeros(size, size);
    let mut drive = vec![0.0; size];
    let mut observe = output.to_vec();
    for (i, &value) in input.iter().enumerate() {
        ensure_pole_zero_not_aborted(abort)?;
        a.data[i][..n].copy_from_slice(&c.data[i]);
        e.data[i][..n].copy_from_slice(&g.data[i]);
        e.set(i, n, -value);
    }
    a.set(n, n, 1.0);
    drive[n] = 1.0;
    observe.push(direct);
    gain_limit(&a, &e, &drive, &observe, "DC", limits, abort)
}

impl PoleZeroAnalyzer {
    /// Exact DC observation on either dense or sparse rows. A singular G
    /// requires the original descriptor to distinguish a pole from a
    /// removable singularity at zero.
    pub(crate) fn regular_dc_gain<I: Iterator<Item = (usize, Value)>>(
        rows: impl Fn(usize) -> Result<I, PoleZeroAnalysisError>,
        input: &[Value],
        output: &[Value],
        direct: Value,
        retained_words: usize,
        limits: ResourceLimits,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Value>, PoleZeroAnalysisError> {
        let n = input.len();
        let mut equations = ExactElimination::<()>::new(n, limits)?;
        equations.reserve_retained_words(retained_words)?;
        let coefficient = |value| {
            integer_coefficient(value).ok_or_else(|| {
                PoleZeroAnalysisError::InvalidSystem("non-finite DC coefficient".into())
            })
        };
        let row = |values: &mut dyn Iterator<Item = (usize, Value)>,
                   rhs: Value,
                   equations: &ExactElimination<()>| {
            let mut row = ExactRow::default();
            // A binary64 coefficient takes at most 2098 bits before elimination.
            equations.check_cost(160)?;
            if rhs != 0.0 {
                row.values.insert((), coefficient(-rhs)?);
            }
            for (i, value) in values {
                if value != 0.0 {
                    equations.check_cost(row.words().saturating_add(160))?;
                    row.nodes.insert(i, coefficient(value)?);
                }
            }
            Ok::<_, PoleZeroAnalysisError>(row)
        };
        for (i, &rhs) in input.iter().enumerate() {
            ensure_pole_zero_not_aborted(abort)?;
            let equation = row(&mut rows(i)?, rhs, &equations)?;
            if equations.admit(equation, 0, abort)?.is_some() {
                return Ok(None);
            }
        }
        let mut observation = row(&mut output.iter().copied().enumerate(), -direct, &equations)?;
        observation.query = coefficient(1.0)?;
        equations.reduce(&mut observation, abort)?;
        equations.check_cost(observation.words().saturating_mul(8).saturating_add(160))?;
        let numerator = observation.values.remove(&()).unwrap_or_default();
        let gain = coefficient_ratio(&numerator, &observation.query)
            .ok_or(PoleZeroAnalysisError::UnrepresentableGain { quantity: "DC" })?;
        Ok(Some(gain))
    }

    fn high_frequency_gain(
        &self,
        input: &[Value],
        output: &[Value],
        abort: &dyn AbortSignal,
    ) -> Result<Option<Value>, PoleZeroAnalysisError> {
        gain_limit(
            &self.g_matrix,
            &self.c_matrix,
            input,
            output,
            "high-frequency",
            self.limits,
            abort,
        )
    }
    /// Analyze an already reduced continuous-time SISO state-space model.
    ///
    /// Engine-level sparse descriptor reduction uses this entry point after
    /// eliminating algebraic MNA variables with sparse LU. Dense eigen work is
    /// then proportional only to the number of dynamic states, while root
    /// filtering, canonical ordering, gain, and zero extraction remain shared
    /// with the ordinary descriptor analyzer. Dense eigensolver calls are
    /// coarse cancellation regions; the signal is checked immediately before
    /// and after each one.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn analyze_state_space_with_abort(
        a: Matrix,
        b: Vec<Value>,
        c: Vec<Value>,
        d: Value,
        config: &PoleZeroConfig,
        input_label: &str,
        output_label: &str,
        limits: crate::resource::ResourceLimits,
        abort: &dyn AbortSignal,
        certify_stability: bool,
    ) -> Result<PoleZeroResult, PoleZeroAnalysisError> {
        ensure_pole_zero_not_aborted(abort)?;
        let n = a.dims().0;
        if n == 0
            || a.dims().1 != n
            || a.data.iter().any(|row| row.len() != n)
            || a.data.iter().flatten().any(|value| !value.is_finite())
            || b.len() != n
            || b.iter().any(|value| !value.is_finite())
            || c.len() != n
            || c.iter().any(|value| !value.is_finite())
            || !d.is_finite()
        {
            return Err(PoleZeroAnalysisError::InvalidSystem(
                "reduced state-space matrices and vectors must be finite and dimensionally consistent"
                    .to_string(),
            ));
        }
        // Use the same pole extraction as the unreduced descriptor. The
        // identity C fast path keeps the state matrix in physical units.
        let mut g = a.clone();
        for value in g.data.iter_mut().flatten() {
            *value = -*value;
        }
        let helper = Self::new(g, Matrix::identity(n)).with_resource_limits(limits);
        let model = StateSpaceModel { a, b, c, d };
        let mut result = PoleZeroResult::new(input_label, output_label, config.gain_unit());
        if config.compute_poles {
            ensure_pole_zero_not_aborted(abort)?;
            let mut spectrum = helper.generalized_eigenvalues(
                &helper.g_matrix,
                &helper.c_matrix,
                abort,
                Pencil::Poles { certify_stability },
            )?;
            ensure_pole_zero_not_aborted(abort)?;
            helper.ensure_roots_within_frequency_limit(&spectrum.finite, config, "pole")?;
            spectrum
                .finite
                .sort_by(|left, right| left.norm().total_cmp(&right.norm()));
            result.set_poles(spectrum);
        }
        if config.compute_zeros {
            ensure_pole_zero_not_aborted(abort)?;
            let spectrum = helper.zeros_from_state_space(&model, config, abort)?;
            ensure_pole_zero_not_aborted(abort)?;
            result.set_zeros(spectrum);
        }
        ensure_pole_zero_not_aborted(abort)?;
        result.dc_gain = dc_observation(
            &helper.g_matrix,
            &helper.c_matrix,
            &model.b,
            &model.c,
            model.d,
            limits,
            abort,
        )?;
        result.hf_gain = Some(model.d);
        result.sort_poles_by_magnitude();
        result.sort_zeros_by_magnitude();
        ensure_pole_zero_not_aborted(abort)?;
        Ok(result)
    }

    /// Compute the zero-frequency limit H(0) for a unit current drive.
    pub fn dc_gain(&self, input_node: usize, output_node: usize) -> Option<Value> {
        let n = self.num_nodes;
        let (rows, cols) = self.g_matrix.dims();
        if n == 0
            || rows != cols
            || rows != n
            || self.g_matrix.data.iter().any(|row| row.len() != n)
            || self
                .g_matrix
                .data
                .iter()
                .flatten()
                .any(|value| !value.is_finite())
            || input_node >= n
            || output_node >= n
        {
            return None;
        }

        // Create excitation vector
        let mut b = vec![0.0; n];
        b[input_node] = 1.0;

        let mut output = vec![0.0; n];
        output[output_node] = 1.0;
        dc_observation(
            &self.g_matrix,
            &self.c_matrix,
            &b,
            &output,
            0.0,
            self.limits,
            &NoAbort,
        )
        .ok()
        .flatten()
    }

    /// Run complete pole-zero analysis
    pub fn analyze(
        &self,
        config: &PoleZeroConfig,
    ) -> Result<PoleZeroResult, PoleZeroAnalysisError> {
        self.analyze_with_abort(config, &NoAbort)
    }

    /// Run complete pole-zero analysis with cooperative cancellation around
    /// each dense factorization/eigensolver phase and every major projection.
    pub fn analyze_with_abort(
        &self,
        config: &PoleZeroConfig,
        abort: &dyn AbortSignal,
    ) -> Result<PoleZeroResult, PoleZeroAnalysisError> {
        ensure_pole_zero_not_aborted(abort)?;
        self.validate_descriptor_with_abort(abort)?;
        let mut result = PoleZeroResult::new(
            &format!("node{}", config.input_pos),
            &format!("node{}", config.output_pos),
            config.gain_unit(),
        );
        ensure_pole_zero_not_aborted(abort)?;

        // Drive the same equations for roots and gains, including the sign
        // of any existing voltage-source branch reused as the input.
        let (mut input, mut output) =
            self.build_port_vectors(config)
                .ok_or(PoleZeroAnalysisError::TransferExtraction(
                    "input or output port is invalid",
                ))?;
        let voltage;
        let system = if config.input_is_current {
            self
        } else {
            (voltage, input, output) = self
                .build_voltage_input_transfer_system(config, &output)
                .ok_or(PoleZeroAnalysisError::TransferExtraction(
                    "voltage input source could not be constructed",
                ))?;
            &voltage
        };

        if config.compute_poles {
            ensure_pole_zero_not_aborted(abort)?;
            result.set_poles(system.find_poles(config, abort)?);
        }
        // The exact high-frequency observation also checks that the
        // original pencil is regular. A zeros-only request need not solve
        // the poles, which may be outside the floating-point range.
        result.hf_gain = system.high_frequency_gain(&input, &output, abort)?;
        if config.compute_zeros {
            ensure_pole_zero_not_aborted(abort)?;
            let spectrum = if self.is_direct_voltage_port_measurement(config) {
                ComputedSpectrum::exact(Vec::new(), 0, 0)?
            } else {
                // Keep the original descriptor through rank and degree
                // decisions. A second floating reduction here would undo
                // the sparse path's cancellation checks.
                let raw = system.numerator_roots_raw(&input, &output, abort)?;
                system.finalize_zero_roots(raw, config)?
            };
            result.set_zeros(spectrum);
        }

        ensure_pole_zero_not_aborted(abort)?;
        result.dc_gain = if system.c_matrix.data.iter().flatten().all(|&x| x == 0.0) {
            result.hf_gain
        } else {
            dc_observation(
                &system.g_matrix,
                &system.c_matrix,
                &input,
                &output,
                0.0,
                self.limits,
                abort,
            )?
        };
        result.sort_poles_by_magnitude();
        result.sort_zeros_by_magnitude();
        ensure_pole_zero_not_aborted(abort)?;
        Ok(result)
    }
}
