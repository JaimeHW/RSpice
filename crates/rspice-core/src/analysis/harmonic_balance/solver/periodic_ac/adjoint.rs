//! The transposed periodic small-signal solve every adjoint readout shares.
//!
//! One solve `Y^T a = p` per observation `p` gives the transfer from a unit
//! excitation at every (unknown, sideband) of the window to that observation:
//! `p^T Y^-1 b = a^T b` for any excitation `b`. Periodic noise folds source
//! spectra through these adjoints; a periodic transfer function reads every
//! source's excitation off them. Both read the same certified solve.

use super::*;

/// One observation a transposed solve is driven by: a weighted sum of solved
/// unknowns, each read at one sideband of the window.
#[derive(Debug, Clone)]
pub(crate) struct PeriodicObservation {
    /// Observation response to one radian of phase shift of the full orbit.
    /// Read only when an autonomous orbit borders the operator.
    pub phase_response: Option<Complex64>,
    /// `(unknown, sideband, weight)`, with the MNA unknowns ordered as the
    /// lifted system orders them: nodes first, then branches.
    pub terms: Vec<(usize, i32, Complex64)>,
}

/// Certified plain-transpose adjoints, one per observation.
pub(crate) struct PeriodicAdjoints {
    /// Observation-major, then MNA-unknown-major, then sideband-min to
    /// sideband-max of the solved window.
    pub values: Vec<Complex64>,
    /// Lifted unknowns in one adjoint: MNA unknowns times sidebands.
    pub size: usize,
    /// Sidebands in the solved window.
    pub sidebands: usize,
}

type ResistorColumns = BTreeMap<[usize; 2], Vec<(usize, Value)>>;

/// Reuse the resistor equations of one driven, fixed-window adjoint sweep.
/// Ordinary transfers only read their two terminal gains.
#[derive(Default)]
pub(crate) struct PeriodicCurrentTransfer {
    columns: Option<ResistorColumns>,
}

impl PeriodicCurrentTransfer {
    /// A recovered difference needs a static resistor branch column.
    /// Skip even the cancellation check on nodal-only systems.
    pub(crate) fn may_recover(solver: &HbSolver) -> bool {
        !solver.periodic_mna_branches.is_empty() && solver.exact_periodic_networks.is_empty()
    }

    #[inline]
    pub(crate) fn difference<E>(
        &mut self,
        solver: &HbSolver,
        [p, n]: [usize; 2],
        read: impl Fn(usize) -> Result<Complex64, E>,
    ) -> Result<Complex64, E> {
        let (a, b) = (read(p)?, read(n)?);
        if !Self::may_recover(solver) || !crate::analysis::ac::cancellation(a, b) {
            return Ok(a - b);
        }
        self.recover(solver, [p, n], [a, b], read)
    }

    #[cold]
    pub(super) fn recover<E>(
        &mut self,
        solver: &HbSolver,
        [p, n]: [usize; 2],
        [a, b]: [Complex64; 2],
        read: impl Fn(usize) -> Result<Complex64, E>,
    ) -> Result<Complex64, E> {
        let columns = self
            .columns
            .get_or_insert_with(|| solver.adjoint_resistor_columns());
        let equation = columns
            .get(&[p, n])
            .map(|terms| (terms, 1.0))
            .or_else(|| columns.get(&[n, p]).map(|terms| (terms, -1.0)));
        if let Some((terms, sign)) = equation {
            let mut sum = Complex64::ZERO;
            let mut rest = Complex64::ZERO;
            let mut scale = 0.0;
            for &(row, weight) in terms {
                let term = read(row)? * weight;
                scale += term.re.abs().max(term.im.abs());
                crate::numerics::compensated_add(&mut sum.re, &mut rest.re, term.re);
                crate::numerics::compensated_add(&mut sum.im, &mut rest.im, term.im);
            }
            if scale < a.re.abs().max(a.im.abs()) {
                return Ok((sum + rest) * sign);
            }
        }
        Ok(a - b)
    }
}

impl HbSolver {
    /// For a driven voltage observation (or a voltage-source branch current),
    /// the resistor branch column of Y has zero transpose drive. Consequently
    /// `a[p] - a[n] = R a[branch] - sum(control * a[row])` at each sideband.
    /// Keep only columns with no coupling beyond these static coefficients.
    /// Read after a solve and reuse only over the same linearization window.
    fn adjoint_resistor_columns(&self) -> ResistorColumns {
        let mut columns = BTreeMap::new();
        if !PeriodicCurrentTransfer::may_recover(self) {
            return columns;
        }
        let mut coupled = std::collections::BTreeSet::new();
        if self.has_nonlinear_devices() {
            let Some(kept) = &self.kept_small_signal_spectra else {
                return columns;
            };
            for &(_, column, _) in kept
                .spectra
                .conductance
                .iter()
                .chain(&kept.spectra.capacitance)
            {
                if column >= self.num_nodes {
                    coupled.insert(column);
                }
            }
        }
        coupled.extend(
            self.exact_mna_inductance_entries
                .iter()
                .map(|entry| entry.1),
        );
        let resistor = |column: usize| {
            let index = column.checked_sub(self.num_nodes)?;
            let ExactMnaBranch::Resistor {
                node_pos,
                node_neg,
                small_signal_resistance,
                ..
            } = self.periodic_mna_branches.get(index)?
            else {
                return None;
            };
            let nodes = [node_pos.checked_sub(1)?, node_neg.checked_sub(1)?];
            (!coupled.contains(&column)).then_some((nodes, *small_signal_resistance))
        };
        for index in 0..self.periodic_mna_branches.len() {
            let column = self.num_nodes + index;
            if let Some((nodes, resistance)) = resistor(column) {
                columns
                    .entry(nodes)
                    .or_insert_with(|| vec![(column, resistance)]);
            }
        }
        for &(row, column, gain) in &self.exact_mna_static_entries {
            if let Some((nodes, _)) = resistor(column)
                && let Some(terms) = columns.get_mut(&nodes)
                && terms.first().is_some_and(|term| term.0 == column)
            {
                terms.push((row, -gain));
            }
        }
        columns
    }

    /// Solve the transposed sideband-coupled system once per observation.
    ///
    /// `autonomous_tolerance` borders the operator with a retained
    /// autonomous orbit's neutral phase mode; a driven orbit passes `None`.
    /// A matrix-free candidate is published only after an independent
    /// componentwise certificate, and a candidate it refuses is solved
    /// directly on the sparse system assembled from the operator's entries.
    pub(crate) fn solve_periodic_adjoints(
        &mut self,
        state: &HbSolverState,
        window: PeriodicSidebandWindow,
        outputs: &[PeriodicObservation],
        autonomous_tolerance: Option<Value>,
        abort: &dyn AbortSignal,
    ) -> Result<PeriodicAdjoints, HbError> {
        if abort.is_aborted() {
            return Err(HbError::Aborted);
        }
        let PeriodicSidebandWindow {
            offset_hz,
            sideband_min,
            sideband_max,
        } = window;
        let n = self.num_nodes;
        if !offset_hz.is_finite() || offset_hz < 0.0 {
            return Err(HbError::InvalidCircuit(format!(
                "the periodic small-signal offset frequency must be finite and non-negative, \
                 got {offset_hz}"
            )));
        }
        if outputs.is_empty() {
            return Err(HbError::InvalidCircuit(
                "a periodic adjoint solve needs at least one observation".into(),
            ));
        }
        validate_periodic_state(state, n, "periodic adjoint")?;
        let num_unknowns = n
            .checked_add(self.periodic_mna_branches.len())
            .ok_or_else(|| {
                HbError::InvalidCircuit(
                    "the periodic node and branch count overflows usize".to_string(),
                )
            })?;
        for observation in outputs {
            for &(unknown, sideband, weight) in &observation.terms {
                if !complex_is_finite(weight) {
                    return Err(HbError::InvalidCircuit(
                        "a periodic observation has a non-finite weight".into(),
                    ));
                }
                if unknown >= num_unknowns {
                    return Err(HbError::InvalidCircuit(
                        "a periodic observation names an unknown outside the circuit".into(),
                    ));
                }
                if sideband < sideband_min || sideband > sideband_max {
                    return Err(HbError::InvalidCircuit(
                        "the sideband window must hold every observed sideband".into(),
                    ));
                }
            }
        }
        let (s, size, span) = periodic_sideband_geometry(
            "periodic adjoint",
            num_unknowns,
            sideband_min,
            sideband_max,
        )?;
        if size == 0 {
            return Err(HbError::InvalidCircuit(
                "a periodic adjoint solve needs at least one circuit unknown".to_string(),
            ));
        }

        let spectra = self.small_signal_spectra(state, span.max(self.num_harmonics))?;
        let operator = PeriodicConversionOperator {
            num_nodes: n,
            num_sidebands: s,
            sideband_min,
            offset_hz,
            fundamental_hz: self.config.fundamental_freq,
            g_matrix: &self.periodic_g_matrix,
            c_matrix: &self.c_matrix,
            l_matrix: &self.l_matrix,
            mna_branches: &self.periodic_mna_branches,
            mna_static_entries: &self.exact_mna_static_entries,
            mna_inductance_entries: &self.exact_mna_inductance_entries,
            periodic_networks: &self.exact_periodic_networks,
            g_spectra: &spectra.conductance,
            c_spectra: &spectra.capacitance,
        };
        operator.validate("periodic adjoint")?;
        let neutral = autonomous_tolerance
            .map(|tolerance| NeutralPhaseOperator::new(&operator, state, tolerance, abort))
            .transpose()?;
        let adjoint_operator: &dyn NoiseAdjointOperator = match &neutral {
            Some(neutral) => neutral,
            None => &operator,
        };
        let solve_size = adjoint_operator.dimension();
        let try_krylov =
            self.config.use_krylov || solve_size >= super::super::krylov::KRYLOV_AUTO_THRESHOLD;

        let adjoint_len = outputs.len().checked_mul(size).ok_or_else(|| {
            HbError::InvalidCircuit("the periodic adjoints overflow this platform".into())
        })?;
        let mut adjoints = try_zeroed_complex_values(adjoint_len, "periodic adjoints")?;
        let restart =
            super::super::krylov::bounded_gmres_restart(self.config.gmres_restart, solve_size);
        let wide = try_krylov
            .then(|| WideWindow::new(&operator, neutral.as_ref(), true, &spectra.memory, restart))
            .flatten();
        let pairwise = try_krylov && wide.is_none();
        let preconditioner = if pairwise {
            Some(NoisePreconditioner {
                base: PeriodicPreconditioner::build(&operator, true)?,
                base_size: size,
                bordered: neutral.is_some(),
            })
        } else {
            None
        };
        let transpose = if try_krylov {
            None
        } else {
            Some(adjoint_operator.noise_dense_transpose())
        };
        let reach = pairwise.then(|| {
            SidebandReach::new(solve_size, s, true, |visitor| {
                adjoint_operator.visit_noise_entries(visitor);
            })
        });
        let mut direct = None;
        for (channel, output) in outputs.iter().enumerate() {
            if abort.is_aborted() {
                return Err(HbError::Aborted);
            }
            let mut rhs =
                try_zeroed_complex_values(solve_size, "periodic adjoint right-hand side")?;
            for &(unknown, sideband, weight) in &output.terms {
                let band = usize::try_from(i64::from(sideband) - i64::from(sideband_min)).map_err(
                    |_| {
                        HbError::InvalidCircuit(
                            "an observed sideband index exceeds this platform".into(),
                        )
                    },
                )?;
                rhs[unknown * s + band] += weight;
            }
            adjoint_operator.prepare_noise_rhs(&mut rhs, output.phase_response)?;
            if rhs.iter().any(|value| !complex_is_finite(*value)) {
                return Err(HbError::InvalidCircuit(
                    "a periodic adjoint right-hand side overflowed".into(),
                ));
            }
            let solution = if let Some(wide) = &wide {
                match wide.solve(&rhs, abort)? {
                    Some(solution) => solution,
                    None => {
                        Self::solve_periodic_adjoint_directly(adjoint_operator, &rhs, &mut direct)?
                    }
                }
            } else if let Some(preconditioner) = &preconditioner {
                let outcome = super::super::krylov::gmres(
                    &|input| adjoint_operator.apply_noise_transpose(input),
                    preconditioner,
                    &rhs,
                    restart,
                    6,
                );
                let outcome = refine_krylov_candidate(
                    &|input| adjoint_operator.apply_noise_transpose(input),
                    &|visitor| adjoint_operator.visit_noise_entries(visitor),
                    preconditioner,
                    &rhs,
                    reach.as_ref(),
                    outcome,
                    restart,
                    abort,
                )?;
                self.qualify_periodic_noise_adjoint(adjoint_operator, &rhs, outcome, &mut direct)?
            } else {
                self.solve_complex_linear_system(
                    transpose.as_ref().ok_or_else(|| {
                        HbError::InvalidCircuit(
                            "the periodic adjoint's direct matrix is missing".into(),
                        )
                    })?,
                    &rhs,
                )?
            };
            adjoints[channel * size..(channel + 1) * size].copy_from_slice(&solution[..size]);
        }
        Ok(PeriodicAdjoints {
            values: adjoints,
            size,
            sidebands: s,
        })
    }
}
