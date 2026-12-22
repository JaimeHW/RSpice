//! Full nonlinear harmonic-balance Newton iteration helpers.

use super::*;
use crate::solver::convergence::{PseudoTransient, SourceStepper};
use crate::solver::limit_pn_voltage;
use std::f64::consts::PI;

type PeriodicSpectrum = (usize, usize, Vec<Complex64>);

/// Extend each coupling spectrum to `span` with the coefficients a grid of
/// `grid_points` samples aliases there.
///
/// The collocation residual multiplies sampled waveforms on that grid, so its
/// exact Jacobian couples harmonics `k` and `m` through the grid's DFT
/// coefficient at `k + m`. Above the grid's last harmonic `(grid_points-1)/2`
/// that coefficient is the conjugate of the one at `grid_points - (k + m)`;
/// it is not zero. A minimal `2N+1` grid (an explicit Xyce `NUMFREQ`) needs
/// every Hankel coupling past harmonic N from this identity. Xyce applies its
/// Jacobian through the same grid (an inverse transform, the sampled dF/dx and
/// dQ/dx, a forward transform: N_LOA_HBLoader.C:264-301), so it carries these
/// couplings implicitly. An oversampled grid already resolves `span` and is
/// left unchanged.
fn unfold_collocation_spectra(spectra: &mut [PeriodicSpectrum], grid_points: usize, span: usize) {
    let resolved = (grid_points - 1) / 2 + 1;
    for (_, _, spectrum) in spectra {
        if spectrum.len() != resolved || span < resolved {
            continue;
        }
        for index in resolved..=span.min(grid_points - 1) {
            // An even grid's Nyquist coefficient is not retained.
            let Some(image) = spectrum.get(grid_points - index).map(Complex64::conj) else {
                break;
            };
            spectrum.push(image);
        }
    }
}

#[inline]
fn exact_krylov_dense_recovery_allowed(size: usize, error: &rspice_matrix::SolverError) -> bool {
    size < super::krylov::KRYLOV_AUTO_THRESHOLD
        && matches!(
            error,
            rspice_matrix::SolverError::ConvergenceFailed(_)
                | rspice_matrix::SolverError::InaccurateSolution(_)
        )
}

#[derive(Debug)]
struct HbNewtonStep {
    node_voltages: Vec<Vec<Complex64>>,
    branch_currents: Vec<Vec<Complex64>>,
}

/// The right-hand side an exact Newton solve takes. Only the `idtmod`
/// phases of Verilog-A ask for a held or a unit one.
#[derive(Clone, Copy)]
#[cfg_attr(not(feature = "veriloga"), allow(dead_code))]
enum ExactRhs<'a> {
    /// The residual's, `-R`.
    Residual,
    /// The residual's, with the DC equation of each of these augmented rows
    /// at zero: the step that holds the unknowns those rows fix.
    Held(&'a [usize]),
    /// One on the DC equation of this augmented row and zero elsewhere: the
    /// column of the inverse that moves that row's unknown alone.
    Unit(usize),
}

/// Armijo sufficient-decrease constant of the HB residual line search.
const HB_ARMIJO_C: Value = 1e-4;

/// The largest change a Newton step may make to a generated compact model's
/// node voltage at any instant of the period: the transient's own voltage
/// step limit (`MAX_DELTA_VOLTAGE_LIMIT`), which it applies whenever no
/// device limits its junctions itself. Harmonic balance samples those models
/// without `$limit`, so it limits their nodes this way instead.
#[cfg(feature = "veriloga-builtins-base")]
pub(super) const GENERATED_STEP_LIMIT: Value = 0.5;

/// Outcome of trying an undamped Newton step.
enum FullNewtonStep {
    /// The state holds the full step and its residual.
    Accepted,
    /// The state and residual are back at the iterate for the line search.
    Rejected,
}

#[derive(Debug, Clone)]
struct HbNewtonCheckpoint {
    node_voltages: Vec<Vec<Complex64>>,
    branch_currents: Vec<Vec<Complex64>>,
}

/// Exact real-split HB Jacobian as an operator.  Storage is proportional to
/// the sparse linear stamps plus the device coupling spectra; the global
/// `(nodes * harmonics)^2` matrix is never materialized.
struct ExactHbOperator<'a> {
    num_nodes: usize,
    num_components: usize,
    real_width: usize,
    omega0: Value,
    gmin: Value,
    non_electrical_nodes: &'a [usize],
    g_matrix: &'a [(usize, usize, Value)],
    c_matrix: &'a [(usize, usize, Value)],
    l_matrix: &'a [(usize, usize, Value)],
    g_spectra: &'a [PeriodicSpectrum],
    c_spectra: &'a [PeriodicSpectrum],
    mna_branches: &'a [ExactMnaBranch],
    mna_static_entries: &'a [(usize, usize, Value)],
    mna_inductance_entries: &'a [(usize, usize, Value)],
    periodic_networks: &'a [ExactPeriodicNetwork],
}

impl ExactHbOperator<'_> {
    #[inline]
    fn entity_count(&self) -> usize {
        self.num_nodes + self.mna_branches.len()
    }

    #[inline]
    fn re_idx(&self, entity: usize, harmonic: usize) -> usize {
        if harmonic == 0 {
            entity * self.real_width
        } else {
            entity * self.real_width + 2 * harmonic - 1
        }
    }

    #[inline]
    fn im_idx(&self, entity: usize, harmonic: usize) -> usize {
        entity * self.real_width + 2 * harmonic
    }

    fn validate(&self) -> Result<(), HbError> {
        let expected_width = self
            .num_components
            .checked_mul(2)
            .and_then(|value| value.checked_sub(1))
            .ok_or_else(|| {
                HbError::InvalidCircuit(
                    "exact HB operator harmonic layout exceeds this platform".to_string(),
                )
            })?;
        if self.num_components == 0 || self.real_width != expected_width {
            return Err(HbError::InvalidCircuit(format!(
                "exact HB operator real width {} does not match {} harmonic components",
                self.real_width, self.num_components
            )));
        }
        if !self.omega0.is_finite()
            || self.omega0 <= 0.0
            || !self.gmin.is_finite()
            || self.gmin < 0.0
        {
            return Err(HbError::InvalidCircuit(
                "exact HB operator frequency/GMIN is non-finite or outside its valid range"
                    .to_string(),
            ));
        }
        if self
            .non_electrical_nodes
            .iter()
            .any(|&node| node >= self.num_nodes)
            || self
                .non_electrical_nodes
                .windows(2)
                .any(|pair| pair[0] >= pair[1])
        {
            return Err(HbError::InvalidCircuit(
                "exact HB physical-state node registry is malformed".into(),
            ));
        }
        for (kind, entries) in [
            ("conductance", self.g_matrix),
            ("capacitance", self.c_matrix),
            ("legacy inductance", self.l_matrix),
        ] {
            if let Some(&(row, column, value)) = entries.iter().find(|(row, column, value)| {
                *row >= self.num_nodes || *column >= self.num_nodes || !value.is_finite()
            }) {
                return Err(HbError::InvalidCircuit(format!(
                    "exact HB {kind} operator entry ({row}, {column}, {value}) is malformed"
                )));
            }
        }
        for (kind, spectra) in [
            ("conductance", self.g_spectra),
            ("capacitance", self.c_spectra),
        ] {
            if let Some((row, column, _)) = spectra.iter().find(|(row, column, spectrum)| {
                *row >= self.entity_count()
                    || *column >= self.entity_count()
                    || spectrum
                        .iter()
                        .any(|value| !value.re.is_finite() || !value.im.is_finite())
            }) {
                return Err(HbError::InvalidCircuit(format!(
                    "exact HB periodic {kind} operator stamp ({row}, {column}) is malformed or non-finite"
                )));
            }
        }
        for (index, branch) in self.mna_branches.iter().enumerate() {
            let expected_ordinal = index.checked_add(1).ok_or_else(|| {
                HbError::InvalidCircuit(
                    "exact HB canonical branch ordinal exceeds this platform".to_string(),
                )
            })?;
            let (ordinal, node_pos, node_neg) = branch.ordinal_and_terminals();
            if ordinal != expected_ordinal
                || node_pos > self.num_nodes
                || node_neg > self.num_nodes
                || (node_pos == node_neg && !branch.has_no_terminals())
                || matches!(branch, ExactMnaBranch::Inductor { inductance, .. } if !inductance.is_finite() || *inductance == 0.0)
                || matches!(branch, ExactMnaBranch::Resistor { resistance, small_signal_resistance, .. } if !resistance.is_finite() || !small_signal_resistance.is_finite())
            {
                return Err(HbError::InvalidCircuit(format!(
                    "exact HB canonical MNA branch {index} is malformed"
                )));
            }
        }
        let unknowns = self.entity_count();
        if let Some(&(row, column, value)) =
            self.mna_static_entries.iter().find(|(row, column, value)| {
                *row >= unknowns || *column >= unknowns || !value.is_finite()
            })
        {
            return Err(HbError::InvalidCircuit(format!(
                "exact HB controlled-source operator entry ({row}, {column}, {value}) is malformed for {unknowns} unknowns"
            )));
        }
        if let Some(&(row, column, inductance)) =
            self.mna_inductance_entries
                .iter()
                .find(|(row, column, inductance)| {
                    *row < self.num_nodes
                        || *column < self.num_nodes
                        || *row >= unknowns
                        || *column >= unknowns
                        || *row == *column
                        || !inductance.is_finite()
                })
        {
            return Err(HbError::InvalidCircuit(format!(
                "exact HB mutual-inductance operator entry ({row}, {column}, {inductance}) is malformed for {unknowns} unknowns"
            )));
        }
        for (entry, &(_, _, inductance)) in self.mna_inductance_entries.iter().enumerate() {
            for harmonic in 1..self.num_components {
                let impedance = self.omega0 * harmonic as Value * inductance;
                if !impedance.is_finite() || (inductance != 0.0 && impedance == 0.0) {
                    return Err(HbError::InvalidCircuit(format!(
                        "exact HB mutual-inductance operator entry #{entry} has non-representable impedance at harmonic {harmonic}"
                    )));
                }
            }
        }
        for network in self.periodic_networks {
            for harmonic in 0..self.num_components {
                network.try_visit_direct_entries(
                    self.omega0 * harmonic as Value,
                    unknowns,
                    |_, _, _| {},
                )?;
            }
        }
        Ok(())
    }

    fn emit_entry(
        visitor: &mut dyn FnMut(usize, usize, Value),
        row: usize,
        column: usize,
        value: Value,
    ) {
        if value != 0.0 {
            visitor(row, column, value);
        }
    }

    /// Visit the realified entries contributed by a complex-linear term
    /// `y[row,k] += value * x[column,l]`.
    fn visit_linear_term(
        &self,
        row_entity: usize,
        row_harmonic: usize,
        column_entity: usize,
        column_harmonic: usize,
        value: Complex64,
        visitor: &mut dyn FnMut(usize, usize, Value),
    ) {
        let row_re = self.re_idx(row_entity, row_harmonic);
        let column_re = self.re_idx(column_entity, column_harmonic);
        Self::emit_entry(visitor, row_re, column_re, value.re);
        if column_harmonic > 0 {
            Self::emit_entry(
                visitor,
                row_re,
                self.im_idx(column_entity, column_harmonic),
                -value.im,
            );
        }
        if row_harmonic > 0 {
            let row_im = self.im_idx(row_entity, row_harmonic);
            Self::emit_entry(visitor, row_im, column_re, value.im);
            if column_harmonic > 0 {
                Self::emit_entry(
                    visitor,
                    row_im,
                    self.im_idx(column_entity, column_harmonic),
                    value.re,
                );
            }
        }
    }

    /// Visit the realified entries contributed by an antilinear term
    /// `y[row,k] += value * conj(x[column,m])`.
    fn visit_antilinear_term(
        &self,
        row_entity: usize,
        row_harmonic: usize,
        column_entity: usize,
        column_harmonic: usize,
        value: Complex64,
        visitor: &mut dyn FnMut(usize, usize, Value),
    ) {
        debug_assert!(column_harmonic > 0);
        let row_re = self.re_idx(row_entity, row_harmonic);
        let column_re = self.re_idx(column_entity, column_harmonic);
        let column_im = self.im_idx(column_entity, column_harmonic);
        Self::emit_entry(visitor, row_re, column_re, value.re);
        Self::emit_entry(visitor, row_re, column_im, value.im);
        if row_harmonic > 0 {
            let row_im = self.im_idx(row_entity, row_harmonic);
            Self::emit_entry(visitor, row_im, column_re, value.im);
            Self::emit_entry(visitor, row_im, column_im, -value.re);
        }
    }

    /// Stream the exact realified Jacobian entries without materializing the
    /// global matrix. The same stream drives the preconditioner blocks and the
    /// independent componentwise backward-error certificate.
    fn visit_entries(&self, mut visitor: impl FnMut(usize, usize, Value)) {
        self.visit_linear_entries(&mut visitor);
        self.visit_spectral_entries(&mut visitor);
    }

    /// Stream the per-harmonic entries: the linear network, GMIN and the MNA
    /// branches.
    fn visit_linear_entries(&self, visitor: &mut dyn FnMut(usize, usize, Value)) {
        let n = self.num_nodes;
        let h = self.num_components;
        for k in 0..h {
            let omega_k = (k as Value) * self.omega0;
            let jw = Complex64::new(0.0, omega_k);
            for &(i, j, g) in self.g_matrix {
                if i < n && j < n {
                    self.visit_linear_term(i, k, j, k, Complex64::new(-g, 0.0), visitor);
                }
            }
            for &(i, j, c) in self.c_matrix {
                if i < n && j < n {
                    self.visit_linear_term(i, k, j, k, -jw * c, visitor);
                }
            }
            for &(i, j, l) in self.l_matrix {
                if i < n && j < n && l.abs() > 1e-30 {
                    let admittance = if k == 0 {
                        Complex64::new(inductor_dc_short_admittance(l), 0.0)
                    } else {
                        Complex64::new(0.0, -1.0 / (omega_k * l))
                    };
                    self.visit_linear_term(i, k, j, k, -admittance, visitor);
                }
            }
            for node in 0..n {
                if self.non_electrical_nodes.binary_search(&node).is_ok() {
                    continue;
                }
                self.visit_linear_term(node, k, node, k, Complex64::new(-self.gmin, 0.0), visitor);
            }

            for (branch_index, branch) in self.mna_branches.iter().enumerate() {
                let branch_entity = n + branch_index;
                let (_, node_pos, node_neg) = branch.ordinal_and_terminals();
                if node_pos > 0 {
                    let node = node_pos - 1;
                    self.visit_linear_term(
                        node,
                        k,
                        branch_entity,
                        k,
                        Complex64::new(-1.0, 0.0),
                        visitor,
                    );
                    if !matches!(
                        branch,
                        ExactMnaBranch::ConstitutivePort { .. }
                            | ExactMnaBranch::AuxiliaryState { .. }
                    ) {
                        self.visit_linear_term(
                            branch_entity,
                            k,
                            node,
                            k,
                            Complex64::new(-1.0, 0.0),
                            visitor,
                        );
                    }
                }
                if node_neg > 0 {
                    let node = node_neg - 1;
                    self.visit_linear_term(
                        node,
                        k,
                        branch_entity,
                        k,
                        Complex64::new(1.0, 0.0),
                        visitor,
                    );
                    if !matches!(
                        branch,
                        ExactMnaBranch::ConstitutivePort { .. }
                            | ExactMnaBranch::AuxiliaryState { .. }
                    ) {
                        self.visit_linear_term(
                            branch_entity,
                            k,
                            node,
                            k,
                            Complex64::new(1.0, 0.0),
                            visitor,
                        );
                    }
                }
                if let ExactMnaBranch::Inductor { inductance, .. } = branch {
                    self.visit_linear_term(
                        branch_entity,
                        k,
                        branch_entity,
                        k,
                        jw * *inductance,
                        visitor,
                    );
                }
                if let ExactMnaBranch::Resistor { resistance, .. } = branch {
                    self.visit_linear_term(
                        branch_entity,
                        k,
                        branch_entity,
                        k,
                        Complex64::new(*resistance, 0.0),
                        visitor,
                    );
                }
            }
            for &(row, column, value) in self.mna_static_entries {
                self.visit_linear_term(row, k, column, k, Complex64::new(-value, 0.0), visitor);
            }
            for &(row, column, inductance) in self.mna_inductance_entries {
                self.visit_linear_term(row, k, column, k, jw * inductance, visitor);
            }
            for network in self.periodic_networks {
                network
                    .try_visit_direct_entries(jw.im, self.entity_count(), |row, column, value| {
                        self.visit_linear_term(row, k, column, k, -value, visitor);
                    })
                    .expect("validated exact HB distributed network remains representable");
            }
        }
    }

    /// Stream the periodic conductance and charge couplings, the part of the
    /// operator whose entry count grows with the square of the harmonic count.
    fn visit_spectral_entries(&self, visitor: &mut dyn FnMut(usize, usize, Value)) {
        let h = self.num_components;
        for &(i, j, ref spectrum) in self.g_spectra {
            for k in 0..h {
                for l in 0..h {
                    let diff = k as isize - l as isize;
                    if let Some(&coefficient) = spectrum.get(diff.unsigned_abs()) {
                        let coefficient = if diff >= 0 {
                            coefficient
                        } else {
                            coefficient.conj()
                        };
                        self.visit_linear_term(i, k, j, l, -coefficient, visitor);
                    }
                }
                for m in 1..h {
                    if let Some(&coefficient) = spectrum.get(k + m) {
                        self.visit_antilinear_term(i, k, j, m, -coefficient, visitor);
                    }
                }
            }
        }
        for &(i, j, ref spectrum) in self.c_spectra {
            for k in 0..h {
                let jw = Complex64::new(0.0, (k as Value) * self.omega0);
                for l in 0..h {
                    let diff = k as isize - l as isize;
                    if let Some(&coefficient) = spectrum.get(diff.unsigned_abs()) {
                        let coefficient = if diff >= 0 {
                            coefficient
                        } else {
                            coefficient.conj()
                        };
                        self.visit_linear_term(i, k, j, l, -jw * coefficient, visitor);
                    }
                }
                for m in 1..h {
                    if let Some(&coefficient) = spectrum.get(k + m) {
                        self.visit_antilinear_term(i, k, j, m, -jw * coefficient, visitor);
                    }
                }
            }
        }
    }

    /// The streamed product, the reference [`CollocationCouplings::apply`]
    /// reproduces and the product a stalled refinement falls back to.
    fn apply(&self, input: &[Complex64]) -> Vec<Complex64> {
        let size = self.entity_count() * self.real_width;
        debug_assert_eq!(input.len(), size);
        let mut output = vec![Complex64::new(0.0, 0.0); size];
        self.visit_entries(|row, column, value| {
            output[row] += value * input[column];
        });
        output
    }

    /// The realified rows that hold exactly one nonzero coefficient, each
    /// with that coefficient's column: a grounded ideal voltage source, a
    /// grounded inductor at DC, or a node whose harmonic-0 row is a lone
    /// conductance.
    fn one_entry_rows(&self) -> Vec<(usize, usize)> {
        const EMPTY: usize = usize::MAX;
        const COUPLED: usize = usize::MAX - 1;
        let size = self.entity_count() * self.real_width;
        let mut columns = vec![EMPTY; size];
        let mut sums = vec![0.0; size];
        self.visit_entries(|row, column, value| {
            if value == 0.0 {
                return;
            }
            match columns[row] {
                EMPTY => {
                    columns[row] = column;
                    sums[row] = value;
                }
                COUPLED => {}
                existing if existing == column => sums[row] += value,
                _ => columns[row] = COUPLED,
            }
        });
        columns
            .into_iter()
            .zip(sums)
            .enumerate()
            .filter(|&(_, (column, sum))| column < COUPLED && sum != 0.0)
            .map(|(row, (column, _))| (row, column))
            .collect()
    }

    /// Canonicalize exact homogeneous one-entry rows before a full streamed
    /// certificate is formed. When a row with a single nonzero coefficient
    /// has an exactly zero RHS, its coordinate is mathematically zero;
    /// spelling it as positive zero avoids treating Krylov roundoff as a
    /// componentwise error of one in that homogeneous row.
    ///
    /// This is deliberately exact: rows with a nonzero RHS, or with two
    /// coupled coordinates, are left untouched.
    fn project_homogeneous_one_entry_rows(
        &self,
        one_entry_rows: &[(usize, usize)],
        solution: &mut [Complex64],
        rhs: &[Complex64],
    ) {
        debug_assert_eq!(solution.len(), self.entity_count() * self.real_width);
        debug_assert_eq!(rhs.len(), solution.len());
        let zero = Complex64::new(0.0, 0.0);
        for &(row, column) in one_entry_rows {
            if rhs[row] == zero {
                solution[column] = zero;
            }
        }
    }

    /// The coordinates an exactly homogeneous right-hand side fixes at zero:
    /// the one-entry rows now, and the equations that reach no excited
    /// equation once a candidate fails its certificate.
    fn homogeneous_rows(&self) -> ExactHomogeneousRows {
        ExactHomogeneousRows {
            one_entry_rows: self.one_entry_rows(),
            dependents: std::cell::OnceCell::new(),
        }
    }

    /// For each realified unknown, the other equations that name it with a
    /// nonzero coefficient.
    fn row_dependents(&self) -> ExactRowDependents {
        let size = self.entity_count() * self.real_width;
        let mut offsets = vec![0; size + 1];
        self.visit_entries(|row, column, value| {
            if value != 0.0 && row != column {
                offsets[column + 1] += 1;
            }
        });
        for column in 0..size {
            offsets[column + 1] += offsets[column];
        }
        let mut next = offsets[..size].to_vec();
        let mut rows = vec![0; offsets[size]];
        self.visit_entries(|row, column, value| {
            if value != 0.0 && row != column {
                rows[next[column]] = row;
                next[column] += 1;
            }
        });
        ExactRowDependents { offsets, rows }
    }

    /// Zero every unknown whose equation reaches no excited equation, and say
    /// whether that changed the candidate. No equation of that closed set
    /// names an unknown outside it, so with its right-hand side exactly zero
    /// its exact solution is zero: the system is block triangular, and its
    /// diagonal block is nonsingular when the system is. A gate network that
    /// no model current loads, as on a HEMT whose gate draws nothing, is such
    /// a set at every harmonic its source does not drive: the
    /// transconductance names the gate from the drain's equation, but no gate
    /// equation names the drain. Krylov roundoff there, carried in through
    /// the preconditioner's pivoting, is a componentwise error of one however
    /// small it is.
    fn project_unexcited_rows(
        dependents: &ExactRowDependents,
        solution: &mut [Complex64],
        rhs: &[Complex64],
    ) -> bool {
        let zero = Complex64::new(0.0, 0.0);
        let mut reached = rhs.iter().map(|value| *value != zero).collect::<Vec<_>>();
        let mut pending = (0..rhs.len())
            .filter(|&row| reached[row])
            .collect::<Vec<_>>();
        while let Some(column) = pending.pop() {
            for &row in &dependents.rows[dependents.offsets[column]..dependents.offsets[column + 1]]
            {
                if !reached[row] {
                    reached[row] = true;
                    pending.push(row);
                }
            }
        }
        let mut changed = false;
        for (value, _) in solution
            .iter_mut()
            .zip(&reached)
            .filter(|(_, reached)| !**reached)
        {
            changed |= *value != zero;
            *value = zero;
        }
        changed
    }

    /// Assemble only the independent per-harmonic diagonal blocks used by
    /// the block-Jacobi preconditioner.  This costs O(H*N^2), not
    /// O((H*N)^2), and includes the exact same-harmonic Hankel coupling.
    fn harmonic_blocks(&self) -> Vec<Vec<Complex64>> {
        let entities = self.entity_count();
        let h = self.num_components;
        let mut blocks = (0..h)
            .map(|harmonic| {
                let size = if harmonic == 0 {
                    entities
                } else {
                    2 * entities
                };
                vec![Complex64::new(0.0, 0.0); size * size]
            })
            .collect::<Vec<_>>();
        self.visit_entries(|row, column, value| {
            let row_entity = row / self.real_width;
            let row_local = row % self.real_width;
            let column_entity = column / self.real_width;
            let column_local = column % self.real_width;
            let row_harmonic = if row_local == 0 {
                0
            } else {
                row_local.div_ceil(2)
            };
            let column_harmonic = if column_local == 0 {
                0
            } else {
                column_local.div_ceil(2)
            };
            if row_harmonic != column_harmonic {
                return;
            }
            let harmonic = row_harmonic;
            if harmonic == 0 {
                blocks[0][row_entity * entities + column_entity] += value;
            } else {
                let block_size = 2 * entities;
                let row_component = (row_local + 1) % 2;
                let column_component = (column_local + 1) % 2;
                let block_row = 2 * row_entity + row_component;
                let block_column = 2 * column_entity + column_component;
                blocks[harmonic][block_row * block_size + block_column] += value;
            }
        });
        blocks
    }
}

/// The operator's periodic couplings applied through the collocation grid, as
/// Xyce applies its HB Jacobian (N_LOA_HBLoader.C:264-301): an inverse
/// transform of each coupled column, the sampled conductance and charge
/// derivatives, a forward transform of each coupled row.
///
/// The product equals the streamed Toeplitz and Hankel entries to rounding:
/// the stream's couplings past the grid's last harmonic are the grid's own
/// aliased products. It costs O(pairs * grid) per product instead of
/// O(pairs * harmonics^2), the term that dominates a Krylov solve.
struct CollocationCouplings {
    grid: std::cell::RefCell<HbFft>,
    conductances: Vec<(usize, usize, Vec<Value>)>,
    capacitances: Vec<(usize, usize, Vec<Value>)>,
}

impl CollocationCouplings {
    fn sample(operator: &ExactHbOperator<'_>, mut grid: HbFft) -> Self {
        let mut sample = |spectra: &[PeriodicSpectrum]| {
            spectra
                .iter()
                .filter(|(_, _, spectrum)| !spectrum.is_empty())
                .map(|(row, column, spectrum)| (*row, *column, grid.to_time_domain(spectrum)))
                .collect::<Vec<_>>()
        };
        let conductances = sample(operator.g_spectra);
        let capacitances = sample(operator.c_spectra);
        Self {
            grid: std::cell::RefCell::new(grid),
            conductances,
            capacitances,
        }
    }

    fn apply(&self, operator: &ExactHbOperator<'_>, input: &[Complex64]) -> Vec<Complex64> {
        let size = operator.entity_count() * operator.real_width;
        debug_assert_eq!(input.len(), size);
        let mut output = vec![Complex64::new(0.0, 0.0); size];
        operator.visit_linear_entries(&mut |row, column, value| {
            output[row] += value * input[column];
        });
        if self.conductances.is_empty() && self.capacitances.is_empty() {
            return output;
        }
        let entities = operator.entity_count();
        let components = operator.num_components;
        let mut grid = self.grid.borrow_mut();
        let samples = grid.size();
        // The realified operator is real: apply it to the real and the
        // imaginary lane of the Krylov vector separately.
        for lane in [Complex64::new(1.0, 0.0), Complex64::new(0.0, 1.0)] {
            let part = |value: Complex64| if lane.re == 1.0 { value.re } else { value.im };
            if input.iter().all(|&value| part(value) == 0.0) {
                continue;
            }
            let mut waves: Vec<Option<Vec<Value>>> = vec![None; entities];
            for &(_, column, _) in self.conductances.iter().chain(&self.capacitances) {
                if waves[column].is_none() {
                    let spectrum = (0..components)
                        .map(|k| {
                            let re = part(input[operator.re_idx(column, k)]);
                            let im = if k > 0 {
                                part(input[operator.im_idx(column, k)])
                            } else {
                                0.0
                            };
                            Complex64::new(re, im)
                        })
                        .collect::<Vec<_>>();
                    waves[column] = Some(grid.to_time_domain(&spectrum));
                }
            }
            let mut currents: Vec<Option<Vec<Value>>> = vec![None; entities];
            let mut charges: Vec<Option<Vec<Value>>> = vec![None; entities];
            for (couplings, products) in [
                (&self.conductances, &mut currents),
                (&self.capacitances, &mut charges),
            ] {
                for (row, column, derivative) in couplings {
                    let wave = waves[*column].as_ref().expect("coupled column sampled");
                    let product = products[*row].get_or_insert_with(|| vec![0.0; samples]);
                    for ((product, &slope), &value) in product.iter_mut().zip(derivative).zip(wave)
                    {
                        *product += slope * value;
                    }
                }
            }
            for row in 0..entities {
                let current = currents[row]
                    .as_ref()
                    .map(|wave| grid.to_frequency_domain_n(wave, components - 1));
                let charge = charges[row]
                    .as_ref()
                    .map(|wave| grid.to_frequency_domain_n(wave, components - 1));
                if current.is_none() && charge.is_none() {
                    continue;
                }
                for k in 0..components {
                    let mut value = Complex64::new(0.0, 0.0);
                    if let Some(current) = &current {
                        value -= current[k];
                    }
                    if let Some(charge) = &charge {
                        value -= Complex64::new(0.0, k as Value * operator.omega0) * charge[k];
                    }
                    output[operator.re_idx(row, k)] += lane * value.re;
                    if k > 0 {
                        output[operator.im_idx(row, k)] += lane * value.im;
                    }
                }
            }
        }
        output
    }
}

struct ExactHbPreconditioner {
    num_entities: usize,
    num_components: usize,
    real_width: usize,
    factors: Vec<super::krylov::LuFactors>,
}

impl ExactHbPreconditioner {
    fn build(operator: &ExactHbOperator<'_>) -> Self {
        let factors = operator
            .harmonic_blocks()
            .into_iter()
            .enumerate()
            .map(|(k, block)| {
                let size = if k == 0 {
                    operator.entity_count()
                } else {
                    2 * operator.entity_count()
                };
                super::krylov::LuFactors::factor(block, size)
            })
            .collect();
        Self {
            num_entities: operator.entity_count(),
            num_components: operator.num_components,
            real_width: operator.real_width,
            factors,
        }
    }

    fn apply_with_input_scale(
        &self,
        residual: &[Complex64],
        input_scale: Option<&[Value]>,
    ) -> Vec<Complex64> {
        debug_assert_eq!(
            input_scale.map_or(residual.len(), <[Value]>::len),
            residual.len()
        );
        let scaled_value =
            |index: usize| residual[index] * input_scale.map_or(1.0, |scale| scale[index]);
        let mut output = vec![Complex64::new(0.0, 0.0); residual.len()];
        let mut dc = (0..self.num_entities)
            .map(|entity| scaled_value(entity * self.real_width))
            .collect::<Vec<_>>();
        self.factors[0].solve_in_place(&mut dc);
        for (entity, &value) in dc.iter().enumerate() {
            output[entity * self.real_width] = value;
        }
        for k in 1..self.num_components {
            let mut block = vec![Complex64::new(0.0, 0.0); 2 * self.num_entities];
            for entity in 0..self.num_entities {
                block[2 * entity] = scaled_value(entity * self.real_width + 2 * k - 1);
                block[2 * entity + 1] = scaled_value(entity * self.real_width + 2 * k);
            }
            self.factors[k].solve_in_place(&mut block);
            for entity in 0..self.num_entities {
                output[entity * self.real_width + 2 * k - 1] = block[2 * entity];
                output[entity * self.real_width + 2 * k] = block[2 * entity + 1];
            }
        }
        output
    }
}

impl super::krylov::KrylovPreconditioner for ExactHbPreconditioner {
    fn apply(&self, residual: &[Complex64]) -> Vec<Complex64> {
        self.apply_with_input_scale(residual, None)
    }
}

struct RowScaledExactHbPreconditioner<'a> {
    base: &'a ExactHbPreconditioner,
    inverse_row_scale: &'a [Value],
}

impl super::krylov::KrylovPreconditioner for RowScaledExactHbPreconditioner<'_> {
    fn apply(&self, residual: &[Complex64]) -> Vec<Complex64> {
        debug_assert_eq!(residual.len(), self.inverse_row_scale.len());
        self.base
            .apply_with_input_scale(residual, Some(self.inverse_row_scale))
    }
}

/// What [`ExactHbOperator::homogeneous_rows`] found: the coordinates an
/// exactly zero right-hand side fixes at zero.
struct ExactHomogeneousRows {
    one_entry_rows: Vec<(usize, usize)>,
    /// Built the first time a candidate fails its certificate, so a solve
    /// that certifies never pays for it.
    dependents: std::cell::OnceCell<ExactRowDependents>,
}

/// [`ExactHbOperator::row_dependents`]: the equations naming each unknown,
/// in compressed columns.
struct ExactRowDependents {
    offsets: Vec<usize>,
    rows: Vec<usize>,
}

fn exact_hb_candidate_report(
    operator: &ExactHbOperator<'_>,
    homogeneous: &ExactHomogeneousRows,
    solution: &mut [Complex64],
    rhs: &[Complex64],
) -> Result<(rspice_matrix::ComplexTransposeBackwardErrorReport, Value), rspice_matrix::SolverError>
{
    operator.project_homogeneous_one_entry_rows(&homogeneous.one_entry_rows, solution, rhs);
    let report = exact_hb_certificate(operator, solution, rhs)?;
    if report.0.is_accepted() {
        return Ok(report);
    }
    let dependents = homogeneous
        .dependents
        .get_or_init(|| operator.row_dependents());
    if ExactHbOperator::project_unexcited_rows(dependents, solution, rhs) {
        exact_hb_certificate(operator, solution, rhs)
    } else {
        Ok(report)
    }
}

fn exact_hb_certificate(
    operator: &ExactHbOperator<'_>,
    solution: &[Complex64],
    rhs: &[Complex64],
) -> Result<(rspice_matrix::ComplexTransposeBackwardErrorReport, Value), rspice_matrix::SolverError>
{
    let size = rhs.len();
    let report = rspice_matrix::analyze_complex_transpose_solution_by_entry_visitor(
        size,
        size,
        solution,
        rhs,
        |visitor| {
            // The matrix helper analyzes A^T*x=b. Transposed coordinates
            // therefore analyze this forward J*x=b.
            operator.visit_entries(|row, column, value| {
                visitor(column, row, Complex64::new(value, 0.0));
            });
        },
    )?;
    let rhs_norm = super::krylov::complex_l2_norm(rhs);
    let residual_norm = super::krylov::complex_l2_norm(report.residual());
    let relative_residual = if rhs_norm == 0.0 {
        residual_norm
    } else {
        residual_norm / rhs_norm
    };
    if !relative_residual.is_finite() {
        return Err(rspice_matrix::SolverError::Overflow);
    }
    Ok((report, relative_residual))
}

/// Streamed entries up to which an exact realified Jacobian above the Krylov
/// threshold is factored directly once restarted GMRES stagnates on it (at
/// most 24 MiB of triplets). Harmonic balance couples every harmonic of a
/// nonlinear device's terminals, so the nonzeros come in dense blocks: GMRES
/// solves a well-preconditioned system in a few products for less than their
/// factorization costs, but once it stagnates a sparse LU factors them in a
/// fraction of the work the restarts spend; past the budget the matrix-free
/// route keeps memory proportional to the stamps.
const EXACT_DIRECT_ENTRY_LIMIT: usize = 1 << 20;

/// Restart cycles one exact HB GMRES call may run. A correction that needs
/// more than one call's restarts has stagnated, and the following corrections
/// are factored directly.
const EXACT_GMRES_RESTARTS: usize = 6;

/// The sparse matrix of the last direct exact Newton correction. A later
/// correction whose entries all fall on its pattern refills its values, so it
/// keeps the symbolic analysis and pivot sequence, and the simplified
/// correction against the same Jacobian reuses the factors outright.
pub(super) struct ExactDirectMatrix {
    size: usize,
    matrix: crate::solver::StaticMatrix,
}

impl std::fmt::Debug for ExactDirectMatrix {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExactDirectMatrix")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// Refill `cached` from the streamed operator entries; `false` when an entry
/// falls off its pattern or does not stay finite.
fn refill_exact_direct_matrix(
    cached: &mut ExactDirectMatrix,
    operator: &ExactHbOperator<'_>,
) -> bool {
    cached.matrix.clear_values();
    let mut fits = true;
    operator.visit_entries(|row, column, value| {
        fits = fits && cached.matrix.try_add(row, column, value).is_ok();
    });
    fits
}

/// Factor a fresh matrix from the streamed operator entries, or `None` when
/// the stream exceeds the entry budget or cannot be stored.
fn build_exact_direct_matrix(
    operator: &ExactHbOperator<'_>,
    size: usize,
) -> Option<ExactDirectMatrix> {
    let mut triplets: Vec<(usize, usize, Value)> = Vec::new();
    let mut stored = true;
    operator.visit_entries(|row, column, value| {
        if !stored {
            return;
        }
        if triplets.len() < EXACT_DIRECT_ENTRY_LIMIT && triplets.try_reserve(1).is_ok() {
            triplets.push((row, column, value));
        } else {
            stored = false;
        }
    });
    // Every unknown keeps a structural diagonal for the pivot search.
    if !stored || triplets.try_reserve_exact(size).is_err() {
        return None;
    }
    triplets.extend((0..size).map(|index| (index, index, 0.0)));
    let matrix = crate::solver::StaticMatrix::from_triplets(size, size, &triplets).ok()?;
    Some(ExactDirectMatrix { size, matrix })
}

/// The exact Newton correction by sparse LU on the streamed operator entries,
/// accepted only when it passes the same componentwise backward-error
/// certificate as a matrix-free candidate. `None` leaves the step to GMRES:
/// the stream exceeds the entry budget or cannot be stored, or the
/// factorization fails or does not certify.
fn exact_hb_direct_correction(
    cache: &mut Option<ExactDirectMatrix>,
    operator: &ExactHbOperator<'_>,
    homogeneous: &ExactHomogeneousRows,
    rhs: &[Complex64],
) -> Option<Vec<Complex64>> {
    let size = rhs.len();
    let refilled = cache
        .as_mut()
        .is_some_and(|cached| cached.size == size && refill_exact_direct_matrix(cached, operator));
    if !refilled {
        *cache = build_exact_direct_matrix(operator, size);
    }
    let real_rhs = rhs.iter().map(|value| value.re).collect::<Vec<_>>();
    let solution = match cache.as_mut()?.matrix.solve(&real_rhs) {
        Ok(solution) => solution,
        Err(_) => {
            *cache = None;
            return None;
        }
    };
    let mut candidate = solution
        .into_iter()
        .map(|value| Complex64::new(value, 0.0))
        .collect::<Vec<_>>();
    let (report, _) = exact_hb_candidate_report(operator, homogeneous, &mut candidate, rhs).ok()?;
    report.is_accepted().then_some(candidate)
}

impl HbSolver {
    /// Full nonlinear HB solve with cooperative cancellation.
    pub fn solve_newton_with_abort(
        &mut self,
        state: &mut HbSolverState,
        abort: &dyn AbortSignal,
    ) -> Result<(), HbError> {
        self.solve_newton_with_abort_seed_policy(state, abort, HbDcSeedPolicy::Enabled)
    }

    /// Nonlinear HB solve after the engine has resolved the authored
    /// initialization policy. Direct-frequency-domain Xyce HB (`TAHB=0`)
    /// must enter Newton from the supplied state without constructing a DC
    /// operating-point trajectory first.
    pub(crate) fn solve_newton_with_abort_seed_policy(
        &mut self,
        state: &mut HbSolverState,
        abort: &dyn AbortSignal,
        dc_seed_policy: HbDcSeedPolicy,
    ) -> Result<(), HbError> {
        let solved = self.solve_newton_orbit(state, abort, dc_seed_policy);
        // The limiting history belongs to the Newton solve alone.
        state.junction_bias = None;
        state.opening_junction_load = false;
        // A steady state, or the last iterate of a solve that did not
        // settle, that turns an ideal switch on and off has its switching
        // instants on the sample grid: no answer to publish, and the likely
        // reason a solve failed.
        if matches!(solved, Ok(()) | Err(HbError::ConvergenceFailed { .. })) {
            let switches = self.toggling_ideal_switches(state);
            if !switches.is_empty() {
                return Err(HbError::SwitchesToggle {
                    switches,
                    sample_points: self.fft.size(),
                    fundamental_hz: self
                        .config
                        .tones
                        .first()
                        .map_or(self.config.fundamental_freq, |tone| tone.frequency),
                    tones: self.config.tones.len().max(1),
                });
            }
        }
        // A solve that did not settle with a phase whose input's mean is
        // off the rate of its whole turns is refused by its count.
        #[cfg(feature = "veriloga")]
        if matches!(solved, Err(HbError::ConvergenceFailed { .. }))
            && let Some(refusal) = self.wrapped_turns_refusal(state)
        {
            return Err(refusal);
        }
        solved?;
        #[cfg(any(feature = "veriloga", feature = "veriloga-builtins-base"))]
        if state.converged {
            self.check_veriloga_integrals(
                veriloga_integrals::Orbit::Periodic(state),
                self.config.tolerance,
                self.voltage_abstol,
            )?;
        }
        #[cfg(feature = "veriloga")]
        if state.converged {
            if let Some(refusal) = self.wrapped_turns_refusal(state) {
                return Err(refusal);
            }
            self.check_wrap_jumps(state)?;
        }
        Ok(())
    }

    /// Fix each `idtmod` phase's whole turns per period from the state the
    /// periodic solve starts from.
    #[cfg(feature = "veriloga")]
    fn fix_wrapped_turns(&mut self, state: &HbSolverState) -> Result<(), HbError> {
        if !self
            .veriloga_nonlinear_devices
            .iter()
            .any(HbVerilogADevice::has_wrapped_phases)
        {
            return Ok(());
        }
        let waves = self.native_state_waveforms(state)?;
        let period = self.config.fundamental_freq.recip();
        for device in &mut self.veriloga_nonlinear_devices {
            device.fix_turns(&waves, period)?;
        }
        Ok(())
    }

    /// Take each `idtmod` phase's whole turns per period from `state`, a
    /// solved orbit an analysis linearizes about without solving it again.
    #[cfg(feature = "veriloga")]
    pub(crate) fn adopt_wrapped_turns(&mut self, state: &HbSolverState) -> Result<(), HbError> {
        if !self
            .veriloga_nonlinear_devices
            .iter()
            .any(HbVerilogADevice::has_wrapped_phases)
        {
            return Ok(());
        }
        self.kept_small_signal_spectra = None;
        let period = self.config.fundamental_freq.recip();
        let nodes = self.num_nodes;
        let mean = |row: usize| {
            state
                .mna_branch_currents
                .get(row.checked_sub(nodes)?)?
                .first()
                .map(|coefficient| coefficient.re)
        };
        for device in &mut self.veriloga_nonlinear_devices {
            device.adopt_turns(mean, period)?;
        }
        Ok(())
    }

    /// Refuse an `idtmod` whose equations jump where its phase wraps on the
    /// solved orbit (see [`HbVerilogADevice::check_wrap_jumps`]).
    #[cfg(feature = "veriloga")]
    fn check_wrap_jumps(&mut self, state: &HbSolverState) -> Result<(), HbError> {
        if !self
            .veriloga_nonlinear_devices
            .iter()
            .any(HbVerilogADevice::has_wrapped_phases)
        {
            return Ok(());
        }
        let frequency = self.config.fundamental_freq;
        let spectra: Vec<&[Complex64]> = state
            .x
            .iter()
            .chain(&state.mna_branch_currents)
            .map(Vec::as_slice)
            .collect();
        let at = |time: Value| -> Vec<Value> {
            spectra
                .iter()
                .map(|spectrum| integrals::prescribed::primitive_value(spectrum, time * frequency))
                .collect()
        };
        let grid = (frequency.recip(), self.fft.size());
        let tolerances = (
            self.config.tolerance,
            self.config.abstol,
            self.voltage_abstol,
        );
        let nodes = self.num_nodes;
        for device in &mut self.veriloga_nonlinear_devices {
            device.check_wrap_jumps(&at, grid, tolerances, nodes)?;
        }
        Ok(())
    }

    /// The Newton correction of a solve that carries `idtmod` phases.
    ///
    /// A phase's DC row holds its input's mean at the rate of its whole
    /// turns, and nothing else fixes the phase itself, its output's DC term.
    /// Where the circuit feeds the phase back, that row fixes it; where
    /// nothing does, moving the phase moves nothing the row reads, and the
    /// Jacobian is singular. So the step is solved with every phase held, and
    /// each phase is then moved as far as its own row asks through the
    /// column of the held system's inverse that moves it alone: a bordered
    /// solve, whose pivot for a phase is how far moving it moves its input's
    /// mean. A phase a whole turn of which moves that mean by less than the
    /// row's own convergence test, `reltol` of its input's largest
    /// coefficient plus `abstol`, has no pivot. It stays where the solve
    /// has it, as shooting holds a free phase, and its row closes only where
    /// the circuit already runs its input's mean at the rate.
    #[cfg(feature = "veriloga")]
    fn wrapped_newton_correction(
        &mut self,
        state: &HbSolverState,
        gmin: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Result<HbNewtonStep, HbError>, HbError> {
        if !self.config.use_exact_jacobian {
            return Err(HbError::InvalidCircuit(
                "harmonic balance carries an `idtmod` phase only on its exact Jacobian, which \
                 this run turns off"
                    .into(),
            ));
        }
        let phases: Vec<veriloga::WrappedPhase> = self
            .veriloga_nonlinear_devices
            .iter()
            .flat_map(HbVerilogADevice::wrapped_phases)
            .collect();
        let held: Vec<usize> = phases.iter().map(|phase| phase.output).collect();
        self.hold_wrapped_phases(&phases, true);
        let mut solved =
            self.solve_jacobian_system_exact(state, gmin, ExactRhs::Held(&held), abort);
        let mut columns = Vec::with_capacity(phases.len());
        for phase in &phases {
            if solved.is_err() {
                break;
            }
            match self.solve_jacobian_system_exact(state, gmin, ExactRhs::Unit(phase.output), abort)
            {
                Ok(column) => columns.push(column),
                Err(error) => solved = Err(error),
            }
        }
        self.hold_wrapped_phases(&phases, false);
        let mut step = match solved {
            Ok(step) => step,
            Err(error) => return Ok(Err(error)),
        };
        let nodes = self.num_nodes;
        let read = |step: &HbNewtonStep, row: usize| {
            if row < nodes {
                step.node_voltages[row][0].re
            } else {
                step.branch_currents[row - nodes][0].re
            }
        };
        let add = |step: &mut HbNewtonStep, column: &HbNewtonStep, scale: Value| {
            for (target, source) in step
                .node_voltages
                .iter_mut()
                .chain(step.branch_currents.iter_mut())
                .zip(column.node_voltages.iter().chain(&column.branch_currents))
            {
                for (value, moved) in target.iter_mut().zip(source) {
                    *value += moved * scale;
                }
            }
        };
        // Scale each column to move its own phase by one.
        for (column, phase) in columns.iter_mut().zip(&phases) {
            let pivot = read(column, phase.output);
            if pivot == 0.0 || !pivot.is_finite() {
                return Ok(Err(HbError::SingularMatrix));
            }
            let mut unit = HbNewtonStep {
                node_voltages: column
                    .node_voltages
                    .iter()
                    .map(|row| vec![Complex64::ZERO; row.len()])
                    .collect(),
                branch_currents: column
                    .branch_currents
                    .iter()
                    .map(|row| vec![Complex64::ZERO; row.len()])
                    .collect(),
            };
            add(&mut unit, column, pivot.recip());
            *column = unit;
        }
        let (reltol, abstol) = (self.config.tolerance, self.config.abstol);
        let closed: Vec<usize> = (0..phases.len())
            .filter(|&index| {
                let phase = &phases[index];
                let peak = state.mna_branch_currents[phase.input - nodes]
                    .iter()
                    .map(|value| value.norm())
                    .fold(0.0, Value::max);
                read(&columns[index], phase.input).abs() * phase.modulus > reltol * peak + abstol
            })
            .collect();
        // The closed phases move together so that each row's step takes its
        // input's mean onto the rate: the residual of the row is the rate
        // less the mean.
        let size = closed.len();
        let mut system: Vec<Vec<Value>> = closed
            .iter()
            .map(|&row| {
                let phase = &phases[row];
                let mut equation: Vec<Value> = closed
                    .iter()
                    .map(|&column| read(&columns[column], phase.input))
                    .collect();
                equation.push(
                    state.mna_branch_residual[phase.output - nodes][0].re
                        - read(&step, phase.input),
                );
                equation
            })
            .collect();
        for pivot in 0..size {
            let Some(best) = (pivot..size)
                .max_by(|&a, &b| system[a][pivot].abs().total_cmp(&system[b][pivot].abs()))
            else {
                break;
            };
            if system[best][pivot] == 0.0 {
                return Ok(Err(HbError::SingularMatrix));
            }
            system.swap(pivot, best);
            for row in pivot + 1..size {
                let (upper, lower) = system.split_at_mut(row);
                let (source, target) = (&upper[pivot], &mut lower[0]);
                let factor = target[pivot] / source[pivot];
                for (value, &held) in target[pivot..].iter_mut().zip(&source[pivot..]) {
                    *value -= factor * held;
                }
            }
        }
        let mut moves = vec![0.0; size];
        for row in (0..size).rev() {
            let known: Value = (row + 1..size)
                .map(|column| system[row][column] * moves[column])
                .sum();
            moves[row] = (system[row][size] - known) / system[row][row];
        }
        for (&index, &distance) in closed.iter().zip(&moves) {
            add(&mut step, &columns[index], distance);
        }
        Ok(Ok(step))
    }

    /// Hold each `idtmod` phase in the periodic networks (its DC row fixes
    /// its output, as an `idt`'s does), or give each its row back (its DC
    /// row holds its input's mean).
    #[cfg(feature = "veriloga")]
    fn hold_wrapped_phases(&mut self, phases: &[veriloga::WrappedPhase], held: bool) {
        for network in &mut self.exact_periodic_networks {
            if let ExactPeriodicNetwork::VerilogAOperator {
                input,
                output,
                transfer,
                ..
            } = network
                && phases
                    .iter()
                    .any(|phase| phase.input == *input && phase.output == *output)
            {
                *transfer = if held {
                    HbOperatorTransfer::Integral
                } else {
                    HbOperatorTransfer::MeanFreeIntegral
                };
            }
        }
    }

    /// The ideal switches (no `SMOOTH`) that `state` turns both on and off
    /// across the samples of the period, by name.
    fn toggling_ideal_switches(&mut self, state: &HbSolverState) -> Vec<String> {
        let switches = self
            .nonlinear_devices
            .iter()
            .enumerate()
            .filter(|(_, device)| device.is_ideal_switch())
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        if switches.is_empty() || state.x.len() < self.num_nodes {
            return Vec::new();
        }
        let v_time: Vec<Vec<Value>> = (0..self.num_nodes)
            .map(|node| self.fft.to_time_domain(&state.x[node]))
            .collect();
        let mut node_voltages = vec![0.0; self.num_nodes];
        let mut first = vec![None; switches.len()];
        let mut toggled = vec![false; switches.len()];
        for t in 0..self.fft.size() {
            for (node, waveform) in v_time.iter().enumerate() {
                node_voltages[node] = waveform[t];
            }
            for (slot, &index) in switches.iter().enumerate() {
                let on = self.nonlinear_devices[index].ideal_switch_is_on(&node_voltages);
                match first[slot] {
                    None => first[slot] = Some(on),
                    Some(was) => toggled[slot] |= was != on,
                }
            }
        }
        switches
            .iter()
            .zip(toggled)
            .filter(|&(_, toggled)| toggled)
            .map(|(&index, _)| {
                self.nonlinear_device_names
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| format!("#{index}"))
            })
            .collect()
    }

    fn solve_newton_orbit(
        &mut self,
        state: &mut HbSolverState,
        abort: &dyn AbortSignal,
        dc_seed_policy: HbDcSeedPolicy,
    ) -> Result<(), HbError> {
        self.validate_configuration()?;
        if abort.is_aborted() {
            return Err(HbError::Aborted);
        }
        state.converged = false;
        let iteration_start = state.total_iterations;
        let tol = self.config.tolerance;
        let abstol = self.config.abstol;

        // For linear circuits, use direct solve
        if !self.has_nonlinear_devices() {
            return self.solve_linear(state);
        }

        self.validate_exact_large_signal_mna()?;
        state.try_prepare_mna_branches(self.exact_mna_branches().len(), self.num_harmonics)?;
        self.bind_integral_tolerances(state);
        let needed_inputs = self.refresh_driven_integrals(abort)?;

        // GMIN is a continuation aid, never part of the authored circuit.
        // Commercial SPICE implementations may walk a shunted homotopy, but
        // the result is accepted only after Newton converges on the physical
        // zero-GMIN equations.
        let target_gmin = 0.0;
        let homotopy_floor = 1.0e-12;

        if dc_seed_policy == HbDcSeedPolicy::Enabled {
            // Step 0: Solve DC operating point first. This is the historical
            // RSpice default when no TAHB mode is authored. The DC solve
            // opens from its own estimate, so the state it was handed (the
            // engine's operating point, when it found one) is kept for a
            // solve that does not settle.
            let seed = (state.x.clone(), state.mna_branch_currents.clone());
            match self.solve_dc_operating_point_with_abort(state, abort) {
                Ok(_dc_solution) => {
                    // DC solution is now stored in state.x[node][0]. Initialize
                    // harmonic components to zero around that operating point.
                    for node in 0..self.num_nodes {
                        if node < state.x.len() {
                            for k in 1..state.x[node].len() {
                                state.x[node][k] = Complex64::new(0.0, 0.0);
                            }
                        }
                    }
                    for spectrum in &mut state.mna_branch_currents {
                        spectrum[1..].fill(Complex64::ZERO);
                    }
                }
                // Its last iterate is no operating point: the orbit starts
                // from the seed instead, which a constant-power load needs,
                // since its DC solve can stall where the load has no
                // solution below its knee.
                Err(error) if error.is_convergence_failure() => {
                    (state.x, state.mna_branch_currents) = seed;
                }
                Err(err) => return Err(err),
            }
            // If the DC seed does not converge, continue with the existing
            // fallback strategy. Deterministic model/runtime faults have
            // already returned above.
        }

        // Prepare independent nonlinear integral inputs from the resolved
        // startup state. In particular, TAHB=0 retains the supplied orbit,
        // while a successful DC seed must not subsequently erase this orbit.
        self.prepare_nonlinear_integral_inputs(state, needed_inputs, abort)?;
        // Each `idtmod` phase keeps the whole turns its start shows.
        #[cfg(feature = "veriloga")]
        self.fix_wrapped_turns(state)?;

        // Step 1: Try direct Newton first
        if self.newton_inner_loop(
            state,
            HbNewtonLimits {
                gmin: target_gmin,
                max_iterations: self.config.max_iterations,
                tol,
                abstol,
                source_scale: 1.0,
            },
            abort,
        )? {
            state.converged = true;
            return Ok(());
        }

        // Step 2: If direct Newton fails, try with progressively larger GMIN
        // This helps regularize ill-conditioned Jacobians
        // Include high GMIN levels (0.1, 1.0) for very difficult circuits
        for gmin_level in [1e-6, 1e-4, 1e-2, 0.1, 1.0] {
            if self.newton_inner_loop(
                state,
                HbNewtonLimits {
                    gmin: gmin_level,
                    max_iterations: self.config.max_iterations,
                    tol: tol * 10.0,
                    abstol,
                    source_scale: 1.0,
                },
                abort,
            )? {
                // Converged at higher GMIN - now refine with progressively lower GMIN
                // Save state before refinement in case we need to restore
                let mut last_good_state = HbNewtonCheckpoint {
                    node_voltages: state.x.clone(),
                    branch_currents: state.mna_branch_currents.clone(),
                };
                let mut current_gmin = gmin_level;
                while current_gmin > homotopy_floor {
                    // Use factor of 2 for very gradual refinement
                    current_gmin /= 2.0;
                    if self.newton_inner_loop(
                        state,
                        HbNewtonLimits {
                            gmin: current_gmin,
                            max_iterations: self.config.max_iterations,
                            tol,
                            abstol,
                            source_scale: 1.0,
                        },
                        abort,
                    )? {
                        // Success - update last good state
                        last_good_state = HbNewtonCheckpoint {
                            node_voltages: state.x.clone(),
                            branch_currents: state.mna_branch_currents.clone(),
                        };
                    } else {
                        // Failed - restore last good state and stop refining
                        state.x = last_good_state.node_voltages;
                        state.mna_branch_currents = last_good_state.branch_currents;
                        break;
                    }
                }
                // The continuation state is only an initial guess. Require a
                // complete Newton solve and residual check on the unmodified
                // circuit before publishing it.
                if self.newton_inner_loop(
                    state,
                    HbNewtonLimits {
                        gmin: target_gmin,
                        max_iterations: self.config.max_iterations,
                        tol,
                        abstol,
                        source_scale: 1.0,
                    },
                    abort,
                )? {
                    state.converged = true;
                    return Ok(());
                }
            }
        }

        // Step 3: Retry from certified lower source strengths.
        if self.solve_source_stepping(state, abort)? {
            state.converged = true;
            return Ok(());
        }

        // Step 4: Conductance continuation using the pseudo-transient timestep
        // schedule. Only the final physical zero-GMIN solve can be accepted.
        let mut ptran = PseudoTransient::new();
        let ptran_start = state.total_iterations;
        let max_ptran_iter = self.config.max_iterations.saturating_mul(5);

        while !ptran.is_complete() && state.total_iterations - ptran_start < max_ptran_iter {
            let remaining = max_ptran_iter - (state.total_iterations - ptran_start);
            // Pseudo-transient adds G_eq = C_pseudo/dt to each node diagonal
            // This damps oscillations and helps find DC solution
            let ptran_gmin = target_gmin + ptran.conductance(0);

            let converged = self.newton_inner_loop(
                state,
                HbNewtonLimits {
                    gmin: ptran_gmin,
                    max_iterations: (self.config.max_iterations / 4).max(1).min(remaining),
                    // Relaxed tolerance during stepping.
                    tol: tol * 100.0,
                    abstol,
                    source_scale: 1.0,
                },
                abort,
            )?;

            if converged {
                ptran.advance_on_success();
            } else {
                if !ptran.reduce_on_failure() {
                    break;
                }
            }
        }

        // If pseudo-transient completed, do final high-accuracy Newton
        if ptran.is_complete()
            && self.newton_inner_loop(
                state,
                HbNewtonLimits {
                    gmin: target_gmin,
                    max_iterations: self.config.max_iterations,
                    tol,
                    abstol,
                    source_scale: 1.0,
                },
                abort,
            )?
        {
            state.converged = true;
            return Ok(());
        }

        Err(HbError::ConvergenceFailed {
            iterations: state.total_iterations - iteration_start,
            residual: state.residual_norm,
        })
    }

    /// Source continuation keeps the complete last accepted MNA state when a
    /// trial fails; rejected node and branch updates must never seed a retry.
    fn solve_source_stepping(
        &mut self,
        state: &mut HbSolverState,
        abort: &dyn AbortSignal,
    ) -> Result<bool, HbError> {
        let mut stepper = SourceStepper::new();
        let iteration_start = state.total_iterations;
        let max_iterations = self.config.max_iterations.saturating_mul(20);
        for spectrum in state.x.iter_mut().chain(&mut state.mna_branch_currents) {
            spectrum.fill(Complex64::ZERO);
        }
        let mut checkpoint = HbNewtonCheckpoint {
            node_voltages: state.x.clone(),
            branch_currents: state.mna_branch_currents.clone(),
        };
        while !stepper.is_complete()
            && !stepper.is_exhausted()
            && state.total_iterations - iteration_start < max_iterations
        {
            let remaining = max_iterations - (state.total_iterations - iteration_start);
            if self.newton_inner_loop(
                state,
                HbNewtonLimits {
                    gmin: 0.0,
                    max_iterations: (self.config.max_iterations / 2).max(1).min(remaining),
                    tol: self.config.tolerance * 10.0,
                    abstol: self.config.abstol,
                    source_scale: stepper.factor(),
                },
                abort,
            )? {
                checkpoint.node_voltages.clone_from(&state.x);
                checkpoint
                    .branch_currents
                    .clone_from(&state.mna_branch_currents);
                stepper.advance_on_success();
            } else {
                state.x.clone_from(&checkpoint.node_voltages);
                state
                    .mna_branch_currents
                    .clone_from(&checkpoint.branch_currents);
                if !stepper.reduce_on_failure() {
                    break;
                }
            }
        }
        // Even a completed relaxed homotopy must pass the original tolerances.
        if stepper.is_complete() {
            self.newton_inner_loop(
                state,
                HbNewtonLimits {
                    gmin: 0.0,
                    max_iterations: self.config.max_iterations,
                    tol: self.config.tolerance,
                    abstol: self.config.abstol,
                    source_scale: 1.0,
                },
                abort,
            )
        } else {
            Ok(false)
        }
    }

    /// Inner Newton iteration loop at a fixed GMIN level
    fn newton_inner_loop(
        &mut self,
        state: &mut HbSolverState,
        limits: HbNewtonLimits,
        abort: &dyn AbortSignal,
    ) -> Result<bool, HbError> {
        let HbNewtonLimits {
            gmin,
            max_iterations: max_iter,
            tol,
            abstol,
            source_scale,
        } = limits;
        let line_search_limits = HbLineSearchLimits {
            gmin,
            source_scale,
            reltol: tol,
            current_abstol: abstol,
        };
        for iter in 0..max_iter {
            if abort.is_aborted() {
                return Err(HbError::Aborted);
            }
            state.begin_newton_iteration(iter)?;
            // The starting point is never certified by itself: Xyce's NOX
            // status test holds the update norm at 1 until one correction has
            // been taken outside transient (N_NLS_NOX_XyceTests.C:403-406), so
            // a seed that meets the row test only loosely, such as one
            // transient period, still gets its Newton step.
            if iter == 0 {
                // The starting point is evaluated at its own junction bias,
                // the history its first step is limited against, as Xyce's
                // first HB iteration limits against the initial-condition
                // state (N_DEV_BJT.C:2938-2950). A zero spectrum has no such
                // state, and the solve's first iteration opens at each
                // device's first Newton load instead.
                let opening = std::mem::take(&mut state.opening_junction_load);
                state.junction_bias = self.own_junction_bias(state, opening).ok().flatten();
                match self.compute_full_residual_with_gmin(state, gmin, source_scale) {
                    Ok(()) => {}
                    // A starting state some device cannot evaluate leaves this
                    // stage nothing to step from; the next one starts elsewhere.
                    Err(error @ HbError::NonFiniteSample(_)) => {
                        log::debug!("HB Newton cannot start from its state: {error}");
                        return Ok(false);
                    }
                    Err(error) => return Err(error),
                }
                if abort.is_aborted() {
                    return Err(HbError::Aborted);
                }
            }
            // Subsequent iterations reuse the residual and physical row scales
            // computed by the previous line search at its accepted trial state.

            // A seed whose rows already meet the test leaves a right-hand side
            // at the rounding floor, so its correction is below the linear
            // solve's resolution and the componentwise certificate cannot
            // pass on it. Xyce's NOX accepts after that one iteration once the
            // weighted update norm is under tolerance (N_NLS_NOX_XyceTests.C
            // :403-406); an uncertified correction from such a seed is that
            // zero update. A certified correction is still taken.
            let seed_meets_rows = iter == 0
                && state.rows_converged_with_branch_tolerances(tol, abstol, self.voltage_abstol);

            // 3+4. Build the Jacobian and solve J * dX = -R. The exact path
            // carries the conjugate (Hankel) coupling in a real-split system
            // and restores quadratic convergence; the Toeplitz-only complex
            // path remains selectable for A/B comparison and for the large-
            // system Krylov fast path.
            let mut delta_x = match self.newton_correction(state, gmin, abort)? {
                Ok(dx) => dx,
                Err(error) if error.is_convergence_failure() && seed_meets_rows => {
                    log::debug!(
                        "HB Newton correction from a seed inside the row test is below the \
                         solve's resolution ({error}); accepting the seed"
                    );
                    return Ok(true);
                }
                Err(error) if error.is_convergence_failure() => {
                    log::debug!("HB Newton correction rejected: {error}");
                    return Ok(false);
                }
                Err(error) => return Err(error),
            };

            self.limit_generated_newton_step(&mut delta_x);

            // 5. Take the full step when it contracts the Newton correction,
            // otherwise apply the residual line search for robust convergence.
            match self.full_newton_step_contraction(state, &delta_x, line_search_limits, abort) {
                Ok(FullNewtonStep::Accepted) => {}
                Ok(FullNewtonStep::Rejected) => {
                    match self.apply_line_search_with_gmin(
                        state,
                        &delta_x,
                        line_search_limits,
                        abort,
                    ) {
                        Ok(_) => {}
                        Err(error) if error.is_convergence_failure() => return Ok(false),
                        Err(err) => return Err(err),
                    }
                }
                Err(error) if error.is_convergence_failure() => return Ok(false),
                Err(err) => return Err(err),
            }
            if abort.is_aborted() {
                return Err(HbError::Aborted);
            }
            // Certify every update, including the last allowed one. The line
            // search has already assembled the matching KCL/KVL certificate.
            if state.rows_converged_with_branch_tolerances(tol, abstol, self.voltage_abstol) {
                return Ok(true);
            }
        }

        Ok(false) // Max iterations reached
    }

    /// Compute full residual including GMIN contribution
    ///
    /// Residual = I_source - Y*V - gmin*V - I_nonlinear
    /// (KCL: sum of currents INTO node = 0)
    fn compute_full_residual_with_gmin(
        &mut self,
        state: &mut HbSolverState,
        gmin: Value,
        source_scale: Value,
    ) -> Result<(), HbError> {
        if !source_scale.is_finite() || !(0.0..=1.0).contains(&source_scale) {
            return Err(HbError::InvalidCircuit(format!(
                "nonlinear HB source scale must be finite and within 0..=1, found {source_scale:e}"
            )));
        }
        // Start with linear residual (I_source - Y*V)
        self.compute_linear_residual(state);
        if source_scale != 1.0 {
            for (node, spectrum) in self.source_spectra.iter().enumerate() {
                for (harmonic, &source) in spectrum.iter().enumerate() {
                    state.residual[node][harmonic] += (source_scale - 1.0) * source;
                    state.residual_scale[node][harmonic] =
                        (state.residual_scale[node][harmonic] - source.norm()).max(0.0)
                            + (source_scale * source).norm();
                }
            }
        }
        self.add_exact_mna_residual(state, source_scale)?;

        // Subtract GMIN contribution: I_gmin = gmin * V (current leaves node via GMIN)
        for node in 0..self.num_nodes {
            if !self.electrical_node(node) {
                continue;
            }
            for k in 0..=self.num_harmonics {
                if node < state.residual.len() && k < state.residual[node].len() {
                    state.residual[node][k] -= gmin * state.x[node][k];
                    state.residual_scale[node][k] += gmin * state.x[node][k].norm();
                }
            }
        }

        // Subtract nonlinear device currents (evaluated in time domain via FFT)
        // Note: add_nonlinear_residual adds currents with correct sign already
        if self.has_nonlinear_devices() {
            self.add_nonlinear_residual(state)?;
        }
        if !state.residual_norm.is_finite()
            || state
                .residual_scale
                .iter()
                .chain(&state.mna_branch_residual_scale)
                .flatten()
                .any(|scale| !scale.is_finite() || *scale < 0.0)
        {
            return Err(HbError::NonFiniteSample(
                "nonlinear HB residual certificate contains a non-finite value".to_string(),
            ));
        }
        Ok(())
    }

    /// Add canonical exact-MNA KCL incidence and KVL branch equations to the
    /// full-spectrum residual. Nonlinear current, charge and constitutive
    /// branch contributions are accumulated after this seam.
    fn add_exact_mna_residual(
        &self,
        state: &mut HbSolverState,
        source_scale: Value,
    ) -> Result<(), HbError> {
        let harmonic_count = self.num_harmonics + 1;
        let omega0 = 2.0 * PI * self.config.fundamental_freq;
        if state.mna_branch_currents.len() != self.exact_mna_branches().len()
            || state.mna_branch_residual.len() != self.exact_mna_branches().len()
            || state.mna_branch_residual_scale.len() != self.exact_mna_branches().len()
        {
            return Err(HbError::InvalidCircuit(
                "nonlinear HB exact-MNA state does not match the canonical branch registry"
                    .to_string(),
            ));
        }
        for row in &mut state.mna_branch_residual {
            row.fill(Complex64::new(0.0, 0.0));
        }
        for row in &mut state.mna_branch_residual_scale {
            row.fill(0.0);
        }

        for (branch_index, branch) in self.exact_mna_branches().iter().enumerate() {
            let currents = &state.mna_branch_currents[branch_index];
            if currents.len() != harmonic_count {
                return Err(HbError::InvalidCircuit(format!(
                    "nonlinear HB branch {} current spectrum has {} harmonics; expected {harmonic_count}",
                    branch_index + 1,
                    currents.len()
                )));
            }
            let (_, node_pos, node_neg) = branch.ordinal_and_terminals();
            for (harmonic, &current) in currents.iter().enumerate() {
                if harmonic == 0 && current.im != 0.0 {
                    return Err(HbError::InvalidCircuit(format!(
                        "nonlinear HB branch {} has a nonzero imaginary DC current",
                        branch_index + 1
                    )));
                }
                if node_pos > 0 {
                    state.residual[node_pos - 1][harmonic] -= current;
                    state.residual_scale[node_pos - 1][harmonic] += current.norm();
                }
                if node_neg > 0 {
                    state.residual[node_neg - 1][harmonic] += current;
                    state.residual_scale[node_neg - 1][harmonic] += current.norm();
                }

                let mut voltage_drop = Complex64::new(0.0, 0.0);
                let mut voltage_scale = 0.0;
                if node_pos > 0 {
                    let voltage = state.x[node_pos - 1][harmonic];
                    voltage_drop += voltage;
                    voltage_scale += voltage.norm();
                }
                if node_neg > 0 {
                    let voltage = state.x[node_neg - 1][harmonic];
                    voltage_drop -= voltage;
                    voltage_scale += voltage.norm();
                }
                let (residual, constitutive_scale) = match branch {
                    ExactMnaBranch::VoltageSource { source, .. } => {
                        let source = source.as_ref().ok_or_else(|| {
                            HbError::InvalidCircuit(format!(
                                "nonlinear HB voltage branch {} has no authored source spectrum",
                                branch_index + 1
                            ))
                        })?;
                        let source_value =
                            source_scale * Self::voltage_source_value_at_harmonic(source, harmonic);
                        (source_value - voltage_drop, source_value.norm())
                    }
                    ExactMnaBranch::Inductor { inductance, .. } => {
                        let impedance_current =
                            Complex64::new(0.0, harmonic as Value * omega0 * *inductance) * current;
                        (impedance_current - voltage_drop, impedance_current.norm())
                    }
                    ExactMnaBranch::Resistor { resistance, .. } => {
                        let resistor_voltage = current * *resistance;
                        (resistor_voltage - voltage_drop, resistor_voltage.norm())
                    }
                    ExactMnaBranch::ControlledVoltageSource { .. } => (-voltage_drop, 0.0),
                    ExactMnaBranch::ConstitutivePort { .. }
                    | ExactMnaBranch::AuxiliaryState { .. } => (Complex64::new(0.0, 0.0), 0.0),
                };
                if !residual.re.is_finite()
                    || !residual.im.is_finite()
                    || !voltage_scale.is_finite()
                    || !constitutive_scale.is_finite()
                {
                    return Err(HbError::NonFiniteSample(format!(
                        "nonlinear HB branch {} produced a non-finite KVL residual",
                        branch_index + 1
                    )));
                }
                state.mna_branch_residual[branch_index][harmonic] = residual;
                state.mna_branch_residual_scale[branch_index][harmonic] =
                    voltage_scale + constitutive_scale;
            }
        }
        for &(row, column, coefficient) in &self.exact_mna_static_entries {
            for harmonic in 0..harmonic_count {
                let input = if column < self.num_nodes {
                    state.x[column][harmonic]
                } else {
                    state.mna_branch_currents[column - self.num_nodes][harmonic]
                };
                let contribution = coefficient * input;
                if row < self.num_nodes {
                    state.residual[row][harmonic] -= contribution;
                    state.residual_scale[row][harmonic] += contribution.norm();
                } else {
                    let branch = row - self.num_nodes;
                    state.mna_branch_residual[branch][harmonic] -= contribution;
                    state.mna_branch_residual_scale[branch][harmonic] += contribution.norm();
                }
            }
        }
        for &(row, column, inductance) in &self.exact_mna_inductance_entries {
            let branch = row - self.num_nodes;
            let control_branch = column - self.num_nodes;
            for harmonic in 0..harmonic_count {
                let contribution = Complex64::new(0.0, harmonic as Value * omega0 * inductance)
                    * state.mna_branch_currents[control_branch][harmonic];
                state.mna_branch_residual[branch][harmonic] += contribution;
                state.mna_branch_residual_scale[branch][harmonic] += contribution.norm();
            }
        }
        let unknowns = self.num_nodes + self.exact_mna_branches().len();
        for harmonic in 0..harmonic_count {
            let omega = harmonic as Value * omega0;
            for network in &self.exact_periodic_networks {
                network.try_visit_direct_entries(omega, unknowns, |row, column, value| {
                    let input = if column < self.num_nodes {
                        state.x[column][harmonic]
                    } else {
                        state.mna_branch_currents[column - self.num_nodes][harmonic]
                    };
                    let contribution = value * input;
                    if row < self.num_nodes {
                        state.residual[row][harmonic] -= contribution;
                        state.residual_scale[row][harmonic] += contribution.norm();
                    } else {
                        let branch = row - self.num_nodes;
                        state.mna_branch_residual[branch][harmonic] -= contribution;
                        state.mna_branch_residual_scale[branch][harmonic] += contribution.norm();
                    }
                })?;
            }
        }
        state.compute_residual_norm();
        Ok(())
    }

    /// Build Jacobian with GMIN on diagonal
    ///
    /// Residual = I_source - Y*V - gmin*V, so J = ∂res/∂V = -Y - gmin
    fn build_full_jacobian_with_gmin(
        &mut self,
        state: &HbSolverState,
        gmin: Value,
    ) -> Result<Vec<Vec<Complex64>>, HbError> {
        let mut jac = self.build_full_jacobian(state)?;

        // Subtract GMIN from all diagonal entries (consistent with residual -= gmin*V)
        let n = self.num_nodes;
        let h = self.num_harmonics + 1;
        for i in 0..n {
            if !self.electrical_node(i) {
                continue;
            }
            for k in 0..h {
                let idx = i * h + k;
                if idx < jac.len() {
                    jac[idx][idx] -= gmin;
                }
            }
        }

        Ok(jac)
    }

    /// Apply an Armijo backtracking line search with GMIN.
    ///
    /// The backtracking envelope is the configuration's own: the first trial
    /// is scaled by [`HbConfig::damping`](crate::analysis::harmonic_balance::HbConfig)
    /// and the halving stops at `min_damping`. Both used to be literals here —
    /// `1.0` and `0.01` — while the two configuration fields were hashed into
    /// every HB identity and read by nothing, so a deck or a form that asked
    /// for a conservative Newton step got a full one.
    ///
    /// Returns the step scale the accepted update was taken at, which is what
    /// makes that envelope observable: the factor a caller asked for is the
    /// factor the first trial uses, and the floor is the smallest one tried.
    fn apply_line_search_with_gmin(
        &mut self,
        state: &mut HbSolverState,
        delta: &HbNewtonStep,
        limits: HbLineSearchLimits,
        abort: &dyn AbortSignal,
    ) -> Result<Value, HbError> {
        let HbLineSearchLimits {
            gmin,
            source_scale,
            reltol,
            current_abstol,
        } = limits;
        let initial_merit =
            state.certificate_merit(reltol, current_abstol, self.voltage_abstol, false)?;
        let min_alpha = self.config.min_damping;

        let mut alpha = self.config.damping;
        let mut best_alpha = alpha;
        let mut best_merit = f64::INFINITY;

        self.ensure_newton_step_shape(delta)?;
        let x_orig = state.x.clone();
        let branch_orig = state.mna_branch_currents.clone();
        let bias_orig = state.junction_bias.clone();

        while alpha >= min_alpha {
            if abort.is_aborted() {
                return Err(HbError::Aborted);
            }
            self.set_newton_trial(
                state,
                &x_orig,
                &branch_orig,
                bias_orig.as_ref(),
                delta,
                alpha,
            );

            match self.compute_full_residual_with_gmin(state, gmin, source_scale) {
                Ok(()) => {}
                // A trial some device cannot evaluate is a rejected trial.
                Err(HbError::NonFiniteSample(_)) => {
                    alpha *= 0.5;
                    continue;
                }
                Err(error) => return Err(error),
            }
            let merit =
                state.certificate_merit(reltol, current_abstol, self.voltage_abstol, false)?;

            if merit < initial_merit * (1.0 - HB_ARMIJO_C * alpha) {
                return Ok(alpha);
            }

            if merit < best_merit {
                best_merit = merit;
                best_alpha = alpha;
            }

            alpha *= 0.5;
        }

        if !best_merit.is_finite() {
            // Every trial left the reals: stay at the iterate, whose residual
            // was finite, and let continuation decide.
            state.x = x_orig;
            state.mna_branch_currents = branch_orig;
            state.junction_bias = bias_orig;
            self.compute_full_residual_with_gmin(state, gmin, source_scale)?;
            return Err(HbError::NonFiniteSample(
                "every damped trial of the Newton step reached a state a device cannot evaluate"
                    .to_string(),
            ));
        }

        // Use the best step found.
        self.set_newton_trial(
            state,
            &x_orig,
            &branch_orig,
            bias_orig.as_ref(),
            delta,
            best_alpha,
        );
        self.compute_full_residual_with_gmin(state, gmin, source_scale)?;

        Ok(best_alpha)
    }

    /// Try the undamped Newton step before backtracking.
    ///
    /// The residual certificate measures every harmonic row against its own
    /// scale. A full step from a weakly excited state creates the mixing
    /// products of the nonlinearity, and on a harmonic that held almost no
    /// current those products fail the Armijo test even when the step has
    /// landed in Newton's quadratic region. With tight tolerances the line
    /// search then accepted only its smallest trial, and the solve crawled
    /// at 1/64 of a step per iteration: 69 iterations for a VBIC orbit that
    /// Xyce's full-step HB solves in four.
    ///
    /// A full step that fails the Armijo test is therefore also judged by
    /// Deuflhard's natural monotonicity test: the iterate's own linearization
    /// is solved against the endpoint's residual, and the step is taken when
    /// that simplified correction is at most half the step, both measured row
    /// by row against the solution tolerances at the iterate. The test is
    /// affine covariant, so it sees through the residual's per-harmonic
    /// scaling, and it uses the iterate's Jacobian, so an endpoint whose
    /// devices are driven far from the linearization cannot pass by its own
    /// steep conductances. Otherwise the iterate and its residual are
    /// restored and the line search decides as before. A configured damping
    /// below one keeps every step to the line search, and convergence is
    /// still certified only by the residual rows.
    fn full_newton_step_contraction(
        &mut self,
        state: &mut HbSolverState,
        delta: &HbNewtonStep,
        limits: HbLineSearchLimits,
        abort: &dyn AbortSignal,
    ) -> Result<FullNewtonStep, HbError> {
        if self.config.damping < 1.0 {
            return Ok(FullNewtonStep::Rejected);
        }
        let HbLineSearchLimits {
            gmin,
            source_scale,
            reltol,
            current_abstol,
        } = limits;
        if abort.is_aborted() {
            return Err(HbError::Aborted);
        }
        let initial_merit =
            state.certificate_merit(reltol, current_abstol, self.voltage_abstol, false)?;
        self.ensure_newton_step_shape(delta)?;
        let x_orig = state.x.clone();
        let branch_orig = state.mna_branch_currents.clone();
        let bias_orig = state.junction_bias.clone();
        self.set_newton_trial(state, &x_orig, &branch_orig, bias_orig.as_ref(), delta, 1.0);
        match self.compute_full_residual_with_gmin(state, gmin, source_scale) {
            Ok(()) => {}
            // A full step some device cannot evaluate goes to the line search.
            Err(HbError::NonFiniteSample(_)) => {
                state.x = x_orig;
                state.mna_branch_currents = branch_orig;
                state.junction_bias = bias_orig;
                self.compute_full_residual_with_gmin(state, gmin, source_scale)?;
                return Ok(FullNewtonStep::Rejected);
            }
            Err(error) => return Err(error),
        }
        // A full step whose junctions the devices held back is the limited
        // Newton step that SPICE and Xyce's HB take as it comes: the limiter
        // bounds every junction's move and evaluates the overshoot along the
        // linearization at the limited bias (N_LOA_HBLoader.C:985-1089), so
        // that residual measures the limiter, not the step, and the merit
        // test would turn back the very steps limiting exists to allow. A
        // limited residual never certifies convergence.
        if state
            .junction_bias
            .as_ref()
            .is_some_and(native_bjt::PeriodicJunctionBias::limited)
        {
            return Ok(FullNewtonStep::Accepted);
        }
        let merit = state.certificate_merit(reltol, current_abstol, self.voltage_abstol, false)?;
        if merit < initial_merit * (1.0 - HB_ARMIJO_C) {
            return Ok(FullNewtonStep::Accepted);
        }
        if abort.is_aborted() {
            return Err(HbError::Aborted);
        }
        // The simplified correction solves the iterate's own linearization
        // against the endpoint residual: the state temporarily holds the
        // iterate's coordinates beside the endpoint's residual.
        let mut endpoint_x = x_orig;
        let mut endpoint_branches = branch_orig;
        let mut endpoint_bias = bias_orig;
        std::mem::swap(&mut state.x, &mut endpoint_x);
        std::mem::swap(&mut state.mna_branch_currents, &mut endpoint_branches);
        std::mem::swap(&mut state.junction_bias, &mut endpoint_bias);
        let contracts = match self.newton_correction(state, gmin, abort)? {
            Ok(simplified) => {
                let size = self.newton_step_size(
                    &state.x,
                    &state.mna_branch_currents,
                    delta,
                    reltol,
                    current_abstol,
                );
                let simplified_size = self.newton_step_size(
                    &state.x,
                    &state.mna_branch_currents,
                    &simplified,
                    reltol,
                    current_abstol,
                );
                size.is_finite() && simplified_size.is_finite() && simplified_size <= 0.5 * size
            }
            Err(error) if error.is_convergence_failure() => false,
            Err(error) => return Err(error),
        };
        if contracts {
            std::mem::swap(&mut state.x, &mut endpoint_x);
            std::mem::swap(&mut state.mna_branch_currents, &mut endpoint_branches);
            std::mem::swap(&mut state.junction_bias, &mut endpoint_bias);
            return Ok(FullNewtonStep::Accepted);
        }
        self.compute_full_residual_with_gmin(state, gmin, source_scale)?;
        Ok(FullNewtonStep::Rejected)
    }

    /// Limit a Newton step on the generated compact models' nodes as the
    /// transient limits it: when the step would move one of their electrical
    /// node voltages by more than [`GENERATED_STEP_LIMIT`] at some instant,
    /// the whole step is scaled so that none moves further. The bound on a
    /// node's swing is `|dV_0| + sum_k |dV_k|`, which no instant exceeds. The
    /// direction, and so the exact Jacobian's Newton direction, is kept; a
    /// step inside the limit, as every step near the solution is, is taken
    /// as it is.
    fn limit_generated_newton_step(&self, delta: &mut HbNewtonStep) {
        #[cfg(feature = "veriloga-builtins-base")]
        {
            let mut largest: Value = 0.0;
            for &node in &self.generated_step_nodes {
                if !self.electrical_node(node) {
                    continue;
                }
                let Some((dc, harmonics)) = delta
                    .node_voltages
                    .get(node)
                    .and_then(|row| row.split_first())
                else {
                    continue;
                };
                let swing = dc.re.abs() + harmonics.iter().map(|value| value.norm()).sum::<Value>();
                largest = largest.max(swing);
            }
            if largest > GENERATED_STEP_LIMIT {
                let scale = GENERATED_STEP_LIMIT / largest;
                for row in delta
                    .node_voltages
                    .iter_mut()
                    .chain(delta.branch_currents.iter_mut())
                {
                    for value in row {
                        *value *= scale;
                    }
                }
            }
        }
        #[cfg(not(feature = "veriloga-builtins-base"))]
        let _ = delta;
    }

    /// Solve J * dX = -R at `state`. The outer error is a Jacobian assembly
    /// failure; the inner result is the linear solve's.
    fn newton_correction(
        &mut self,
        state: &HbSolverState,
        gmin: Value,
        abort: &dyn AbortSignal,
    ) -> Result<Result<HbNewtonStep, HbError>, HbError> {
        #[cfg(feature = "veriloga")]
        if self
            .veriloga_nonlinear_devices
            .iter()
            .any(HbVerilogADevice::has_wrapped_phases)
        {
            return self.wrapped_newton_correction(state, gmin, abort);
        }
        Ok(if self.config.use_exact_jacobian {
            self.solve_jacobian_system_exact(state, gmin, ExactRhs::Residual, abort)
        } else {
            let jacobian = self.build_full_jacobian_with_gmin(state, gmin)?;
            self.solve_jacobian_system(&jacobian, state)
        })
    }

    /// Root-mean-square size of a Newton correction. Each node or branch row
    /// is measured against its absolute tolerance plus `reltol` times the
    /// row's largest coefficient at the iterate, so newly excited harmonics
    /// share their row's scale.
    fn newton_step_size(
        &self,
        node_voltages: &[Vec<Complex64>],
        branch_currents: &[Vec<Complex64>],
        step: &HbNewtonStep,
        reltol: Value,
        current_abstol: Value,
    ) -> Value {
        let mut sum = 0.0;
        let mut count = 0usize;
        for (rows, step_rows, abstol) in [
            (node_voltages, &step.node_voltages, self.voltage_abstol),
            (branch_currents, &step.branch_currents, current_abstol),
        ] {
            for (row, step_row) in rows.iter().zip(step_rows) {
                let magnitude = row.iter().map(|value| value.norm()).fold(0.0, Value::max);
                let tolerance = abstol + reltol * magnitude;
                for value in step_row {
                    let ratio = value.norm() / tolerance;
                    sum += ratio * ratio;
                    count += 1;
                }
            }
        }
        (sum / count.max(1) as Value).sqrt()
    }

    fn ensure_newton_step_shape(&self, delta: &HbNewtonStep) -> Result<(), HbError> {
        let harmonic_count = self.num_harmonics + 1;
        if delta.node_voltages.len() != self.num_nodes
            || delta
                .node_voltages
                .iter()
                .any(|row| row.len() != harmonic_count)
            || delta.branch_currents.len() != self.exact_mna_branches().len()
            || delta
                .branch_currents
                .iter()
                .any(|row| row.len() != harmonic_count)
        {
            return Err(HbError::InvalidCircuit(
                "nonlinear HB line search received a malformed node/branch Newton step".to_string(),
            ));
        }
        Ok(())
    }

    /// Whether the collocation grid holds exactly as many time samples as a
    /// node has real spectral unknowns, Xyce's grid: the HB equations are
    /// then KCL at every sample. An oversampled grid enforces only the
    /// samples' projection onto the retained harmonics.
    pub(super) fn every_sample_is_an_equation(&self) -> bool {
        self.num_harmonics
            .checked_mul(2)
            .and_then(|unknowns| unknowns.checked_add(1))
            == Some(self.fft.size())
    }

    /// Set the state `alpha` times a Newton step from the saved iterate.
    ///
    /// Where every sample is an equation the coordinates take the step as it
    /// is: junction limiting belongs to the devices, which limit each time
    /// sample's junctions against `bias_orig`, the iterate's own, as Xyce's
    /// HB devices do while the solution vector takes the full Newton update.
    /// A junction limiter applied to the node voltages instead crept a 5 V
    /// supply node up from zero in logarithmic steps. On an oversampled grid
    /// a sample's limited bias is not held to its own KCL, and limited full
    /// steps ran the overdriven common-emitter stage's DC coefficients to
    /// kilovolts, so there the DC node coefficients keep the PN-limited
    /// steps and the devices are evaluated as sampled.
    fn set_newton_trial(
        &self,
        state: &mut HbSolverState,
        x_orig: &[Vec<Complex64>],
        branch_orig: &[Vec<Complex64>],
        bias_orig: Option<&native_bjt::PeriodicJunctionBias>,
        delta: &HbNewtonStep,
        alpha: Value,
    ) {
        state.junction_bias = bias_orig.map(native_bjt::PeriodicJunctionBias::trial);
        let node_limited = !self.every_sample_is_an_equation();
        let vt = 0.02585; // Thermal voltage at 300K
        for (node, dx_node) in delta.node_voltages.iter().enumerate() {
            for (k, &dx) in dx_node.iter().enumerate() {
                if node < state.x.len() && k < state.x[node].len() {
                    let v_old = x_orig[node][k].re;
                    let v_new = v_old + alpha * dx.re;
                    let v_new = if node_limited && k == 0 && self.electrical_node(node) {
                        limit_pn_voltage(v_old, v_new, vt)
                    } else {
                        v_new
                    };
                    // The DC coefficient of a real waveform has no
                    // imaginary degree of freedom. Keeping a stale or
                    // updated imaginary part here would make the line
                    // search evaluate a state that the realified Newton
                    // system cannot represent.
                    let im_new = if k == 0 {
                        0.0
                    } else {
                        x_orig[node][k].im + alpha * dx.im
                    };
                    state.x[node][k] = Complex64::new(v_new, im_new);
                }
            }
        }
        for (branch, delta_spectrum) in delta.branch_currents.iter().enumerate() {
            for (harmonic, &delta_current) in delta_spectrum.iter().enumerate() {
                let value = branch_orig[branch][harmonic] + alpha * delta_current;
                state.mna_branch_currents[branch][harmonic] = if harmonic == 0 {
                    Complex64::new(value.re, 0.0)
                } else {
                    value
                };
            }
        }
    }

    /// Add nonlinear device contributions to residual
    fn add_nonlinear_residual(&mut self, state: &mut HbSolverState) -> Result<(), HbError> {
        if self.nonlinear_devices.is_empty() {
            self.add_native_periodic_residual(state)?;
            state.compute_residual_norm();
            return Ok(());
        }
        let n_time = self.fft.size();

        // Convert spectral voltages to time domain
        let v_time: Vec<Vec<Value>> = (0..self.num_nodes)
            .map(|node| self.fft.to_time_domain(&state.x[node]))
            .collect();

        // Accumulate nonlinear currents at each time point
        let mut i_time = vec![vec![0.0; n_time]; self.num_nodes];

        if !self.nonlinear_devices.is_empty() {
            let mut node_voltages = vec![0.0; self.num_nodes];
            for t in 0..n_time {
                for node in 0..self.num_nodes {
                    node_voltages[node] = v_time[node][t];
                }
                for device in &self.nonlinear_devices {
                    for (node, current) in device.evaluate(&node_voltages) {
                        if node < i_time.len() {
                            i_time[node][t] += current;
                        }
                    }
                }
            }
        }

        // Convert nonlinear currents to frequency domain and ADD to residual
        // Device returns stamped contribution (current INTO node, already with correct sign)
        for (node, i_waveform) in i_time.iter().enumerate().take(self.num_nodes) {
            let i_spectrum = self.fft.to_frequency_domain(i_waveform);
            for (k, &i_k) in i_spectrum.iter().enumerate() {
                if k <= self.num_harmonics && node < state.residual.len() {
                    state.residual[node][k] += i_k;
                    state.residual_scale[node][k] += i_k.norm();
                }
            }
        }

        // Charge storage: the capacitive current delivered into a node is
        // d/dt of the delivered charge, i.e. jw_k * Q_k per harmonic. The
        // charge waveform comes from the same time grid as the resistive
        // currents, so charge and current stay phase-consistent.
        if self
            .nonlinear_devices
            .iter()
            .any(|d| d.has_charge_storage())
        {
            let omega0 = 2.0 * PI * self.config.fundamental_freq;
            let mut q_time = vec![vec![0.0; n_time]; self.num_nodes];
            let mut node_voltages = vec![0.0; self.num_nodes];
            for t in 0..n_time {
                for node in 0..self.num_nodes {
                    node_voltages[node] = v_time[node][t];
                }
                for device in &self.nonlinear_devices {
                    for (node, charge) in device.charge(&node_voltages) {
                        if node < q_time.len() {
                            q_time[node][t] += charge;
                        }
                    }
                }
            }

            for (node, q_waveform) in q_time.iter().enumerate().take(self.num_nodes) {
                let q_spectrum = self.fft.to_frequency_domain(q_waveform);
                for (k, &q_k) in q_spectrum.iter().enumerate() {
                    if k <= self.num_harmonics && node < state.residual.len() {
                        let omega_k = (k as f64) * omega0;
                        state.residual[node][k] += Complex64::new(0.0, omega_k) * q_k;
                        state.residual_scale[node][k] += omega_k * q_k.norm();
                    }
                }
            }
        }

        self.add_native_periodic_residual(state)?;
        state.compute_residual_norm();
        Ok(())
    }

    /// Build full Jacobian matrix for Newton iteration
    ///
    /// Structure: block matrix [node_i, k][node_j, l] where:
    /// - Diagonal blocks (k == l): linear admittance + linearized nonlinear
    /// - Off-diagonal blocks: nonlinear coupling via FFT convolution
    ///
    /// For efficiency, we flatten to one complex matrix over canonical
    /// `[node + branch][harmonic]` coordinates. Nonlinear blocks remain
    /// strictly node-to-node.
    fn build_full_jacobian(
        &mut self,
        state: &HbSolverState,
    ) -> Result<Vec<Vec<Complex64>>, HbError> {
        let n = self.num_nodes;
        let branch_count = self.exact_mna_branches().len();
        let h = self.num_harmonics + 1;
        let entity_count = n.checked_add(branch_count).ok_or_else(|| {
            HbError::InvalidCircuit("nonlinear HB MNA dimension exceeds this platform".to_string())
        })?;
        let size = entity_count.checked_mul(h).ok_or_else(|| {
            HbError::InvalidCircuit(
                "nonlinear HB spectral MNA dimension exceeds this platform".to_string(),
            )
        })?;
        let omega0 = 2.0 * PI * self.config.fundamental_freq;

        // The dense spectral Jacobian is `size` rows of `size` complex
        // entries; ask the allocator for the whole of it before any row
        // exists, so one this machine cannot hold is a typed failure.
        crate::analysis::confirm_working_values(
            "harmonic-balance spectral Jacobian",
            size.saturating_mul(size).saturating_mul(2),
        )?;
        let mut jac = vec![vec![Complex64::new(0.0, 0.0); size]; size];

        // --- Linear part: block-diagonal per harmonic ---
        // Residual = I_source - Y*V, so J = ∂res/∂V = -Y
        for k in 0..h {
            let omega_k = (k as f64) * omega0;

            // Conductance contribution: -G (negative because residual = ... - G*V)
            for &(i, j, g) in &self.g_matrix {
                if i < n && j < n {
                    let row = i * h + k;
                    let col = j * h + k;
                    jac[row][col] -= g;
                }
            }

            // Capacitance contribution: -jωC
            for &(i, j, c) in &self.c_matrix {
                if i < n && j < n {
                    let row = i * h + k;
                    let col = j * h + k;
                    jac[row][col] -= Complex64::new(0.0, omega_k) * c;
                }
            }

            // Inductance contribution: -1/(jωL)
            for &(i, j, l) in &self.l_matrix {
                if i < n && j < n && l.abs() > 1e-30 {
                    let row = i * h + k;
                    let col = j * h + k;
                    if k == 0 {
                        // DC: short circuit
                        jac[row][col] -= inductor_dc_short_admittance(l);
                    } else {
                        // AC: Y_L = -j/(ωL)
                        jac[row][col] -= Complex64::new(0.0, -1.0 / (omega_k * l));
                    }
                }
            }

            // Exact MNA incidence and branch constitutive equations. The
            // residual convention is source-minus-current for KCL and
            // authored/constitutive voltage minus terminal drop for KVL.
            for (branch_index, branch) in self.exact_mna_branches().iter().enumerate() {
                let branch_entity = n + branch_index;
                let branch_coordinate = branch_entity * h + k;
                let (_, node_pos, node_neg) = branch.ordinal_and_terminals();
                if node_pos > 0 {
                    let node_coordinate = (node_pos - 1) * h + k;
                    jac[node_coordinate][branch_coordinate] -= 1.0;
                    if !matches!(
                        branch,
                        ExactMnaBranch::ConstitutivePort { .. }
                            | ExactMnaBranch::AuxiliaryState { .. }
                    ) {
                        jac[branch_coordinate][node_coordinate] -= 1.0;
                    }
                }
                if node_neg > 0 {
                    let node_coordinate = (node_neg - 1) * h + k;
                    jac[node_coordinate][branch_coordinate] += 1.0;
                    if !matches!(
                        branch,
                        ExactMnaBranch::ConstitutivePort { .. }
                            | ExactMnaBranch::AuxiliaryState { .. }
                    ) {
                        jac[branch_coordinate][node_coordinate] += 1.0;
                    }
                }
                if let ExactMnaBranch::Inductor { inductance, .. } = branch {
                    jac[branch_coordinate][branch_coordinate] +=
                        Complex64::new(0.0, omega_k * *inductance);
                }
                if let ExactMnaBranch::Resistor { resistance, .. } = branch {
                    jac[branch_coordinate][branch_coordinate] += *resistance;
                }
            }
            for &(row, column, value) in &self.exact_mna_static_entries {
                jac[row * h + k][column * h + k] -= value;
            }
            for &(row, column, inductance) in &self.exact_mna_inductance_entries {
                jac[row * h + k][column * h + k] += Complex64::new(0.0, omega_k * inductance);
            }
            for network in &self.exact_periodic_networks {
                network.try_visit_direct_entries(omega_k, entity_count, |row, column, value| {
                    jac[row * h + k][column * h + k] -= value;
                })?;
            }
        }

        // --- Nonlinear part: requires FFT-based evaluation ---
        if self.has_nonlinear_devices() {
            self.add_nonlinear_jacobian(&mut jac, state)?;
        }

        Ok(jac)
    }

    /// Add nonlinear Jacobian contributions via FFT (Toeplitz/convolution)
    ///
    /// For nonlinear devices, the frequency-domain Jacobian is a Toeplitz matrix
    /// representing convolution: J`[k,l]` = G[k-l] where G is the DFT of g(t).
    ///
    /// This is the implementation that exactly matches the
    /// FFT-based residual computation, ensuring proper Newton convergence.
    fn add_nonlinear_jacobian(
        &mut self,
        jac: &mut [Vec<Complex64>],
        state: &HbSolverState,
    ) -> Result<(), HbError> {
        let h = self.num_harmonics + 1;
        let omega = std::f64::consts::TAU * self.config.fundamental_freq;
        // Share the sparse physical derivatives with the matrix-free solver
        // and PAC, including constitutive rows for internal branch currents.
        for charge in [false, true] {
            let spectra = if charge {
                self.capacitance_spectra(state, self.num_harmonics, false)?
            } else {
                self.conductance_spectra(state, self.num_harmonics, false)?
            };
            for (i, j, spectrum) in spectra {
                for k in 0..h {
                    let factor = if charge {
                        Complex64::new(0.0, omega * k as Value)
                    } else {
                        Complex64::new(1.0, 0.0)
                    };
                    for l in 0..h {
                        if let Some(&value) = spectrum.get(k.abs_diff(l)) {
                            let value = if k >= l { value } else { value.conj() };
                            jac[i * h + k][j * h + l] -= factor * value;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Keep the factorization that certified this correction for the next
    /// one.
    fn keep_exact_direct_matrix(
        &mut self,
        matrix: Option<ExactDirectMatrix>,
        size: usize,
        abort: &dyn AbortSignal,
    ) -> Result<(), HbError> {
        self.exact_direct_matrix = matrix;
        self.exact_direct_preferred = true;
        if abort.is_aborted() {
            return Err(HbError::Aborted);
        }
        if self.config.verbose {
            log::debug!("HB exact {size}x{size} sparse direct solve: componentwise certified");
        }
        Ok(())
    }

    /// Solve the Newton step with the EXACT Jacobian in real-split form.
    ///
    /// The one-sided residual depends on both `c_m` and `c_m*` (perturbing a
    /// coefficient perturbs its implied conjugate), so the exact derivative
    /// carries a Toeplitz part `T = dI_k/dc_m = -G[k-m]` AND a Hankel part
    /// `H = dI_k/dc_m* = -G[k+m]` (plus the matching `jw_k*C` charge terms).
    /// `H` is antilinear, so the system is assembled over real unknowns
    /// `[a_0, a_1, b_1, ...]` per node (`c_k = a_k + j b_k`, `b_0 = 0`):
    /// the Toeplitz block maps to `[[Re T, -Im T], [Im T, Re T]]` and the
    /// Hankel block to `[[Re H, Im H], [Im H, -Re H]]`; the DC row keeps only
    /// its real equation and the DC column only its real unknown. Hankel
    /// indices reach `k + m = 2H`, so the coupling spectra are sampled out to
    /// twice the solution's harmonic count (alias-capped by the FFT grid).
    /// The Newton correction of the exact Jacobian, on the right-hand side
    /// `rhs_choice` names.
    fn solve_jacobian_system_exact(
        &mut self,
        state: &HbSolverState,
        gmin: Value,
        rhs_choice: ExactRhs<'_>,
        abort: &dyn AbortSignal,
    ) -> Result<HbNewtonStep, HbError> {
        let n = self.num_nodes;
        let branch_count = self.exact_mna_branches().len();
        let entity_count = n.checked_add(branch_count).ok_or_else(|| {
            HbError::InvalidCircuit("nonlinear HB MNA dimension exceeds this platform".to_string())
        })?;
        let h = self.num_harmonics.checked_add(1).ok_or_else(|| {
            HbError::InvalidCircuit(
                "nonlinear HB harmonic component count exceeds this platform".to_string(),
            )
        })?;
        let w = self
            .num_harmonics
            .checked_mul(2)
            .and_then(|value| value.checked_add(1))
            .ok_or_else(|| {
                HbError::InvalidCircuit(
                    "nonlinear HB realified harmonic width exceeds this platform".to_string(),
                )
            })?;
        let size = entity_count.checked_mul(w).ok_or_else(|| {
            HbError::InvalidCircuit(
                "nonlinear HB realified MNA dimension exceeds this platform".to_string(),
            )
        })?;
        let omega0 = 2.0 * PI * self.config.fundamental_freq;

        // Row/column index helpers in the real layout.
        let re_idx = |entity: usize, k: usize| -> usize {
            if k == 0 {
                entity * w
            } else {
                entity * w + 2 * k - 1
            }
        };
        let im_idx = |entity: usize, k: usize| -> usize { entity * w + 2 * k };
        let exact_step = |solution: &[Complex64]| {
            let mut node_voltages = vec![vec![Complex64::new(0.0, 0.0); h]; n];
            for (node, harmonics) in node_voltages.iter_mut().enumerate().take(n) {
                for (k, phasor) in harmonics.iter_mut().enumerate().take(h) {
                    let re = solution[re_idx(node, k)].re;
                    let im = if k > 0 {
                        solution[im_idx(node, k)].re
                    } else {
                        0.0
                    };
                    *phasor = Complex64::new(re, im);
                }
            }
            let mut branch_currents = vec![vec![Complex64::new(0.0, 0.0); h]; branch_count];
            for (branch, spectrum) in branch_currents.iter_mut().enumerate() {
                let entity = n + branch;
                for (k, coefficient) in spectrum.iter_mut().enumerate() {
                    let re = solution[re_idx(entity, k)].re;
                    let im = if k > 0 {
                        solution[im_idx(entity, k)].re
                    } else {
                        0.0
                    };
                    *coefficient = Complex64::new(re, im);
                }
            }
            HbNewtonStep {
                node_voltages,
                branch_currents,
            }
        };

        // Realified RHS: -residual, DC keeps only its real equation.
        let mut rhs = vec![0.0; size];
        for node in 0..n {
            for k in 0..h {
                let r = state.residual[node][k];
                rhs[re_idx(node, k)] = -r.re;
                if k > 0 {
                    rhs[im_idx(node, k)] = -r.im;
                }
            }
        }
        for branch in 0..branch_count {
            for k in 0..h {
                let residual = state.mna_branch_residual[branch][k];
                let entity = n + branch;
                rhs[re_idx(entity, k)] = -residual.re;
                if k > 0 {
                    rhs[im_idx(entity, k)] = -residual.im;
                }
            }
        }

        match rhs_choice {
            ExactRhs::Residual => {}
            ExactRhs::Held(rows) => {
                for &row in rows {
                    rhs[re_idx(row, 0)] = 0.0;
                }
            }
            ExactRhs::Unit(row) => {
                rhs.fill(0.0);
                rhs[re_idx(row, 0)] = 1.0;
            }
        }

        // Large exact systems take the branch-aware matrix-free route until
        // its restarted GMRES stagnates: a correction that needs more than
        // one call's restarts, or that GMRES cannot certify. From there a
        // sparse factorization of the streamed operator entries, while those
        // fit the direct budget, solves each correction it certifies, and
        // GMRES returns once it does not. An explicit Krylov request keeps
        // the matrix-free route throughout. A candidate is accepted only
        // after the matrix package independently certifies its componentwise
        // backward error from the streamed operator entries. Numerical
        // failure may recover through dense elimination only below the
        // automatic Krylov threshold; structural, non-finite, allocation, and
        // large-system failures are fail-closed.
        let try_krylov = self.config.use_krylov || size >= super::krylov::KRYLOV_AUTO_THRESHOLD;
        if try_krylov && entity_count > 0 {
            let extended = self.num_harmonics.checked_mul(2).ok_or_else(|| {
                HbError::InvalidCircuit(
                    "nonlinear HB coupling span exceeds this platform".to_string(),
                )
            })?;
            let mut g_spectra = if self.has_nonlinear_devices() {
                self.conductance_spectra(state, extended, false)?
            } else {
                Vec::new()
            };
            let mut c_spectra = if self.has_nonlinear_devices() {
                self.capacitance_spectra(state, extended, false)?
            } else {
                Vec::new()
            };
            unfold_collocation_spectra(&mut g_spectra, self.fft.size(), extended);
            unfold_collocation_spectra(&mut c_spectra, self.fft.size(), extended);
            // Held outside the solver while the operator borrows it; a
            // certified direct correction puts both back, and a stagnated
            // GMRES correction sets the preference again.
            let mut direct_matrix = self.exact_direct_matrix.take();
            let direct_preferred = std::mem::take(&mut self.exact_direct_preferred);
            let operator = ExactHbOperator {
                non_electrical_nodes: &self.non_electrical_nodes,
                num_nodes: n,
                num_components: h,
                real_width: w,
                omega0,
                gmin,
                g_matrix: &self.g_matrix,
                c_matrix: &self.c_matrix,
                l_matrix: &self.l_matrix,
                g_spectra: &g_spectra,
                c_spectra: &c_spectra,
                mna_branches: self.exact_mna_branches(),
                mna_static_entries: &self.exact_mna_static_entries,
                mna_inductance_entries: &self.exact_mna_inductance_entries,
                periodic_networks: &self.exact_periodic_networks,
            };
            operator.validate()?;
            let homogeneous = operator.homogeneous_rows();
            let rhs_complex = rhs
                .iter()
                .map(|&value| Complex64::new(value, 0.0))
                .collect::<Vec<_>>();
            let direct_allowed = !self.config.use_krylov;
            let direct_tried = direct_allowed && direct_preferred;
            if direct_tried
                && let Some(solution) = exact_hb_direct_correction(
                    &mut direct_matrix,
                    &operator,
                    &homogeneous,
                    &rhs_complex,
                )
            {
                self.keep_exact_direct_matrix(direct_matrix, size, abort)?;
                return Ok(exact_step(&solution));
            }
            if abort.is_aborted() {
                return Err(HbError::Aborted);
            }
            let couplings = CollocationCouplings::sample(
                &operator,
                HbFft::try_with_size(self.fft.num_harmonics(), self.fft.size())?,
            );
            let preconditioner = ExactHbPreconditioner::build(&operator);
            let restart = super::krylov::bounded_gmres_restart(self.config.gmres_restart, size);
            let mut outcome = super::krylov::gmres_with_abort(
                &|input| couplings.apply(&operator, input),
                &preconditioner,
                &rhs_complex,
                restart,
                EXACT_GMRES_RESTARTS,
                &|| abort.is_aborted(),
            )
            .map_err(|_| HbError::Aborted)?;
            if abort.is_aborted() {
                return Err(HbError::Aborted);
            }
            let mut report = None;
            let mut qualification = if outcome.solution.len() != size {
                Err(rspice_matrix::SolverError::InvalidCircuit(format!(
                    "exact HB GMRES returned {} values for a {size}-unknown system",
                    outcome.solution.len()
                )))
            } else if outcome
                .solution
                .iter()
                .any(|value| !value.re.is_finite() || !value.im.is_finite())
                || !outcome.relative_residual.is_finite()
            {
                Err(rspice_matrix::SolverError::Overflow)
            } else {
                match exact_hb_candidate_report(
                    &operator,
                    &homogeneous,
                    &mut outcome.solution,
                    &rhs_complex,
                ) {
                    Ok((candidate_report, relative_residual)) => {
                        outcome.relative_residual = relative_residual;
                        let result = if candidate_report.is_accepted() {
                            Ok(())
                        } else {
                            Err(rspice_matrix::SolverError::InaccurateSolution(
                                candidate_report.componentwise_error(),
                            ))
                        };
                        report = Some(candidate_report);
                        result
                    }
                    Err(error) => Err(error),
                }
            };

            // A global normwise GMRES tolerance can hide a poor equation in
            // mixed KCL/KVL systems. Keep the strict componentwise
            // certificate and assess every finite candidate, including a
            // GMRES stagnation result. The normwise flag cannot determine
            // whether the componentwise certificate passes. Power-of-two row
            // scaling makes GMRES spend its residual budget in proportion to
            // each equation's exact
            // acceptance threshold without changing the represented system.
            if matches!(
                &qualification,
                Err(rspice_matrix::SolverError::InaccurateSolution(_))
            ) && let Some(mut current_report) = report.take()
            {
                const MAX_REFINEMENTS: usize = 5;
                const MIN_IMPROVEMENT_FACTOR: Value = 0.5;
                let mut row_scale = Vec::new();
                let mut inverse_row_scale = Vec::new();
                let mut scaled_rhs = Vec::new();
                if row_scale.try_reserve_exact(size).is_err()
                    || inverse_row_scale.try_reserve_exact(size).is_err()
                    || scaled_rhs.try_reserve_exact(size).is_err()
                {
                    qualification = Err(rspice_matrix::SolverError::OutOfMemory);
                }
                // The collocation product rounds relative to each waveform's
                // peak, and the row scaling below can magnify that past a
                // small row's acceptance threshold. A refinement that stalls
                // on it finishes on the streamed entries.
                let mut streamed_products = false;
                let mut refinements = 0;
                while refinements < MAX_REFINEMENTS {
                    refinements += 1;
                    if matches!(&qualification, Err(rspice_matrix::SolverError::OutOfMemory)) {
                        break;
                    }
                    if abort.is_aborted() {
                        return Err(HbError::Aborted);
                    }

                    let previous_acceptance_ratio = current_report.acceptance_ratio();
                    row_scale.clear();
                    inverse_row_scale.clear();
                    scaled_rhs.clear();
                    for row in 0..size {
                        let Some(scale) = current_report.refinement_row_scale(row) else {
                            qualification = Err(rspice_matrix::SolverError::InvalidCircuit(
                                "exact HB refinement report has inconsistent dimensions"
                                    .to_string(),
                            ));
                            break;
                        };
                        row_scale.push(scale);
                        inverse_row_scale.push(scale.recip());
                        scaled_rhs.push(current_report.residual()[row] * scale);
                    }
                    if row_scale.len() != size {
                        break;
                    }
                    if inverse_row_scale.iter().any(|value| !value.is_finite())
                        || scaled_rhs
                            .iter()
                            .any(|value| !value.re.is_finite() || !value.im.is_finite())
                    {
                        qualification = Err(rspice_matrix::SolverError::Overflow);
                        break;
                    }

                    let scaled_preconditioner = RowScaledExactHbPreconditioner {
                        base: &preconditioner,
                        inverse_row_scale: &inverse_row_scale,
                    };
                    let correction = super::krylov::gmres_with_abort(
                        &|input| {
                            let mut output = if streamed_products {
                                operator.apply(input)
                            } else {
                                couplings.apply(&operator, input)
                            };
                            for (value, &scale) in output.iter_mut().zip(&row_scale) {
                                *value *= scale;
                            }
                            output
                        },
                        &scaled_preconditioner,
                        &scaled_rhs,
                        restart,
                        EXACT_GMRES_RESTARTS,
                        &|| abort.is_aborted(),
                    )
                    .map_err(|_| HbError::Aborted)?;
                    if abort.is_aborted() {
                        return Err(HbError::Aborted);
                    }
                    outcome.iterations = outcome.iterations.saturating_add(correction.iterations);
                    if correction.solution.len() != size {
                        qualification = Err(rspice_matrix::SolverError::InvalidCircuit(format!(
                            "exact HB refinement returned {} values for a {size}-unknown system",
                            correction.solution.len()
                        )));
                        break;
                    }
                    if !correction.relative_residual.is_finite()
                        || correction
                            .solution
                            .iter()
                            .any(|value| !value.re.is_finite() || !value.im.is_finite())
                    {
                        qualification = Err(rspice_matrix::SolverError::Overflow);
                        break;
                    }
                    for (value, correction) in outcome.solution.iter_mut().zip(&correction.solution)
                    {
                        *value += correction;
                        if !value.re.is_finite() || !value.im.is_finite() {
                            qualification = Err(rspice_matrix::SolverError::Overflow);
                            break;
                        }
                    }
                    if matches!(&qualification, Err(rspice_matrix::SolverError::Overflow)) {
                        break;
                    }

                    let (refined_report, relative_residual) = match exact_hb_candidate_report(
                        &operator,
                        &homogeneous,
                        &mut outcome.solution,
                        &rhs_complex,
                    ) {
                        Ok(report) => report,
                        Err(error) => {
                            qualification = Err(error);
                            break;
                        }
                    };
                    outcome.relative_residual = relative_residual;
                    if refined_report.is_accepted() {
                        qualification = Ok(());
                        break;
                    }

                    qualification = Err(rspice_matrix::SolverError::InaccurateSolution(
                        refined_report.componentwise_error(),
                    ));
                    let improved = refined_report.acceptance_ratio()
                        < previous_acceptance_ratio * MIN_IMPROVEMENT_FACTOR;
                    current_report = refined_report;
                    if !improved || refinements == MAX_REFINEMENTS {
                        if streamed_products {
                            break;
                        }
                        streamed_products = true;
                        refinements = 0;
                    }
                }
            }
            if qualification.is_err()
                && direct_allowed
                && !direct_tried
                && let Some(solution) = exact_hb_direct_correction(
                    &mut direct_matrix,
                    &operator,
                    &homogeneous,
                    &rhs_complex,
                )
            {
                self.keep_exact_direct_matrix(direct_matrix, size, abort)?;
                return Ok(exact_step(&solution));
            }
            match qualification {
                Ok(()) => {
                    if self.config.verbose {
                        log::debug!(
                            "HB exact matrix-free solve: {} iterations, componentwise certified \
                             (reported normwise relative residual {:.2e})",
                            outcome.iterations,
                            outcome.relative_residual
                        );
                    }
                    self.exact_direct_preferred = direct_allowed
                        && outcome.iterations > restart.saturating_mul(EXACT_GMRES_RESTARTS);
                    return Ok(exact_step(&outcome.solution));
                }
                Err(error) if exact_krylov_dense_recovery_allowed(size, &error) => {
                    log::debug!(
                        "HB exact matrix-free step was not certified after {} iterations \
                         (reported relative residual {:.2e}: {}); using bounded dense recovery",
                        outcome.iterations,
                        outcome.relative_residual,
                        error
                    );
                }
                Err(error) => {
                    return Err(Self::map_linear_solve_error_with_context(
                        error,
                        &format!(
                            "HB exact {size}x{size} matrix-free Newton step is uncertified after {} \
                             iterations (reported normwise relative residual {:.3e})",
                            outcome.iterations, outcome.relative_residual
                        ),
                    ));
                }
            }
        }

        // Toeplitz part (linear + GMIN + nonlinear G and charge), expanded
        // from the existing complex assembly.
        let jac_c = self.build_full_jacobian_with_gmin(state, gmin)?;
        let mut a = vec![vec![0.0; size]; size];
        for i in 0..entity_count {
            for k in 0..h {
                for j in 0..entity_count {
                    for l in 0..h {
                        let t = jac_c[i * h + k][j * h + l];
                        if t.re == 0.0 && t.im == 0.0 {
                            continue;
                        }
                        let row_re = re_idx(i, k);
                        let col_re = re_idx(j, l);
                        a[row_re][col_re] += t.re;
                        if l > 0 {
                            a[row_re][im_idx(j, l)] += -t.im;
                        }
                        if k > 0 {
                            let row_im = im_idx(i, k);
                            a[row_im][col_re] += t.im;
                            if l > 0 {
                                a[row_im][im_idx(j, l)] += t.re;
                            }
                        }
                    }
                }
            }
        }

        // Hankel part: H = -(G[k+m]) and -(jw_k * C[k+m]), m >= 1.
        if self.has_nonlinear_devices() {
            let extended = self.num_harmonics.checked_mul(2).ok_or_else(|| {
                HbError::InvalidCircuit(
                    "nonlinear HB coupling span exceeds this platform".to_string(),
                )
            })?;
            let mut g_spectra = self.conductance_spectra(state, extended, false)?;
            let mut c_spectra = self.capacitance_spectra(state, extended, false)?;
            unfold_collocation_spectra(&mut g_spectra, self.fft.size(), extended);
            unfold_collocation_spectra(&mut c_spectra, self.fft.size(), extended);

            let mut add_hankel = |i: usize, j: usize, k: usize, m: usize, hval: Complex64| {
                let row_re = re_idx(i, k);
                a[row_re][re_idx(j, m)] += hval.re;
                a[row_re][im_idx(j, m)] += hval.im;
                if k > 0 {
                    let row_im = im_idx(i, k);
                    a[row_im][re_idx(j, m)] += hval.im;
                    a[row_im][im_idx(j, m)] += -hval.re;
                }
            };

            for (i, j, spec) in &g_spectra {
                for k in 0..h {
                    for m in 1..h {
                        if let Some(&g) = spec.get(k + m) {
                            add_hankel(*i, *j, k, m, -g);
                        }
                    }
                }
            }
            for (i, j, spec) in &c_spectra {
                for k in 0..h {
                    let jw = Complex64::new(0.0, (k as f64) * omega0);
                    for m in 1..h {
                        if let Some(&c) = spec.get(k + m) {
                            add_hankel(*i, *j, k, m, -(jw * c));
                        }
                    }
                }
            }
        }

        let solution = self.solve_real_linear_system(&a, &rhs)?;

        let mut node_voltages = vec![vec![Complex64::new(0.0, 0.0); h]; n];
        for node in 0..n {
            for k in 0..h {
                let re = solution[re_idx(node, k)];
                let im = if k > 0 {
                    solution[im_idx(node, k)]
                } else {
                    0.0
                };
                node_voltages[node][k] = Complex64::new(re, im);
            }
        }
        let mut branch_currents = vec![vec![Complex64::new(0.0, 0.0); h]; branch_count];
        for (branch, spectrum) in branch_currents.iter_mut().enumerate() {
            let entity = n + branch;
            for (k, coefficient) in spectrum.iter_mut().enumerate() {
                let re = solution[re_idx(entity, k)];
                let im = if k > 0 {
                    solution[im_idx(entity, k)]
                } else {
                    0.0
                };
                *coefficient = Complex64::new(re, im);
            }
        }

        Ok(HbNewtonStep {
            node_voltages,
            branch_currents,
        })
    }

    /// Solve the Jacobian system: J * ΔX = -R
    ///
    /// Large systems use restarted GMRES with a per-harmonic block-Jacobi
    /// preconditioner (O(size²) per Krylov iteration instead of the dense
    /// solve's O(size³)); small systems and any Krylov stagnation take the
    /// exact dense elimination, so the Krylov path can change only speed,
    /// never convergence.
    ///
    /// Returns flattened delta_x vector that maps back to `[node][harmonic]`.
    fn solve_jacobian_system(
        &self,
        jac: &[Vec<Complex64>],
        state: &HbSolverState,
    ) -> Result<HbNewtonStep, HbError> {
        let n = self.num_nodes;
        let branch_count = self.exact_mna_branches().len();
        if branch_count > 0 && self.config.use_krylov {
            return Err(HbError::InvalidCircuit(
                "forced Krylov nonlinear HB with exact MNA branches requires the branch-aware complex operator"
                    .to_string(),
            ));
        }
        let entity_count = n.checked_add(branch_count).ok_or_else(|| {
            HbError::InvalidCircuit("nonlinear HB MNA dimension exceeds this platform".to_string())
        })?;
        let h = self.num_harmonics + 1;
        let size = entity_count.checked_mul(h).ok_or_else(|| {
            HbError::InvalidCircuit(
                "nonlinear HB complex MNA dimension exceeds this platform".to_string(),
            )
        })?;

        // Flatten RHS (negative residual)
        let mut rhs = Vec::with_capacity(size);
        for node in 0..n {
            for k in 0..h {
                rhs.push(-state.residual[node][k]);
            }
        }
        for branch in 0..branch_count {
            for k in 0..h {
                rhs.push(-state.mna_branch_residual[branch][k]);
            }
        }
        if jac.len() != size || jac.iter().any(|row| row.len() != size) || rhs.len() != size {
            return Err(HbError::InvalidCircuit(format!(
                "nonlinear HB complex Newton system has Jacobian/RHS dimensions {}/{}; expected {size}",
                jac.len(),
                rhs.len()
            )));
        }

        // The legacy complex Krylov preconditioner is node-only. Preserve the
        // dense exact-MNA seam until the dedicated branch-aware operator lands.
        let try_krylov = branch_count == 0
            && (self.config.use_krylov || size >= super::krylov::KRYLOV_AUTO_THRESHOLD);
        let flat_solution = if try_krylov && n > 0 && h > 0 {
            match self.solve_jacobian_krylov(jac, &rhs, n, h) {
                Some(solution) => solution,
                None => self.solve_complex_linear_system(jac, &rhs)?,
            }
        } else {
            self.solve_complex_linear_system(jac, &rhs)?
        };

        if flat_solution.len() != size
            || flat_solution
                .iter()
                .any(|value| !value.re.is_finite() || !value.im.is_finite())
        {
            return Err(HbError::InvalidCircuit(
                "nonlinear HB complex Newton solve produced a malformed or non-finite step"
                    .to_string(),
            ));
        }
        let mut node_voltages = vec![vec![Complex64::new(0.0, 0.0); h]; n];
        for (node, spectrum) in node_voltages.iter_mut().enumerate() {
            for (harmonic, coefficient) in spectrum.iter_mut().enumerate() {
                let value = flat_solution[node * h + harmonic];
                *coefficient = if harmonic == 0 {
                    Complex64::new(value.re, 0.0)
                } else {
                    value
                };
            }
        }
        let mut branch_currents = vec![vec![Complex64::new(0.0, 0.0); h]; branch_count];
        for (branch, spectrum) in branch_currents.iter_mut().enumerate() {
            let entity = n + branch;
            for (harmonic, coefficient) in spectrum.iter_mut().enumerate() {
                let value = flat_solution[entity * h + harmonic];
                *coefficient = if harmonic == 0 {
                    Complex64::new(value.re, 0.0)
                } else {
                    value
                };
            }
        }

        Ok(HbNewtonStep {
            node_voltages,
            branch_currents,
        })
    }

    /// Attempt the Newton-step solve via block-Jacobi-preconditioned GMRES.
    ///
    /// Returns `None` when GMRES stagnates or fails to reach the inner
    /// tolerance — the caller then takes the exact dense path.
    fn solve_jacobian_krylov(
        &self,
        jac: &[Vec<Complex64>],
        rhs: &[Complex64],
        num_nodes: usize,
        num_components: usize,
    ) -> Option<Vec<Complex64>> {
        use super::krylov::{BlockJacobiPreconditioner, gmres};

        let preconditioner = BlockJacobiPreconditioner::build(jac, num_nodes, num_components);
        let matvec = |x: &[Complex64]| -> Vec<Complex64> {
            jac.iter()
                .map(|row| row.iter().zip(x).map(|(m, v)| m * v).sum())
                .collect()
        };

        let restart = super::krylov::bounded_gmres_restart(self.config.gmres_restart, rhs.len());
        let outcome = gmres(&matvec, &preconditioner, rhs, restart, 4);

        if outcome.converged {
            if self.config.verbose {
                log::debug!(
                    "HB Krylov solve: {} iterations, relative residual {:.2e}",
                    outcome.iterations,
                    outcome.relative_residual
                );
            }
            Some(outcome.solution)
        } else {
            log::debug!(
                "HB Krylov solve stagnated after {} iterations (relative residual {:.2e}); \
                 falling back to dense elimination",
                outcome.iterations,
                outcome.relative_residual
            );
            None
        }
    }
}

#[cfg(test)]
mod exact_matrix_free_tests {
    use super::*;

    fn fixture<'a>(
        g: &'a [(usize, usize, Value)],
        c: &'a [(usize, usize, Value)],
        g_spectra: &'a [PeriodicSpectrum],
        c_spectra: &'a [PeriodicSpectrum],
    ) -> ExactHbOperator<'a> {
        ExactHbOperator {
            non_electrical_nodes: &[],
            num_nodes: 2,
            num_components: 3,
            real_width: 5,
            omega0: 2.0 * PI * 1.0e6,
            gmin: 1e-12,
            g_matrix: g,
            c_matrix: c,
            l_matrix: &[],
            g_spectra,
            c_spectra,
            mna_branches: &[],
            mna_static_entries: &[],
            mna_inductance_entries: &[],
            periodic_networks: &[],
        }
    }

    fn assert_close(actual: Complex64, expected: Complex64) {
        let scale = actual.norm().max(expected.norm()).max(1.0);
        assert!(
            (actual - expected).norm() <= 3e-12 * scale,
            "actual={actual:?}, expected={expected:?}"
        );
    }

    #[test]
    fn physical_nodes_keep_their_units_in_hb_trials_and_both_operators() {
        let g = [(0, 0, 1.0), (1, 1, 1.0), (2, 2, 1.0)];
        let mut solver = HbSolver::new(HbConfig::new(1e6).with_harmonics(2), 3);
        solver.g_matrix = g.to_vec();
        solver.non_electrical_nodes = vec![1, 2];
        solver.source_spectra[0][0].re = 0.01;
        solver.source_spectra[1][0].re = 1200.0;
        solver.source_spectra[2][0].re = 7.0;
        let mut state = HbSolverState::new(3, 2);
        let delta = HbNewtonStep {
            node_voltages: solver.source_spectra.clone(),
            branch_currents: Vec::new(),
        };
        solver
            .compute_full_residual_with_gmin(&mut state, 0.0, 1.0)
            .unwrap();
        solver
            .apply_line_search_with_gmin(
                &mut state,
                &delta,
                HbLineSearchLimits {
                    gmin: 0.0,
                    source_scale: 1.0,
                    reltol: 1e-9,
                    current_abstol: 1e-14,
                },
                &NoAbort,
            )
            .unwrap();
        assert_eq!(
            state.x.iter().map(|s| s[0].re).collect::<Vec<_>>(),
            [0.01, 1200.0, 7.0]
        );
        solver
            .compute_full_residual_with_gmin(&mut state, 0.2, 1.0)
            .unwrap();
        assert_eq!(
            state.residual.iter().map(|r| r[0].re).collect::<Vec<_>>(),
            [-0.002, 0.0, 0.0]
        );
        let jac = solver.build_full_jacobian_with_gmin(&state, 0.2).unwrap();
        assert_eq!(
            [jac[0][0].re, jac[3][3].re, jac[6][6].re],
            [-1.2, -1.0, -1.0]
        );
        let operator = ExactHbOperator {
            num_nodes: 3,
            non_electrical_nodes: &[1, 2],
            gmin: 0.2,
            ..fixture(&g, &[], &[], &[])
        };
        operator.validate().unwrap();
        let actual = operator.apply(&[Complex64::new(1.0, 0.0); 15]);
        for (i, value) in actual.iter().enumerate() {
            assert_eq!(*value, Complex64::new(if i < 5 { -1.2 } else { -1.0 }, 0.0));
        }
    }

    #[test]
    fn exact_real_split_operator_matches_toeplitz_plus_hankel_definition() {
        let g = vec![(0, 0, 7.0), (0, 1, -0.8), (1, 0, -0.3), (1, 1, 6.0)];
        let c = vec![(0, 0, 2e-12), (1, 1, 1e-12)];
        let g_spectra = vec![
            (
                0,
                0,
                vec![
                    Complex64::new(0.5, 0.0),
                    Complex64::new(0.04, -0.02),
                    Complex64::new(-0.01, 0.006),
                    Complex64::new(0.004, -0.002),
                    Complex64::new(0.001, 0.0005),
                ],
            ),
            (
                1,
                0,
                vec![
                    Complex64::new(-0.1, 0.0),
                    Complex64::new(0.02, 0.01),
                    Complex64::new(0.005, -0.003),
                    Complex64::new(0.001, 0.002),
                    Complex64::new(-0.0005, 0.0),
                ],
            ),
        ];
        let c_spectra = vec![(
            1,
            1,
            vec![
                Complex64::new(1e-12, 0.0),
                Complex64::new(0.1e-12, 0.04e-12),
                Complex64::new(0.03e-12, -0.01e-12),
                Complex64::new(0.01e-12, 0.0),
                Complex64::new(0.002e-12, 0.001e-12),
            ],
        )];
        let operator = fixture(&g, &c, &g_spectra, &c_spectra);
        let input = (0..10)
            .map(|index| Complex64::new(index as Value * 0.11 - 0.35, 0.0))
            .collect::<Vec<_>>();
        let actual = operator.apply(&input);

        let n = operator.num_nodes;
        let h = operator.num_components;
        let mut x = vec![Complex64::new(0.0, 0.0); n * h];
        for node in 0..n {
            x[node * h] = Complex64::new(input[node * 5].re, 0.0);
            for k in 1..h {
                x[node * h + k] =
                    Complex64::new(input[node * 5 + 2 * k - 1].re, input[node * 5 + 2 * k].re);
            }
        }
        let mut toeplitz = vec![vec![Complex64::new(0.0, 0.0); n * h]; n * h];
        let mut hankel = vec![vec![Complex64::new(0.0, 0.0); n * h]; n * h];
        for k in 0..h {
            let jw = Complex64::new(0.0, k as Value * operator.omega0);
            for &(i, j, value) in &g {
                toeplitz[i * h + k][j * h + k] -= value;
            }
            for &(i, j, value) in &c {
                toeplitz[i * h + k][j * h + k] -= jw * value;
            }
            for node in 0..n {
                toeplitz[node * h + k][node * h + k] -= operator.gmin;
            }
        }
        for &(i, j, ref spectrum) in &g_spectra {
            for k in 0..h {
                for l in 0..h {
                    let d = k as isize - l as isize;
                    let coefficient = spectrum[d.unsigned_abs()];
                    toeplitz[i * h + k][j * h + l] -= if d >= 0 {
                        coefficient
                    } else {
                        coefficient.conj()
                    };
                }
                for m in 1..h {
                    hankel[i * h + k][j * h + m] -= spectrum[k + m];
                }
            }
        }
        for &(i, j, ref spectrum) in &c_spectra {
            for k in 0..h {
                let jw = Complex64::new(0.0, k as Value * operator.omega0);
                for l in 0..h {
                    let d = k as isize - l as isize;
                    let coefficient = spectrum[d.unsigned_abs()];
                    toeplitz[i * h + k][j * h + l] -= jw
                        * if d >= 0 {
                            coefficient
                        } else {
                            coefficient.conj()
                        };
                }
                for m in 1..h {
                    hankel[i * h + k][j * h + m] -= jw * spectrum[k + m];
                }
            }
        }
        let mut expected_complex = vec![Complex64::new(0.0, 0.0); n * h];
        for row in 0..n * h {
            for col in 0..n * h {
                expected_complex[row] +=
                    toeplitz[row][col] * x[col] + hankel[row][col] * x[col].conj();
            }
        }
        for node in 0..n {
            assert_close(
                actual[node * 5],
                Complex64::new(expected_complex[node * h].re, 0.0),
            );
            for k in 1..h {
                assert_close(
                    actual[node * 5 + 2 * k - 1],
                    Complex64::new(expected_complex[node * h + k].re, 0.0),
                );
                assert_close(
                    actual[node * 5 + 2 * k],
                    Complex64::new(expected_complex[node * h + k].im, 0.0),
                );
            }
        }
    }

    #[test]
    fn exact_matrix_free_gmres_matches_direct_real_lu() {
        let g = vec![(0, 0, 9.0), (0, 1, -0.5), (1, 0, -0.25), (1, 1, 8.0)];
        let g_spectra = vec![(
            0,
            0,
            vec![
                Complex64::new(0.4, 0.0),
                Complex64::new(0.008, -0.003),
                Complex64::new(0.002, 0.001),
                Complex64::new(0.0005, 0.0),
                Complex64::new(0.0001, 0.0),
            ],
        )];
        let operator = fixture(&g, &[], &g_spectra, &[]);
        let preconditioner = ExactHbPreconditioner::build(&operator);
        let rhs = (0..10)
            .map(|index| Complex64::new(0.2 - index as Value * 0.017, 0.0))
            .collect::<Vec<_>>();
        let outcome = super::super::krylov::gmres(
            &|input| operator.apply(input),
            &preconditioner,
            &rhs,
            10,
            6,
        );
        assert!(outcome.converged, "relative={}", outcome.relative_residual);

        let size = rhs.len();
        let mut dense = vec![Complex64::new(0.0, 0.0); size * size];
        let mut basis = vec![Complex64::new(0.0, 0.0); size];
        for column in 0..size {
            basis[column] = Complex64::new(1.0, 0.0);
            let image = operator.apply(&basis);
            for row in 0..size {
                dense[row * size + column] = image[row];
            }
            basis[column] = Complex64::new(0.0, 0.0);
        }
        let factors = super::super::krylov::LuFactors::factor(dense, size);
        let mut direct = rhs.clone();
        factors.solve_in_place(&mut direct);
        for (actual, expected) in outcome.solution.into_iter().zip(direct) {
            assert_close(actual, expected);
        }
    }

    #[test]
    fn branch_aware_operator_matches_explicit_mna_orientation_and_dense_stream() {
        let g = vec![(0, 0, 3.0), (1, 1, 4.0)];
        let branches = vec![
            ExactMnaBranch::VoltageSource {
                branch_ordinal: 1,
                node_pos: 1,
                node_neg: 0,
                source_index: 0,
                source: None,
            },
            ExactMnaBranch::Inductor {
                branch_ordinal: 2,
                node_pos: 2,
                node_neg: 1,
                inductance: 2.5e-6,
            },
        ];
        let base = fixture(&g, &[], &[], &[]);
        let operator = ExactHbOperator {
            mna_branches: &branches,
            ..fixture(&g, &[], &[], &[])
        };
        operator.validate().expect("branch-aware operator is valid");

        let size = operator.entity_count() * operator.real_width;
        let input = (0..size)
            .map(|index| Complex64::new(0.03 * index as Value - 0.2, 0.0))
            .collect::<Vec<_>>();
        let actual = operator.apply(&input);

        // Start from the independently checked nodal operator, then apply
        // the canonical branch equations explicitly in complex form.
        let mut expected = vec![Complex64::new(0.0, 0.0); size];
        expected[..2 * operator.real_width]
            .copy_from_slice(&base.apply(&input[..2 * operator.real_width]));
        let coefficient = |entity: usize, harmonic: usize| {
            let re = input[operator.re_idx(entity, harmonic)].re;
            let im = if harmonic == 0 {
                0.0
            } else {
                input[operator.im_idx(entity, harmonic)].re
            };
            Complex64::new(re, im)
        };
        let mut add = |entity: usize, harmonic: usize, value: Complex64| {
            expected[operator.re_idx(entity, harmonic)] += value.re;
            if harmonic > 0 {
                expected[operator.im_idx(entity, harmonic)] += value.im;
            }
        };
        for harmonic in 0..operator.num_components {
            let v0 = coefficient(0, harmonic);
            let v1 = coefficient(1, harmonic);
            let source_current = coefficient(2, harmonic);
            let inductor_current = coefficient(3, harmonic);
            add(0, harmonic, -source_current + inductor_current);
            add(1, harmonic, -inductor_current);
            add(2, harmonic, -v0);
            add(
                3,
                harmonic,
                v0 - v1
                    + Complex64::new(0.0, harmonic as Value * operator.omega0 * 2.5e-6)
                        * inductor_current,
            );
        }
        for (&value, &reference) in actual.iter().zip(&expected) {
            assert_close(value, reference);
        }

        let mut streamed_dense = vec![0.0; size * size];
        operator.visit_entries(|row, column, value| {
            streamed_dense[row * size + column] += value;
        });
        for row in 0..size {
            let value = (0..size)
                .map(|column| streamed_dense[row * size + column] * input[column])
                .sum();
            assert_close(actual[row], value);
        }
        assert_eq!(actual[operator.im_idx(3, 1)].im, 0.0);
    }

    #[test]
    fn matrix_free_operator_applies_mutual_inductance_to_cross_branch_currents() {
        let branches = vec![
            ExactMnaBranch::Inductor {
                branch_ordinal: 1,
                node_pos: 1,
                node_neg: 0,
                inductance: 100.0e-6,
            },
            ExactMnaBranch::Inductor {
                branch_ordinal: 2,
                node_pos: 2,
                node_neg: 0,
                inductance: 25.0e-6,
            },
        ];
        let mutual = 40.0e-6;
        let mutual_entries = [(2, 3, mutual), (3, 2, mutual)];
        let uncoupled = ExactHbOperator {
            mna_branches: &branches,
            ..fixture(&[], &[], &[], &[])
        };
        let coupled = ExactHbOperator {
            mna_branches: &branches,
            mna_inductance_entries: &mutual_entries,
            ..fixture(&[], &[], &[], &[])
        };
        coupled.validate().expect("mutual operator is valid");
        let size = coupled.entity_count() * coupled.real_width;
        let input = (0..size)
            .map(|index| Complex64::new(0.02 * index as Value - 0.1, 0.0))
            .collect::<Vec<_>>();
        let actual = coupled.apply(&input);
        let baseline = uncoupled.apply(&input);
        let coefficient = |entity: usize, harmonic: usize| {
            Complex64::new(
                input[coupled.re_idx(entity, harmonic)].re,
                if harmonic == 0 {
                    0.0
                } else {
                    input[coupled.im_idx(entity, harmonic)].re
                },
            )
        };
        for harmonic in 0..coupled.num_components {
            let jw_m = Complex64::new(0.0, harmonic as Value * coupled.omega0 * mutual);
            for (row_entity, column_entity) in [(2, 3), (3, 2)] {
                let expected = jw_m * coefficient(column_entity, harmonic);
                assert_close(
                    actual[coupled.re_idx(row_entity, harmonic)]
                        - baseline[coupled.re_idx(row_entity, harmonic)],
                    Complex64::new(expected.re, 0.0),
                );
                if harmonic > 0 {
                    assert_close(
                        actual[coupled.im_idx(row_entity, harmonic)]
                            - baseline[coupled.im_idx(row_entity, harmonic)],
                        Complex64::new(expected.im, 0.0),
                    );
                }
            }
        }
    }

    #[test]
    fn matrix_free_operator_applies_exact_delay_line_branch_rows() {
        let branches = vec![
            ExactMnaBranch::ConstitutivePort {
                branch_ordinal: 1,
                node_pos: 1,
                node_neg: 0,
            },
            ExactMnaBranch::ConstitutivePort {
                branch_ordinal: 2,
                node_pos: 2,
                node_neg: 0,
            },
        ];
        let delay = 137.0e-9;
        let impedance = 50.0;
        let network = ExactPeriodicNetwork::ScalarWave {
            name: "T1".to_string(),
            node1_pos: 1,
            node1_neg: 0,
            node2_pos: 2,
            node2_neg: 0,
            branch1: 2,
            branch2: 3,
            impedance,
            delay,
            attenuation: 1.0,
        };
        let networks = [network];
        let operator = ExactHbOperator {
            gmin: 0.0,
            mna_branches: &branches,
            periodic_networks: &networks,
            ..fixture(&[], &[], &[], &[])
        };
        operator.validate().expect("delay-line operator is valid");
        let size = operator.entity_count() * operator.real_width;
        let input = (0..size)
            .map(|index| Complex64::new(0.07 * index as Value - 0.4, 0.0))
            .collect::<Vec<_>>();
        let actual = operator.apply(&input);
        let coefficient = |entity: usize, harmonic: usize| {
            Complex64::new(
                input[operator.re_idx(entity, harmonic)].re,
                if harmonic == 0 {
                    0.0
                } else {
                    input[operator.im_idx(entity, harmonic)].re
                },
            )
        };
        let output = |entity: usize, harmonic: usize| {
            Complex64::new(
                actual[operator.re_idx(entity, harmonic)].re,
                if harmonic == 0 {
                    0.0
                } else {
                    actual[operator.im_idx(entity, harmonic)].re
                },
            )
        };
        for harmonic in 0..operator.num_components {
            let q = Complex64::from_polar(1.0, -(harmonic as Value) * operator.omega0 * delay);
            let v1 = coefficient(0, harmonic);
            let v2 = coefficient(1, harmonic);
            let i1 = coefficient(2, harmonic);
            let i2 = coefficient(3, harmonic);
            assert_close(output(0, harmonic), -i1);
            assert_close(output(1, harmonic), -i2);
            assert_close(
                output(2, harmonic),
                -v1 + q * v2 + impedance * i1 + q * impedance * i2,
            );
            assert_close(
                output(3, harmonic),
                -v2 + q * v1 + impedance * i2 + q * impedance * i1,
            );
        }
    }

    #[test]
    fn nonlinear_residual_and_dense_jacobian_include_mutual_inductance() {
        let fundamental = 1.0e6;
        let mut solver = HbSolver::new(HbConfig::new(fundamental).with_harmonics(2), 2);
        solver
            .try_add_periodic_inductor_branch(1, 0, 100.0e-6, 1, "L1")
            .expect("first winding registers");
        solver
            .try_add_periodic_inductor_branch(2, 0, 25.0e-6, 2, "L2")
            .expect("second winding registers");
        let mutual = 40.0e-6;
        solver
            .try_add_exact_mna_inductance_entry(2, 3, mutual, "K1")
            .expect("forward mutual entry registers");
        solver
            .try_add_exact_mna_inductance_entry(3, 2, mutual, "K1")
            .expect("reverse mutual entry registers");
        let mut state = HbSolverState::new(2, 2);
        state
            .try_prepare_mna_branches(2, 2)
            .expect("branch spectra allocate");
        state.mna_branch_currents[0][2] = Complex64::new(0.3, -0.2);
        state.mna_branch_currents[1][2] = Complex64::new(-0.1, 0.4);
        solver
            .add_exact_mna_residual(&mut state, 1.0)
            .expect("exact residual evaluates");
        let jw = Complex64::new(0.0, 2.0 * 2.0 * PI * fundamental);
        assert_close(
            state.mna_branch_residual[0][2],
            jw * (100.0e-6 * state.mna_branch_currents[0][2]
                + mutual * state.mna_branch_currents[1][2]),
        );
        assert_close(
            state.mna_branch_residual[1][2],
            jw * (mutual * state.mna_branch_currents[0][2]
                + 25.0e-6 * state.mna_branch_currents[1][2]),
        );

        let jacobian = solver
            .build_full_jacobian(&state)
            .expect("dense exact Jacobian evaluates");
        let h = 3;
        assert_close(jacobian[(2 * h) + 2][(3 * h) + 2], jw * mutual);
        assert_close(jacobian[(3 * h) + 2][(2 * h) + 2], jw * mutual);
    }

    #[test]
    fn nonlinear_residual_and_dense_jacobian_include_exact_delay_line() {
        let fundamental = 1.0e6;
        let delay = 137.0e-9;
        let impedance = 50.0;
        let mut solver = HbSolver::new(HbConfig::new(fundamental).with_harmonics(2), 2);
        solver
            .try_add_periodic_constitutive_port_branch(1, 0, 1, "T1#port1")
            .expect("first line port registers");
        solver
            .try_add_periodic_constitutive_port_branch(2, 0, 2, "T1#port2")
            .expect("second line port registers");
        solver
            .try_add_exact_periodic_network(ExactPeriodicNetwork::ScalarWave {
                name: "T1".to_string(),
                node1_pos: 1,
                node1_neg: 0,
                node2_pos: 2,
                node2_neg: 0,
                branch1: 2,
                branch2: 3,
                impedance,
                delay,
                attenuation: 1.0,
            })
            .expect("delay-line equations register");
        let mut state = HbSolverState::new(2, 2);
        state
            .try_prepare_mna_branches(2, 2)
            .expect("port-current spectra allocate");
        state.x[0][2] = Complex64::new(0.3, -0.2);
        state.x[1][2] = Complex64::new(-0.1, 0.4);
        state.mna_branch_currents[0][2] = Complex64::new(0.02, 0.01);
        state.mna_branch_currents[1][2] = Complex64::new(-0.03, 0.04);
        solver
            .add_exact_mna_residual(&mut state, 1.0)
            .expect("exact delay-line residual evaluates");

        let q = Complex64::from_polar(1.0, -2.0 * 2.0 * PI * fundamental * delay);
        let expected_row1 = -state.x[0][2]
            + q * state.x[1][2]
            + impedance * state.mna_branch_currents[0][2]
            + q * impedance * state.mna_branch_currents[1][2];
        assert_close(state.mna_branch_residual[0][2], expected_row1);
        assert_close(state.residual[0][2], -state.mna_branch_currents[0][2]);

        let jacobian = solver
            .build_full_jacobian(&state)
            .expect("dense exact delay-line Jacobian evaluates");
        let h = 3;
        let row = 2 * h + 2;
        assert_close(jacobian[row][2], Complex64::new(-1.0, 0.0));
        assert_close(jacobian[row][h + 2], q);
        assert_close(jacobian[row][2 * h + 2], Complex64::new(impedance, 0.0));
        assert_close(jacobian[row][3 * h + 2], q * impedance);
    }

    #[test]
    fn branch_aware_matrix_free_gmres_matches_direct_real_lu() {
        let g = vec![(0, 0, 5.0), (1, 1, 7.0)];
        let branches = vec![ExactMnaBranch::VoltageSource {
            branch_ordinal: 1,
            node_pos: 1,
            node_neg: 0,
            source_index: 0,
            source: None,
        }];
        let operator = ExactHbOperator {
            mna_branches: &branches,
            ..fixture(&g, &[], &[], &[])
        };
        let preconditioner = ExactHbPreconditioner::build(&operator);
        let size = operator.entity_count() * operator.real_width;
        let rhs = (0..size)
            .map(|index| Complex64::new(0.1 - index as Value * 0.006, 0.0))
            .collect::<Vec<_>>();
        let outcome = super::super::krylov::gmres(
            &|input| operator.apply(input),
            &preconditioner,
            &rhs,
            size,
            4,
        );
        assert!(outcome.converged, "relative={}", outcome.relative_residual);
        rspice_matrix::certify_complex_transpose_solution_by_entry_visitor(
            size,
            size,
            &outcome.solution,
            &rhs,
            |visitor| {
                operator.visit_entries(|row, column, value| {
                    visitor(column, row, Complex64::new(value, 0.0));
                });
            },
        )
        .expect("branch-aware Krylov candidate is componentwise certified");

        let mut dense = vec![Complex64::new(0.0, 0.0); size * size];
        operator.visit_entries(|row, column, value| {
            dense[row * size + column] += value;
        });
        let factors = super::super::krylov::LuFactors::factor(dense, size);
        let mut direct = rhs.clone();
        factors.solve_in_place(&mut direct);
        for (value, reference) in outcome.solution.iter().zip(&direct) {
            assert_close(*value, *reference);
        }
    }

    #[test]
    fn homogeneous_one_entry_projection_is_exact_and_coupling_limited() {
        let branches = vec![
            ExactMnaBranch::VoltageSource {
                branch_ordinal: 1,
                node_pos: 1,
                node_neg: 0,
                source_index: 0,
                source: None,
            },
            ExactMnaBranch::VoltageSource {
                branch_ordinal: 2,
                node_pos: 0,
                node_neg: 2,
                source_index: 1,
                source: None,
            },
            ExactMnaBranch::VoltageSource {
                branch_ordinal: 3,
                node_pos: 1,
                node_neg: 2,
                source_index: 2,
                source: None,
            },
            ExactMnaBranch::Inductor {
                branch_ordinal: 4,
                node_pos: 2,
                node_neg: 0,
                inductance: 1.0e-6,
            },
        ];
        let operator = ExactHbOperator {
            mna_branches: &branches,
            ..fixture(&[], &[], &[], &[])
        };
        operator.validate().expect("projection fixture is valid");
        let size = operator.entity_count() * operator.real_width;
        let mut solution = (0..size)
            .map(|index| Complex64::new(index as Value + 1.0, -(index as Value) - 0.5))
            .collect::<Vec<_>>();
        let original = solution.clone();
        let mut rhs = vec![Complex64::new(7.0, 0.0); size];

        let positive_grounded_branch = operator.num_nodes;
        rhs[operator.re_idx(positive_grounded_branch, 0)] = Complex64::new(-0.0, -0.0);
        rhs[operator.im_idx(positive_grounded_branch, 1)] = Complex64::new(0.0, 0.0);
        let negative_grounded_branch = operator.num_nodes + 1;
        rhs[operator.re_idx(negative_grounded_branch, 1)] = Complex64::new(0.0, 0.0);
        for branch_entity in [operator.num_nodes + 2, operator.num_nodes + 3] {
            for harmonic in 0..operator.num_components {
                rhs[operator.re_idx(branch_entity, harmonic)] = Complex64::new(0.0, 0.0);
                if harmonic > 0 {
                    rhs[operator.im_idx(branch_entity, harmonic)] = Complex64::new(0.0, 0.0);
                }
            }
        }

        operator.project_homogeneous_one_entry_rows(
            &operator.one_entry_rows(),
            &mut solution,
            &rhs,
        );

        // The grounded sources' homogeneous rows, and the grounded inductor's
        // DC row V2 = 0, each hold one coordinate.
        for index in [
            operator.re_idx(0, 0),
            operator.im_idx(0, 1),
            operator.re_idx(1, 1),
            operator.re_idx(1, 0),
        ] {
            assert_eq!(solution[index].re.to_bits(), 0);
            assert_eq!(solution[index].im.to_bits(), 0);
        }
        // A nonzero grounded-source row is not projected, even though the
        // same coordinate also appears in a homogeneous floating constraint.
        assert_eq!(
            solution[operator.re_idx(0, 1)],
            original[operator.re_idx(0, 1)]
        );
        // The inductor's harmonic rows couple its branch current, so they
        // leave the node voltage alone.
        assert_eq!(
            solution[operator.re_idx(1, 2)],
            original[operator.re_idx(1, 2)]
        );
        // A branch current appears only in node rows, which also carry GMIN,
        // so none sits alone in a row.
        assert_eq!(
            solution[operator.re_idx(positive_grounded_branch, 0)],
            original[operator.re_idx(positive_grounded_branch, 0)]
        );
    }

    #[test]
    fn candidate_report_certifies_and_renorms_after_singleton_projection() {
        let g = vec![(0, 0, 2.0), (1, 1, 4.0)];
        let branches = vec![ExactMnaBranch::VoltageSource {
            branch_ordinal: 1,
            node_pos: 1,
            node_neg: 0,
            source_index: 0,
            source: None,
        }];
        let operator = ExactHbOperator {
            gmin: 0.0,
            mna_branches: &branches,
            ..fixture(&g, &[], &[], &[])
        };
        let size = operator.entity_count() * operator.real_width;
        let mut exact = vec![Complex64::new(0.0, 0.0); size];
        for harmonic in 0..operator.num_components {
            exact[operator.re_idx(1, harmonic)] = Complex64::new(2.0 + harmonic as Value, 0.0);
            if harmonic > 0 {
                exact[operator.im_idx(1, harmonic)] = Complex64::new(-2.0 - harmonic as Value, 0.0);
            }
            let branch_entity = operator.num_nodes;
            exact[operator.re_idx(branch_entity, harmonic)] =
                Complex64::new(1.0 + harmonic as Value, 0.0);
            if harmonic > 0 {
                exact[operator.im_idx(branch_entity, harmonic)] =
                    Complex64::new(-1.0 - harmonic as Value, 0.0);
            }
        }
        let rhs = operator.apply(&exact);
        let mut candidate = exact;
        candidate[operator.re_idx(0, 1)] = Complex64::new(1.0e-30, -1.0e-30);

        let (report, relative_residual) = exact_hb_candidate_report(
            &operator,
            &operator.homogeneous_rows(),
            &mut candidate,
            &rhs,
        )
        .expect("canonical candidate has a finite full certificate");

        assert!(report.is_accepted());
        assert_eq!(relative_residual.to_bits(), 0);
        assert_eq!(candidate[operator.re_idx(0, 1)].re.to_bits(), 0);
        assert_eq!(candidate[operator.re_idx(0, 1)].im.to_bits(), 0);
    }

    #[test]
    fn candidate_report_zeroes_equations_that_reach_no_excited_equation() {
        // Nodes 0 and 2 form a network whose equations name only each other;
        // node 1's equation names node 0 (a transconductance), and node 3's
        // names node 1. With no drive on 0 and 2 their exact solution is
        // zero, and roundoff there is a componentwise error that no Krylov
        // refinement removes. Node 3 has no drive either, but its equation
        // reaches node 1's, so its value must stand.
        let g = vec![
            (0, 0, 1.0),
            (0, 2, -0.5),
            (2, 2, 1.0),
            (2, 0, -0.5),
            (1, 1, 2.0),
            (1, 0, 0.5),
            (3, 3, 1.0),
            (3, 1, -1.0),
        ];
        let operator = ExactHbOperator {
            gmin: 0.0,
            num_nodes: 4,
            ..fixture(&g, &[], &[], &[])
        };
        let size = operator.entity_count() * operator.real_width;
        let mut exact = vec![Complex64::new(0.0, 0.0); size];
        for harmonic in 0..operator.num_components {
            for node in [1, 3] {
                exact[operator.re_idx(node, harmonic)] =
                    Complex64::new(1.0 + harmonic as Value, 0.0);
                if harmonic > 0 {
                    exact[operator.im_idx(node, harmonic)] =
                        Complex64::new(-1.0 - harmonic as Value, 0.0);
                }
            }
        }
        let rhs = operator.apply(&exact);
        for harmonic in 0..operator.num_components {
            assert_eq!(rhs[operator.re_idx(3, harmonic)], Complex64::new(0.0, 0.0));
        }
        let mut candidate = exact.clone();
        for harmonic in 0..operator.num_components {
            candidate[operator.re_idx(0, harmonic)] = Complex64::new(1.0e-17, 0.0);
            candidate[operator.re_idx(2, harmonic)] = Complex64::new(3.0e-17, 0.0);
        }
        let homogeneous = operator.homogeneous_rows();
        let unprojected = exact_hb_certificate(&operator, &candidate, &rhs)
            .expect("finite certificate")
            .0;
        assert!(!unprojected.is_accepted());

        let (report, _) = exact_hb_candidate_report(&operator, &homogeneous, &mut candidate, &rhs)
            .expect("the projected candidate has a finite certificate");

        assert!(report.is_accepted());
        for (index, (value, expected)) in candidate.iter().zip(&exact).enumerate() {
            assert_eq!(
                (value.re.to_bits(), value.im.to_bits()),
                (expected.re.to_bits(), expected.im.to_bits()),
                "coordinate {index}"
            );
        }
    }

    #[test]
    fn candidate_report_certifies_a_node_whose_dc_row_is_a_lone_conductance() {
        // Node 2's harmonic-0 row is its conductance alone; a capacitor
        // couples it to node 1 only at the harmonics. With no DC drive there,
        // V2(0) is exactly zero, and GMRES roundoff in it is the row's whole
        // weight, far above the certificate's roundoff floor. No voltage
        // source touches the row, so a projection limited to grounded
        // sources leaves the solve uncertified.
        let g = vec![(0, 0, 2.0), (1, 1, 4.0)];
        let capacitance = 1.0e-9;
        let c = vec![
            (0, 0, capacitance),
            (0, 1, -capacitance),
            (1, 0, -capacitance),
            (1, 1, capacitance),
        ];
        let operator = ExactHbOperator {
            gmin: 0.0,
            ..fixture(&g, &c, &[], &[])
        };
        let size = operator.entity_count() * operator.real_width;
        let mut exact = vec![Complex64::new(0.0, 0.0); size];
        for harmonic in 0..operator.num_components {
            let k = harmonic as Value;
            exact[operator.re_idx(0, harmonic)] = Complex64::new(1.0 + k, 0.0);
            if harmonic > 0 {
                exact[operator.im_idx(0, harmonic)] = Complex64::new(-0.5 - k, 0.0);
                exact[operator.re_idx(1, harmonic)] = Complex64::new(0.25 * k, 0.0);
                exact[operator.im_idx(1, harmonic)] = Complex64::new(-0.125 * k, 0.0);
            }
        }
        let rhs = operator.apply(&exact);
        let dc_row = operator.re_idx(1, 0);
        assert_eq!(rhs[dc_row], Complex64::new(0.0, 0.0));
        let mut candidate = exact;
        candidate[dc_row] = Complex64::new(-8.3e-18, 0.0);

        let (unprojected, _) = exact_hb_certificate(&operator, &candidate, &rhs)
            .expect("the roundoff candidate has a finite full certificate");
        assert!(!unprojected.is_accepted());

        let (report, _) = exact_hb_candidate_report(
            &operator,
            &operator.homogeneous_rows(),
            &mut candidate,
            &rhs,
        )
        .expect("the projected candidate has a finite full certificate");
        assert!(
            report.is_accepted(),
            "componentwise error {:e}",
            report.componentwise_error()
        );
        assert_eq!(candidate[dc_row].re.to_bits(), 0);
        assert_eq!(candidate[dc_row].im.to_bits(), 0);
    }

    #[test]
    fn exact_matrix_free_step_returns_positive_zero_for_grounded_homogeneous_source() {
        let mut config = HbConfig::new(1.0e6).with_harmonics(1);
        config.use_krylov = true;
        let mut solver = HbSolver::new(config, 2);
        solver.add_conductance(0, 0, 3.0);
        solver.add_conductance(1, 1, 5.0);
        let source_index = solver
            .try_add_named_voltage_source_branch_harmonics(1, 0, 0.0, &[], "VZERO")
            .expect("zero source registers");
        solver
            .try_add_periodic_voltage_source_branch(1, 0, source_index, 1, "VZERO")
            .expect("exact branch registers");
        let mut state = HbSolverState::new(2, 1);
        state
            .try_prepare_mna_branches(1, 1)
            .expect("exact branch state is allocated");
        state.residual[0][0] = Complex64::new(1.0, 0.0);
        state.residual[0][1] = Complex64::new(2.0, -3.0);
        state.residual[1][0] = Complex64::new(-4.0, 0.0);
        state.residual[1][1] = Complex64::new(5.0, 6.0);

        let step = solver
            .solve_jacobian_system_exact(&state, 0.0, ExactRhs::Residual, &NoAbort)
            .expect("homogeneous grounded-source step is certified");

        for coordinate in [
            step.node_voltages[0][0].re,
            step.node_voltages[0][0].im,
            step.node_voltages[0][1].re,
            step.node_voltages[0][1].im,
        ] {
            assert_eq!(coordinate.to_bits(), 0);
        }
        assert!(
            step.branch_currents[0]
                .iter()
                .any(|value| value.norm() > 0.0)
        );
    }

    #[test]
    fn hb_newton_certifies_the_last_allowed_mna_update() {
        for use_krylov in [false, true] {
            let mut config = HbConfig::new(1e6).with_harmonics(1);
            config.use_krylov = use_krylov;
            let mut solver = HbSolver::new(config, 1);
            solver.add_conductance(0, 0, 2.0);
            let source = solver
                // An authored AC amplitude splits over the conjugate pair, so
                // the 4 mV first harmonic drives a 2 mV spectral coefficient.
                .try_add_named_voltage_source_branch_harmonics(1, 0, 1e-3, &[(1, 4e-3, 0.0)], "V1")
                .unwrap();
            solver
                .try_add_periodic_voltage_source_branch(1, 0, source, 1, "V1")
                .unwrap();
            let mut state = HbSolverState::new(1, 1);
            state.try_prepare_mna_branches(1, 1).unwrap();
            let limits = HbNewtonLimits {
                gmin: 0.0,
                max_iterations: 1,
                tol: 1e-9,
                abstol: 1e-15,
                source_scale: 1.0,
            };
            assert!(
                solver
                    .newton_inner_loop(&mut state, limits, &NoAbort)
                    .unwrap()
            );
            assert_eq!(state.total_iterations, 1);
            for (k, voltage) in [(0, 1e-3), (1, 2e-3)] {
                let node = state.x[0][k];
                assert!(
                    (node - Complex64::new(voltage, 0.0)).norm() < 1e-14,
                    "harmonic {k} node voltage {node} is not the forced {voltage}"
                );
                let current = state.mna_branch_currents[0][k];
                assert!(
                    (current + 2.0 * node).norm() < 1e-14,
                    "harmonic {k} branch current {current} does not carry the 2 S load"
                );
            }
            state.total_iterations = usize::MAX;
            let error = solver
                .newton_inner_loop(&mut state, limits, &NoAbort)
                .unwrap_err();
            assert!(error.to_string().contains("iteration counter"));
        }
    }

    #[test]
    fn source_continuation_restores_failed_node_and_branch_trials() {
        for budget in [1, 4] {
            let mut config = HbConfig::new(1e6).with_harmonics(1);
            config.max_iterations = budget;
            config.tolerance = 1e-12;
            config.abstol = 1e-18;
            let mut solver = HbSolver::new(config, 1);
            if budget == 1 {
                solver.add_diode(1, 0, 1e-3, 1.0);
            }
            solver.add_conductance(0, 0, 1.0);
            let source = solver
                .try_add_named_voltage_source_branch_harmonics(1, 0, 1e-3, &[], "V1")
                .unwrap();
            solver
                .try_add_periodic_voltage_source_branch(1, 0, source, 1, "V1")
                .unwrap();
            let mut state = HbSolverState::new(1, 1);
            state.try_prepare_mna_branches(1, 1).unwrap();
            let converged = solver.solve_source_stepping(&mut state, &NoAbort).unwrap();
            if budget == 1 {
                // The curved diode KCL needs more than one correction at
                // every nonzero trial. Keep only the certified zero seed.
                assert!(!converged);
                assert!(state.total_iterations > 1 && state.total_iterations <= 20);
                assert_eq!(state.x[0][0], Complex64::ZERO);
                assert_eq!(state.mna_branch_currents[0][0], Complex64::ZERO);
            } else {
                assert!(converged);
                assert!((state.x[0][0].re - 1e-3).abs() < 1e-14);
                assert!((state.mna_branch_currents[0][0].re + 1e-3).abs() < 1e-14);
                assert!(state.rows_converged_with_branch_tolerances(
                    solver.config.tolerance,
                    solver.config.abstol,
                    solver.voltage_abstol
                ));
            }
        }
    }

    #[test]
    fn failed_hb_continuation_counts_single_iteration_trials_and_clears_convergence() {
        let mut config = HbConfig::new(1e6).with_harmonics(1);
        config.max_iterations = 1;
        let mut solver = HbSolver::new(config, 1);
        // This diode has no avalanche branch. A reverse current greater than
        // its saturation current has no physical equilibrium, even though its
        // nonlinear registry and matrix structure are valid.
        solver.add_diode(1, 0, 1e-12, 1.0);
        solver.add_dc_source(0, -1e3);
        let mut state = HbSolverState::new(1, 1);
        state.total_iterations = 11; // earlier retained solve work is not this attempt
        state.converged = true;
        let error = solver
            .solve_newton_with_abort_seed_policy(&mut state, &NoAbort, HbDcSeedPolicy::Disabled)
            .unwrap_err();
        let HbError::ConvergenceFailed { iterations, .. } = error else {
            panic!("expected exhausted convergence strategies, got {error}");
        };
        assert!(!state.converged);
        assert_eq!(iterations, state.total_iterations - 11);
        assert!(
            iterations > 6 && iterations <= 31,
            "unbounded or skipped trials: {iterations}"
        );
    }

    #[test]
    fn uncertified_krylov_step_allows_gmin_retry_without_applying_the_candidate() {
        // Above the automatic Krylov threshold, no dense fallback can hide the
        // inconsistent zero-conductance equation. A GMIN trial is solvable.
        let nodes = super::super::krylov::KRYLOV_AUTO_THRESHOLD.div_ceil(3);
        let mut solver = HbSolver::new(HbConfig::new(1e6).with_harmonics(1), nodes);
        solver.add_dc_source(0, 1e-6);
        let mut state = HbSolverState::new(nodes, 1);
        let limits = HbNewtonLimits {
            gmin: 0.0,
            max_iterations: 2,
            tol: 1e-6,
            abstol: 1e-12,
            source_scale: 1.0,
        };
        assert!(
            !solver
                .newton_inner_loop(&mut state, limits, &NoAbort)
                .expect("an uncertified correction must allow continuation")
        );
        assert_eq!(state.total_iterations, 1);
        assert!(state.x.iter().flatten().all(|&v| v == Complex64::ZERO));

        assert!(
            solver
                .newton_inner_loop(
                    &mut state,
                    HbNewtonLimits {
                        gmin: 1e-3,
                        ..limits
                    },
                    &NoAbort
                )
                .expect("a regularized trial solves without accepting the rejected candidate")
        );
        assert!((state.x[0][0].re - 1e-3).abs() < 1e-14);
        assert!(state.rows_converged_with_branch_tolerances(
            limits.tol,
            limits.abstol,
            solver.voltage_abstol
        ));
    }

    #[test]
    fn a_seed_inside_the_row_test_still_takes_one_newton_correction() {
        // 1 uA into the 1 mS GMIN conductance settles at exactly 1 mV. The
        // seed sits 10 ppm high, well inside the 1e-3 row test, and the one
        // correction Xyce's NOX requires lands on the solution.
        let mut solver = HbSolver::new(HbConfig::new(1e6).with_harmonics(1), 1);
        solver.add_dc_source(0, 1e-6);
        let mut state = HbSolverState::new(1, 1);
        state.x[0][0] = Complex64::new(1e-3 * (1.0 + 1e-5), 0.0);
        let limits = HbNewtonLimits {
            gmin: 1e-3,
            max_iterations: 4,
            tol: 1e-3,
            abstol: 1e-12,
            source_scale: 1.0,
        };
        assert!(
            solver
                .newton_inner_loop(&mut state, limits, &NoAbort)
                .expect("a near-converged seed solves")
        );
        assert_eq!(state.total_iterations, 1);
        assert!(
            (state.x[0][0].re - 1e-3).abs() <= 1e-17,
            "the seed was accepted without a correction: {:e}",
            state.x[0][0].re
        );
    }

    #[test]
    fn a_seed_inside_the_row_test_converges_when_its_correction_is_uncertified() {
        // The zero-conductance system above the Krylov threshold certifies no
        // correction. A 1 fA residual sits inside the 1 pA row test, so the
        // seed is the answer to the solve's resolution and converges in its
        // one iteration. With 1 uA outside the row test, the same solve still
        // fails (uncertified_krylov_step_allows_gmin_retry_...).
        let nodes = super::super::krylov::KRYLOV_AUTO_THRESHOLD.div_ceil(3);
        let mut solver = HbSolver::new(HbConfig::new(1e6).with_harmonics(1), nodes);
        solver.add_dc_source(0, 1e-15);
        let mut state = HbSolverState::new(nodes, 1);
        let limits = HbNewtonLimits {
            gmin: 0.0,
            max_iterations: 2,
            tol: 1e-6,
            abstol: 1e-12,
            source_scale: 1.0,
        };
        assert!(
            solver
                .newton_inner_loop(&mut state, limits, &NoAbort)
                .expect("a seed inside the row test needs no certified correction")
        );
        assert_eq!(state.total_iterations, 1);
        assert!(state.x.iter().flatten().all(|&v| v == Complex64::ZERO));
    }

    #[test]
    fn a_minimal_grid_newton_step_linearizes_the_collocation_residual() {
        // A diode swinging through conduction on Xyce's minimal 2N+1 grid:
        // the sampled conductance couples harmonic pairs through every grid
        // coefficient, including those aliased past harmonic N.
        let harmonics = 4;
        for use_krylov in [false, true] {
            let mut config = HbConfig::new(1e6)
                .with_harmonics(harmonics)
                .with_collocation_points(2 * harmonics + 1);
            config.use_krylov = use_krylov;
            let mut solver = HbSolver::new(config, 2);
            solver.add_resistor(0, 1, 1e3);
            solver.add_diode(1, 2, 1e-14, 1.0);
            let source = solver
                .try_add_named_voltage_source_branch_harmonics(1, 0, 0.65, &[(1, 0.2, 0.0)], "V1")
                .unwrap();
            solver
                .try_add_periodic_voltage_source_branch(1, 0, source, 1, "V1")
                .unwrap();
            let mut state = HbSolverState::new(2, harmonics);
            state.try_prepare_mna_branches(1, harmonics).unwrap();
            state.x[0][0] = Complex64::new(0.65, 0.0);
            state.x[0][1] = Complex64::new(0.1, 0.0);
            state.x[1][0] = Complex64::new(0.6, 0.0);
            state.x[1][1] = Complex64::new(0.04, -0.02);
            state.x[1][2] = Complex64::new(0.0, 0.01);
            let residual = |solver: &mut HbSolver, state: &mut HbSolverState| {
                solver
                    .compute_full_residual_with_gmin(state, 0.0, 1.0)
                    .unwrap();
                state
                    .residual
                    .iter()
                    .chain(&state.mna_branch_residual)
                    .flatten()
                    .copied()
                    .collect::<Vec<_>>()
            };
            let norm = |values: &[Complex64]| {
                values
                    .iter()
                    .map(|value| value.norm_sqr())
                    .sum::<Value>()
                    .sqrt()
            };
            let initial = residual(&mut solver, &mut state);
            let step = solver
                .newton_correction(&state, 0.0, &NoAbort)
                .unwrap()
                .unwrap();
            let (nodes, branches) = (state.x.clone(), state.mna_branch_currents.clone());
            let alpha = 1e-4;
            solver.set_newton_trial(&mut state, &nodes, &branches, None, &step, alpha);
            let trial = residual(&mut solver, &mut state);
            // Along an exact Newton direction R(x + a dx) = (1 - a) R(x) + O(a^2).
            let defect = trial
                .iter()
                .zip(&initial)
                .map(|(trial, initial)| trial - (1.0 - alpha) * initial)
                .collect::<Vec<_>>();
            let mismatch = norm(&defect) / (alpha * norm(&initial));
            assert!(
                mismatch < 1e-3,
                "krylov {use_krylov}: the Newton step misses {mismatch:e} of the residual's linear change"
            );
        }
    }

    #[test]
    fn collocation_couplings_reproduce_the_streamed_operator() {
        let g = [(0, 0, 1e-3), (0, 1, -1e-3), (1, 0, -1e-3), (1, 1, 2e-3)];
        let c = [(1, 1, 1e-12)];
        let coefficient = |seed: Value, k: usize| {
            let im = if k == 0 {
                0.0
            } else {
                (seed * k as Value).cos()
            };
            Complex64::new((seed + k as Value).sin(), im)
        };
        // A branch entity carries couplings too, as a device's auxiliary
        // state does.
        let branches = [ExactMnaBranch::VoltageSource {
            branch_ordinal: 1,
            node_pos: 1,
            node_neg: 0,
            source_index: 0,
            source: None,
        }];
        // Two harmonics couple through grid coefficients up to index four:
        // a minimal grid aliases them, a short one truncates them, and an
        // oversampled one resolves them.
        for grid in [5, 7, 9, 16] {
            let kept = ((grid - 1) / 2).min(4) + 1;
            let spectrum = |seed: Value, scale: Value| {
                (0..kept)
                    .map(|k| scale * coefficient(seed, k))
                    .collect::<Vec<_>>()
            };
            let mut g_spectra = vec![
                (0, 0, spectrum(0.3, 1e-3)),
                (1, 0, spectrum(1.1, 1e-3)),
                (1, 1, spectrum(2.0, 1e-3)),
                (2, 0, spectrum(1.7, 1e-3)),
            ];
            let mut c_spectra = vec![(1, 1, spectrum(0.7, 1e-12)), (0, 2, spectrum(2.4, 1e-12))];
            unfold_collocation_spectra(&mut g_spectra, grid, 4);
            unfold_collocation_spectra(&mut c_spectra, grid, 4);
            let operator = ExactHbOperator {
                mna_branches: &branches,
                ..fixture(&g, &c, &g_spectra, &c_spectra)
            };
            let couplings =
                CollocationCouplings::sample(&operator, HbFft::try_with_size(2, grid).unwrap());
            let input = (0..15)
                .map(|i| Complex64::new((i as Value * 0.37).sin(), (i as Value * 0.11).cos()))
                .collect::<Vec<_>>();
            for (actual, expected) in couplings
                .apply(&operator, &input)
                .into_iter()
                .zip(operator.apply(&input))
            {
                assert_close(actual, expected);
            }
        }
    }

    #[test]
    fn large_or_structurally_invalid_krylov_steps_never_select_dense_recovery() {
        use rspice_matrix::SolverError;

        assert!(exact_krylov_dense_recovery_allowed(
            super::super::krylov::KRYLOV_AUTO_THRESHOLD - 1,
            &SolverError::ConvergenceFailed(7),
        ));
        assert!(!exact_krylov_dense_recovery_allowed(
            super::super::krylov::KRYLOV_AUTO_THRESHOLD,
            &SolverError::InaccurateSolution(1.0e-8),
        ));
        assert!(!exact_krylov_dense_recovery_allowed(
            1,
            &SolverError::Overflow,
        ));
        assert!(!exact_krylov_dense_recovery_allowed(
            1,
            &SolverError::InvalidCircuit("malformed operator".to_string()),
        ));
        assert!(!exact_krylov_dense_recovery_allowed(
            1,
            &SolverError::OutOfMemory,
        ));
    }

    #[test]
    fn line_search_rejects_unrepresentable_dc_imaginary_state() {
        let mut solver = HbSolver::new(HbConfig::new(1.0e6).with_harmonics(1), 1);
        solver.add_conductance(0, 0, 1.0);
        solver.add_dc_source(0, 1.0);
        let mut state = HbSolverState::new(1, 1);
        state.x[0][0] = Complex64::new(1.0, 1.0);
        solver
            .compute_full_residual_with_gmin(&mut state, 0.0, 1.0)
            .expect("finite linear residual");
        assert!(state.residual_norm > 0.0);

        let delta = HbNewtonStep {
            node_voltages: vec![vec![Complex64::new(0.0, 0.0); 2]],
            branch_currents: Vec::new(),
        };
        let reltol = solver.config.tolerance;
        let abstol = solver.config.abstol;
        let error = solver
            .apply_line_search_with_gmin(
                &mut state,
                &delta,
                HbLineSearchLimits {
                    gmin: 0.0,
                    source_scale: 1.0,
                    reltol,
                    current_abstol: abstol,
                },
                &NoAbort,
            )
            .expect_err("non-real DC evidence must fail closed before line search");
        assert!(error.to_string().contains("imaginary DC"), "{error}");
    }

    /// The damping factor and its floor are the line search's own envelope.
    ///
    /// Both were literals — `1.0` and `0.01` — while `HbConfig::damping` and
    /// `min_damping` were hashed into every HB identity and read by no solver
    /// code at all, so a request for a conservative Newton step was answered
    /// with a full one. The two cases below are the whole contract: the
    /// accepted step is the factor that was asked for when the first trial
    /// satisfies Armijo, and when no trial does, the smallest scale the search
    /// reached is the configured floor.
    ///
    /// `reltol = 0` makes the residual certificate a pure `|residual| /
    /// abstol`, so the merit of a trial is a known monotone function of the
    /// step and the accepted scale is evidence rather than coincidence.
    #[test]
    fn the_hb_line_search_starts_at_the_damping_factor_and_stops_at_its_floor() {
        fn search(config: HbConfig, direction: Value) -> Value {
            let mut solver = HbSolver::new(config, 1);
            solver.add_conductance(0, 0, 1.0);
            solver.add_dc_source(0, 1.0);
            let mut state = HbSolverState::new(1, 1);
            solver
                .compute_full_residual_with_gmin(&mut state, 0.0, 1.0)
                .expect("finite linear residual");

            // DC only: the step stays inside the PN limiter's linear band, so
            // the trial state is exactly `alpha * direction`.
            let delta = HbNewtonStep {
                node_voltages: vec![vec![
                    Complex64::new(direction, 0.0),
                    Complex64::new(0.0, 0.0),
                ]],
                branch_currents: Vec::new(),
            };
            solver
                .apply_line_search_with_gmin(
                    &mut state,
                    &delta,
                    HbLineSearchLimits {
                        gmin: 0.0,
                        source_scale: 1.0,
                        reltol: 0.0,
                        current_abstol: 1.0,
                    },
                    &NoAbort,
                )
                .expect("the linear line search completes")
        }

        let mut config = HbConfig::new(1.0e6).with_harmonics(1).with_damping(0.25);
        config.min_damping = 0.125;

        // Towards the solution the first trial already decreases the residual
        // from 1 A to 0.75 A, which clears the Armijo test: the search never
        // backtracks, so what it took is what was configured.
        assert_eq!(search(config.clone(), 1.0), 0.25);

        // Away from it every trial raises the residual to `1 + alpha`, so no
        // scale is ever accepted and the halving walks 0.25, 0.125 and stops:
        // 0.0625 is below the floor. The best trial seen is the floor itself.
        assert_eq!(search(config, -1.0), 0.125);
    }
}

#[cfg(test)]
mod junction_limiting_tests {
    use crate::analysis::HbConfig;
    use crate::engine::Engine;
    use crate::{Netlist, SimulationConfig, SimulationError};

    fn newton_corrections(deck: &str, fundamental: f64, harmonics: usize) -> usize {
        let netlist = Netlist::parse(deck).unwrap();
        let result = Engine::new(SimulationConfig::default())
            .run_hb(
                &netlist,
                HbConfig::new(fundamental)
                    .with_harmonics(harmonics)
                    .with_collocation_points(2 * harmonics + 1),
            )
            .unwrap_or_else(|error| panic!("HB failed: {error}"))
            .result;
        assert!(result.converged);
        result.iterations
    }

    /// Each time sample limits its own junctions while the coordinates take
    /// the whole Newton step, as Xyce's HB does, so a transistor driven from
    /// its operating point (TAHB=2) into saturation and cut-off converges in
    /// tens of corrections. Damping the step instead crawled at 1/64 for
    /// about a hundred.
    #[test]
    fn hb_newton_limits_an_overdriven_amplifier_per_time_sample() {
        let corrections = newton_corrections(
            "Overdriven common-emitter stage\n\
             VCC vcc 0 10\nVIN in 0 SIN(0 1.2 1MEG)\nCIN in b 4.7u\n\
             R1 vcc b 47k\nR2 b 0 8.2k\nRC vcc c 2.2k\nRE e 0 330\n\
             COUT c out 4.7u\nRL out 0 100k\nQ1 c b e QN\n\
             .model QN NPN(IS=1e-14 BF=200 VAF=80 RB=10 RC=1 CJE=20p CJC=8p TF=0.4n TR=50n)\n\
             .options hbint tahb=2\n.end\n",
            1e6,
            40,
        );
        assert!(corrections <= 30, "{corrections} Newton corrections");
    }

    /// From the zero spectrum (TAHB=0) every junction opens at its device's
    /// first Newton load, as Xyce's operating-point start does, so a pulsed
    /// switch converges in tens of corrections. Opening at the cut-off zero
    /// bias took over eighty, and a node-voltage limiter crawling the 5 V
    /// supply up from zero about a hundred.
    #[test]
    fn hb_newton_opens_a_zero_spectrum_at_each_junction_s_first_load() {
        let corrections = newton_corrections(
            "Pulsed RTL inverter\n\
             VCC vcc 0 5\nVIN in 0 PULSE(0 5 2n 2n 2n 30n 100n)\n\
             RB in b 8.2k\nRC vcc c 1.2k\nQ1 c b 0 QS\n\
             .model QS NPN(BF=20 RB=100 TF=0.1n CJC=2p)\n\
             .options hbint tahb=0\n.end\n",
            1e7,
            50,
        );
        assert!(corrections <= 30, "{corrections} Newton corrections");
    }

    /// On an oversampled grid the junctions are not limited per time sample,
    /// so a Newton step can carry a sample's junction to a bias at which the
    /// BJT's exponentials overflow. That is a rejected trial the line search
    /// and continuation step around, as any sample a device cannot evaluate
    /// is. Reported as an invalid circuit, it ended this overdriven stage at
    /// 10 harmonics on 32 samples before continuation had begun; the stage
    /// must converge or report that continuation is exhausted.
    #[test]
    fn hb_continues_past_a_sample_the_bjt_cannot_evaluate_on_an_oversampled_grid() {
        let netlist = Netlist::parse(
            "Overdriven common-emitter stage\n\
             VCC vcc 0 10\nVIN in 0 SIN(0 1.2 1MEG)\nCIN in b 4.7u\n\
             R1 vcc b 47k\nR2 b 0 8.2k\nRC vcc c 2.2k\nRE e 0 330\n\
             COUT c out 4.7u\nRL out 0 100k\nQ1 c b e QN\n\
             .model QN NPN(IS=1e-14 BF=200 VAF=80 RB=10 RC=1 CJE=20p CJC=8p TF=0.4n TR=50n)\n\
             .end\n",
        )
        .unwrap();
        match Engine::new(SimulationConfig::default())
            .run_hb(&netlist, HbConfig::new(1e6).with_harmonics(10))
        {
            Ok(analysis) => assert!(analysis.result.converged),
            Err(error) => assert!(
                matches!(
                    error,
                    SimulationError::ConvergenceFailed(_)
                        | SimulationError::MixedConvergenceFailed { .. }
                ),
                "{error}"
            ),
        }
    }
}
