use super::*;

impl PoleZeroAnalyzer {
    pub(in crate::analysis::pole_zero) fn matrix_frobenius_norm(
        matrix: &Matrix,
        scale: Value,
    ) -> Value {
        matrix
            .data
            .iter()
            .flatten()
            .fold(0.0_f64, |norm, value| norm.hypot(*value / scale))
    }

    pub(in crate::analysis::pole_zero) fn build_port_vectors(
        &self,
        config: &PoleZeroConfig,
    ) -> Option<(Vec<Value>, Vec<Value>)> {
        let n = self.num_nodes;
        let mut input_vec: Vec<Value> = vec![0.0; n];
        let mut output_vec: Vec<Value> = vec![0.0; n];

        if config.input_pos >= n || config.output_pos >= n {
            return None;
        }

        input_vec[config.input_pos] += 1.0;
        if let Some(input_neg) = config.input_neg {
            if input_neg >= n {
                return None;
            }
            input_vec[input_neg] -= 1.0;
        }

        output_vec[config.output_pos] += 1.0;
        if let Some(output_neg) = config.output_neg {
            if output_neg >= n {
                return None;
            }
            output_vec[output_neg] -= 1.0;
        }

        let input_norm = input_vec.iter().map(|v| v.abs()).sum::<Value>();
        let output_norm = output_vec.iter().map(|v| v.abs()).sum::<Value>();
        if input_norm < 1e-15 || output_norm < 1e-15 {
            return None;
        }

        Some((input_vec, output_vec))
    }

    pub(in crate::analysis::pole_zero) fn is_direct_voltage_port_measurement(
        &self,
        config: &PoleZeroConfig,
    ) -> bool {
        if config.input_is_current {
            return false;
        }

        (config.input_pos == config.output_pos && config.input_neg == config.output_neg)
            || (config.input_pos == config.output_neg.unwrap_or(usize::MAX)
                && config.output_pos == config.input_neg.unwrap_or(usize::MAX))
    }

    pub(in crate::analysis::pole_zero) fn sort_roots(&self, roots: &mut [Complex64]) {
        roots.sort_by(|a, b| {
            let a_re = if a.re.is_finite() {
                a.re
            } else {
                f64::INFINITY
            };
            let b_re = if b.re.is_finite() {
                b.re
            } else {
                f64::INFINITY
            };
            let a_im = if a.im.is_finite() {
                a.im
            } else {
                f64::INFINITY
            };
            let b_im = if b.im.is_finite() {
                b.im
            } else {
                f64::INFINITY
            };
            a_re.total_cmp(&b_re).then_with(|| a_im.total_cmp(&b_im))
        });
    }

    /// Reject a configured root cutoff that would otherwise turn a complete
    /// eigenspectrum into a silently truncated result.
    pub(in crate::analysis::pole_zero) fn ensure_roots_within_frequency_limit(
        &self,
        roots: &[Complex64],
        config: &PoleZeroConfig,
        quantity: &'static str,
    ) -> Result<(), PoleZeroAnalysisError> {
        // Default extraction reports every numerically qualified finite root.
        // Fast internal device modes must not hit an arbitrary hidden cutoff.
        if config.max_pole_freq == Value::INFINITY {
            return Ok(());
        }
        if !config.max_pole_freq.is_finite() || config.max_pole_freq <= 0.0 {
            return Err(PoleZeroAnalysisError::InvalidSystem(
                "max_pole_freq must be positive, or positive infinity for no limit".to_string(),
            ));
        }
        let limit = config.max_pole_freq * (2.0 * PI);
        if !limit.is_finite() {
            return Err(PoleZeroAnalysisError::InvalidSystem(
                "max_pole_freq overflows when converted to angular frequency".to_string(),
            ));
        }
        let omitted = roots.iter().filter(|root| root.norm() >= limit).count();
        if omitted > 0 {
            return Err(PoleZeroAnalysisError::FrequencyLimitExceeded {
                quantity,
                omitted,
                limit,
            });
        }
        Ok(())
    }

    pub(in crate::analysis::pole_zero) fn matrix_eigen_scale(&self, matrix: &Matrix) -> Value {
        let max_abs = matrix
            .data
            .iter()
            .flatten()
            .map(|value| value.abs())
            .fold(0.0_f64, f64::max);
        if max_abs > 0.0 && max_abs.is_finite() {
            max_abs
        } else {
            1.0
        }
    }

    /// Solve in coordinates B = D^-1 A D. In an LC ladder the two
    /// off-diagonal blocks can differ by the square of the impedance.
    /// One global scale leaves the smaller block lost in the QR roundoff.
    /// Balance off-diagonal row and column maxima by reversible powers of
    /// two. This leaves diagonal damping and the characteristic roots alone.
    pub(super) fn balance_state_matrix(
        &self,
        matrix: &Matrix,
        abort: &dyn AbortSignal,
        auxiliary: bool,
    ) -> Result<(Matrix, Value, Vec<i32>), PoleZeroAnalysisError> {
        let mut scaled = matrix.clone();
        let mut powers = vec![0; matrix.rows];
        // Each local step reduces the larger exponent. Bound work even
        // on chains with weakly connected blocks.
        for _ in 0..32 {
            let mut changed = false;
            for (i, power) in powers.iter_mut().enumerate() {
                if i.is_multiple_of(64) {
                    ensure_pole_zero_not_aborted(abort)?;
                }
                let mut row: Value = 0.;
                let mut col: Value = 0.;
                for j in 0..matrix.rows {
                    if j != i {
                        row = row.max(scaled.get(i, j).abs());
                        col = col.max(scaled.get(j, i).abs());
                    }
                }
                if row == 0. || col == 0. {
                    continue;
                }
                let shift = (libm::ilogb(row) - libm::ilogb(col)) / 2;
                let reversible = |v, e: i32| libm::scalbn(libm::scalbn(v, e), -e) == v;
                if shift == 0
                    || !(0..matrix.rows).all(|j| {
                        j == i
                            || (reversible(scaled.get(i, j), -shift)
                                && reversible(scaled.get(j, i), shift))
                    })
                {
                    continue;
                }
                for j in 0..matrix.rows {
                    if j != i {
                        scaled.set(i, j, libm::scalbn(scaled.get(i, j), -shift));
                        scaled.set(j, i, libm::scalbn(scaled.get(j, i), shift));
                    }
                }
                *power += shift;
                changed = true;
            }
            if !changed {
                break;
            }
        }

        let scale = self.matrix_eigen_scale(&scaled);
        for value in scaled.data.iter_mut().flatten() {
            // Dividing directly remains finite for a subnormal scale.
            let normalized = *value / scale;
            if !normalized.is_finite() || (!auxiliary && normalized == 0.0 && *value != 0.0) {
                return Err(PoleZeroAnalysisError::EigenvalueFailure {
                    problem: "state-space scaling",
                });
            }
            *value = normalized;
        }
        Ok((scaled, scale, powers))
    }

    /// Iterative Kosaraju on the nonzero pattern. One-way connections
    /// only fill off-diagonal blocks in a block triangular permutation.
    /// A large feed-forward gain must not set the scale of either block.
    pub(super) fn diagonal_blocks(
        matrix: &Matrix,
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Vec<usize>>, PoleZeroAnalysisError> {
        let n = matrix.rows;
        let mut visited = vec![false; n];
        let mut finish = Vec::with_capacity(n);
        let mut stack = Vec::new();
        for start in 0..n {
            if std::mem::replace(&mut visited[start], true) {
                continue;
            }
            stack.push((start, 0));
            while let Some((node, next)) = stack.pop() {
                ensure_pole_zero_not_aborted(abort)?;
                if let Some(j) = (next..n).find(|&j| !visited[j] && matrix.get(node, j) != 0.) {
                    stack.push((node, j + 1));
                    visited[j] = true;
                    stack.push((j, 0));
                } else {
                    finish.push(node);
                }
            }
        }
        let mut blocks = Vec::new();
        visited.fill(false);
        for start in finish.into_iter().rev() {
            if std::mem::replace(&mut visited[start], true) {
                continue;
            }
            let mut block = vec![start];
            let mut at = 0;
            while at < block.len() {
                ensure_pole_zero_not_aborted(abort)?;
                for (j, seen) in visited.iter_mut().enumerate() {
                    if !*seen && matrix.get(j, block[at]) != 0. {
                        *seen = true;
                        block.push(j);
                    }
                }
                at += 1;
            }
            blocks.push(block);
        }
        Ok(blocks)
    }
}
