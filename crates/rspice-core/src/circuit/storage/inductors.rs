//! Struct-of-Arrays storage for inductors.
//!
//! [`Inductors`] owns the branch unknowns and companion-model state for
//! transient integration. Magnetic coupling between these entries lives in
//! [`circuit::magnetic`](crate::circuit), which restamps mutual terms each
//! timestep.

use super::*;

/// Which bias calculations enforce an authored winding current. A winding
/// whose IC holds through every operating point, the DC solves included,
/// says so itself ([`Inductors::hold_initial_condition`]): every winding
/// with an IC under Xyce, and a held state in every dialect.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum InductorIcMode {
    /// Ngspice reserves element ICs for startup that skips the bias solve.
    UicOnly,
    /// The native compatibility mode enforces ICs for transient bias only.
    #[default]
    TransientOperatingPoint,
}

/// The resistance QSPICE gives every inductor in a DC solve. RSpice gives it
/// only to a winding that closes a loop of fixed DC branch voltages, whose DC
/// system a short leaves singular.
pub(crate) const DC_LOOP_RESISTANCE: Value = 1e-12;

#[derive(Debug, Default, Clone)]
pub struct Inductors {
    pub names: Vec<String>,
    pub node_pos: Vec<NodeId>,
    pub node_neg: Vec<NodeId>,
    pub branch_indices: Vec<NodeId>,
    pub inductances: Vec<Value>,
    /// Previous current (t - dt) for companion model
    pub i_prev: Vec<Value>,
    /// Current from 2 steps ago (t - 2*dt) for Gear2/BDF2
    pub i_prev_prev: Vec<Value>,
    /// Current from 3 steps ago. The order-two flux truncation test
    /// (ngspice `INDtrunc` -> `CKTterr` on `phi = L*i`) forms three divided
    /// differences, so it reads one accepted point further back than the
    /// companion stamp does.
    pub i_prev_prev_prev: Vec<Value>,
    /// Signed mutual flux terms (other winding, M) per row, prepared once
    /// for transient truncation. Empty on decks without supported K cards.
    pub(crate) mutual_flux_terms: Vec<Vec<(usize, Value)>>,
    /// Previous voltage for companion model
    pub v_prev: Vec<Value>,
    /// Initial condition current (IC=)
    pub ic: Vec<Option<Value>>,
    /// Bias policy; the authored `ic` values remain available to UIC in every mode.
    pub ic_mode: InductorIcMode,
    /// The windings whose IC holds through every operating point, the DC
    /// solves included. Empty when none does.
    held: Vec<bool>,
    /// The windings the DC solve gives [`DC_LOOP_RESISTANCE`] in place of a
    /// short, because they close a loop of fixed DC branch voltages
    /// ([`crate::circuit::CircuitData::resolve_dc_inductor_loops`]). Empty when
    /// none does.
    pub(crate) dc_loop: Vec<bool>,
    /// The windings that act in the transient solve alone, shorts to AC: the
    /// series inductance LTspice gives a switch card's `Lser`.
    pub(crate) transient_only: std::collections::BTreeSet<usize>,
    /// The currents independent sources prescribe in windings, whose
    /// companions then difference only the rest: set on an event-shooting
    /// traversal's circuit alone.
    pub(crate) prescribed: Option<Box<PrescribedParts>>,
}

impl Inductors {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(
        &mut self,
        name: String,
        node_pos: NodeId,
        node_neg: NodeId,
        branch_idx: NodeId,
        inductance: Value,
    ) {
        self.names.push(name);
        self.node_pos.push(node_pos);
        self.node_neg.push(node_neg);
        self.branch_indices.push(branch_idx);
        self.inductances.push(inductance);
        self.i_prev.push(0.0);
        self.i_prev_prev.push(0.0);
        self.i_prev_prev_prev.push(0.0);
        self.v_prev.push(0.0);
        self.ic.push(None);
    }

    pub fn add_with_ic(
        &mut self,
        name: String,
        node_pos: NodeId,
        node_neg: NodeId,
        branch_idx: NodeId,
        inductance: Value,
        ic: Value,
    ) {
        self.names.push(name);
        self.node_pos.push(node_pos);
        self.node_neg.push(node_neg);
        self.branch_indices.push(branch_idx);
        self.inductances.push(inductance);
        self.i_prev.push(ic); // Initialize i_prev to IC
        self.i_prev_prev.push(ic); // Initialize i_prev_prev to IC as well
        self.i_prev_prev_prev.push(ic);
        self.v_prev.push(0.0);
        self.ic.push(Some(ic));
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    pub fn has_explicit_initial_conditions(&self) -> bool {
        self.ic.iter().any(Option::is_some)
    }

    /// Hold winding `index`'s IC through every operating point, the DC
    /// solves included, as a current source in place of its short.
    pub(crate) fn hold_initial_condition(&mut self, index: usize) {
        if self.held.len() < self.names.len() {
            self.held.resize(self.names.len(), false);
        }
        self.held[index] = true;
    }

    /// The current winding `index` holds through every operating point.
    #[inline]
    pub(crate) fn held_ic(&self, index: usize) -> Option<Value> {
        if self.held.get(index).copied().unwrap_or(false) {
            self.ic[index]
        } else {
            None
        }
    }

    pub(crate) fn operating_point_ic(&self, index: usize) -> Option<Value> {
        if self.ic_mode == InductorIcMode::UicOnly {
            self.held_ic(index)
        } else {
            self.ic[index]
        }
    }

    pub(crate) fn has_operating_point_initial_conditions(&self) -> bool {
        if self.ic_mode == InductorIcMode::UicOnly {
            self.has_dc_initial_conditions()
        } else {
            self.has_explicit_initial_conditions()
        }
    }

    pub(crate) fn has_dc_initial_conditions(&self) -> bool {
        self.held
            .iter()
            .zip(&self.ic)
            .any(|(&held, ic)| held && ic.is_some())
    }

    /// The resistance the DC solve gives winding `index` in place of a
    /// short, when it closes a loop of fixed DC branch voltages.
    #[inline]
    pub(crate) fn dc_loop_resistance(&self, index: usize) -> Option<Value> {
        self.dc_loop
            .get(index)
            .copied()
            .unwrap_or(false)
            .then_some(DC_LOOP_RESISTANCE)
    }

    /// Get equivalent resistance for trapezoidal integration
    #[inline]
    pub fn req(&self, idx: usize, dt: Value) -> Value {
        2.0 * self.inductances[idx] / dt
    }

    /// Stamp inductors for DC operating point.
    ///
    /// At DC, an ideal inductor is a short circuit:
    /// V(np) - V(nn) = 0 with unconstrained branch current, or
    /// V(np) - V(nn) = R*I for a winding that closes a loop of fixed DC
    /// branch voltages ([`Self::dc_loop_resistance`]). A held IC
    /// ([`Self::held_ic`]) replaces this short with a fixed-current equation.
    #[inline]
    pub fn stamp_dc_short_direct(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        num_nodes: usize,
    ) {
        for i in 0..self.names.len() {
            let np = self.node_pos[i];
            let nn = self.node_neg[i];
            let br_ordinal = self.branch_indices[i];
            let br = num_nodes + br_ordinal;

            if let Some(current) = self.held_ic(i) {
                if np > 0 {
                    rhs[np - 1] -= current;
                }
                if nn > 0 {
                    rhs[nn - 1] += current;
                }
                matrix.add(br - 1, br - 1, 1.0);
                rhs[br - 1] = current;
                continue;
            }

            if np > 0 {
                matrix.add(br - 1, np - 1, 1.0);
                matrix.add(np - 1, br - 1, 1.0);
            }
            if nn > 0 {
                matrix.add(br - 1, nn - 1, -1.0);
                matrix.add(nn - 1, br - 1, -1.0);
            }
            if let Some(resistance) = self.dc_loop_resistance(i) {
                matrix.add(br - 1, br - 1, -resistance);
            }

            rhs[br - 1] = 0.0;
        }
    }

    /// Stamp inductors for the t=0 transient operating point.
    ///
    /// Xyce treats `IC=` on an inductor as a branch-current constraint during
    /// the operating-point solve that seeds transient analysis: the specified
    /// current participates in KCL, and the inductor voltage is left
    /// unconstrained. Inductors without `IC=` retain ordinary DC-short
    /// operating-point semantics.
    #[inline]
    pub fn stamp_transient_operating_point_direct(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        num_nodes: usize,
    ) {
        self.stamp_transient_operating_point_direct_where(matrix, rhs, num_nodes, |_| false);
    }

    /// Stamp the transient operating-point constraints while allowing
    /// circuit-level dynamic devices to replace selected inductor shorts
    /// with deterministic current seeds.
    #[inline]
    pub fn stamp_transient_operating_point_direct_where<F>(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        num_nodes: usize,
        skip_short: F,
    ) where
        F: Fn(usize) -> bool,
    {
        for i in 0..self.names.len() {
            if skip_short(i) {
                let np = self.node_pos[i];
                let nn = self.node_neg[i];
                let br = num_nodes + self.branch_indices[i];
                let current = self.operating_point_ic(i).unwrap_or(0.0);
                if np > 0 {
                    rhs[np - 1] -= current;
                }
                if nn > 0 {
                    rhs[nn - 1] += current;
                }
                matrix.add(br - 1, br - 1, 1.0);
                rhs[br - 1] = current;
                continue;
            }
            let np = self.node_pos[i];
            let nn = self.node_neg[i];
            let br_ordinal = self.branch_indices[i];
            let br = num_nodes + br_ordinal;

            if let Some(current) = self.operating_point_ic(i) {
                if np > 0 {
                    rhs[np - 1] -= current;
                }
                if nn > 0 {
                    rhs[nn - 1] += current;
                }
                matrix.add(br - 1, br - 1, 1.0);
                rhs[br - 1] = current;
                continue;
            }

            if np > 0 {
                matrix.add(br - 1, np - 1, 1.0);
                matrix.add(np - 1, br - 1, 1.0);
            }
            if nn > 0 {
                matrix.add(br - 1, nn - 1, -1.0);
                matrix.add(nn - 1, br - 1, -1.0);
            }
            if let Some(resistance) = self.dc_loop_resistance(i) {
                matrix.add(br - 1, br - 1, -resistance);
            }

            rhs[br - 1] = 0.0;
        }
    }

    /// Stamp inductors as fixed branch-current seeds for transient startup.
    ///
    /// This is only for the fallback transient initial condition solve. The
    /// ordinary operating point still treats inductors without `IC=` as DC
    /// shorts so resistor-fed inductors get their correct bias current. When
    /// that system is singular because an ideal inductor is in a redundant
    /// ideal-source loop, the DC equations do not determine branch current;
    /// seed it from `IC=` or zero so transient companion histories start from
    /// a finite, deterministic state.
    #[inline]
    pub fn stamp_transient_current_seed_direct(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        num_nodes: usize,
    ) {
        self.stamp_transient_current_seed_direct_where(matrix, rhs, num_nodes, |_| true);
    }

    /// Stamp a deterministic transient-start seed while retaining a spanning
    /// set of ideal inductor voltage constraints.  A caller may leave one or
    /// more non-IC branches as ordinary shorts to keep the circuit's node
    /// connectivity intact, while replacing only redundant cycle edges with
    /// fixed current equations.
    #[inline]
    pub fn stamp_transient_current_seed_direct_where<F>(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        num_nodes: usize,
        seed_current: F,
    ) where
        F: Fn(usize) -> bool,
    {
        for i in 0..self.names.len() {
            let np = self.node_pos[i];
            let nn = self.node_neg[i];
            let br_ordinal = self.branch_indices[i];
            let br = num_nodes + br_ordinal;
            let initial_current = self.operating_point_ic(i);
            let current = initial_current.unwrap_or(0.0);

            if initial_current.is_some() || seed_current(i) {
                if np > 0 {
                    rhs[np - 1] -= current;
                }
                if nn > 0 {
                    rhs[nn - 1] += current;
                }
                matrix.add(br - 1, br - 1, 1.0);
                rhs[br - 1] = current;
                continue;
            }

            if np > 0 {
                matrix.add(br - 1, np - 1, 1.0);
                matrix.add(np - 1, br - 1, 1.0);
            }
            if nn > 0 {
                matrix.add(br - 1, nn - 1, -1.0);
                matrix.add(nn - 1, br - 1, -1.0);
            }
            if let Some(resistance) = self.dc_loop_resistance(i) {
                matrix.add(br - 1, br - 1, -resistance);
            }
            rhs[br - 1] = 0.0;
        }
    }

    /// Stamp inductors for DC operating point (triplet path).
    #[inline]
    pub fn stamp_dc_short(&self, matrix: &mut TripletMatrix, rhs: &mut [Value], num_nodes: usize) {
        for i in 0..self.names.len() {
            if let Some(current) = self.held_ic(i) {
                if self.node_pos[i] > 0 {
                    rhs[self.node_pos[i] - 1] -= current;
                }
                if self.node_neg[i] > 0 {
                    rhs[self.node_neg[i] - 1] += current;
                }
                let row = num_nodes + self.branch_indices[i] - 1;
                matrix.push(row, row, 1.0);
                rhs[row] = current;
                continue;
            }
            let np = self.node_pos[i];
            let nn = self.node_neg[i];
            let br_ordinal = self.branch_indices[i];
            let br = num_nodes + br_ordinal;

            if np > 0 {
                matrix.push(br - 1, np - 1, 1.0);
                matrix.push(np - 1, br - 1, 1.0);
            }
            if nn > 0 {
                matrix.push(br - 1, nn - 1, -1.0);
                matrix.push(nn - 1, br - 1, -1.0);
            }
            if let Some(resistance) = self.dc_loop_resistance(i) {
                matrix.push(br - 1, br - 1, -resistance);
            }

            rhs[br - 1] = 0.0;
        }
    }

    /// Stamp all inductors for transient analysis using optimized direct stamping
    ///
    /// This is the unified stamping method for both StaticMatrix (direct) and TripletMatrix
    #[inline]
    pub fn stamp_transient_companion(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        dt: Value,
        coeff: &CompanionCoefficients,
        num_nodes: usize,
    ) {
        self.stamp_transient_companion_where(matrix, rhs, dt, coeff, num_nodes, |_| false);
    }

    /// Stamp transient companions with a zero-allocation branch-selection
    /// predicate.  Circuit-level device families use this form to leave
    /// nonlinear branches to their canonical constitutive stamp without
    /// rebuilding an exclusion vector on every Newton iteration.
    #[inline]
    pub fn stamp_transient_companion_where<F>(
        &self,
        matrix: &mut StaticMatrix,
        rhs: &mut [Value],
        dt: Value,
        coeff: &CompanionCoefficients,
        num_nodes: usize,
        skip: F,
    ) where
        F: Fn(usize) -> bool,
    {
        for i in 0..self.names.len() {
            if skip(i) {
                continue;
            }
            let np = self.node_pos[i];
            let nn = self.node_neg[i];
            let br_ordinal = self.branch_indices[i];
            let br = num_nodes + br_ordinal;

            let r_eq = coeff.inductor_req(self.inductances[i], dt);
            let v_eq = coeff.inductor_veq(
                self.inductances[i],
                dt,
                self.i_prev[i],
                self.i_prev_prev[i],
                self.v_prev[i],
            );

            // MNA stamp for inductor companion model (V-source branch).
            // Branch row: v(np) - v(nn) - r_eq*i_{n+1} = -v_eq, the dual of the
            // capacitor companion (see CompanionCoefficients::inductor_veq for
            // the per-method expansion). The negation here is load-bearing:
            // stamping +v_eq flips the history feedback sign and the companion
            // recursion diverges on any L in transient.
            if np > 0 {
                matrix.add(br - 1, np - 1, 1.0);
                matrix.add(np - 1, br - 1, 1.0);
            }
            if nn > 0 {
                matrix.add(br - 1, nn - 1, -1.0);
                matrix.add(nn - 1, br - 1, -1.0);
            }
            matrix.add(br - 1, br - 1, -r_eq);
            rhs[br - 1] = -v_eq;
        }
    }

    /// Scale the algebraic KCL incidence entries added by the transient
    /// inductor companion.  Xyce OneStep applies its order-two static factor
    /// to the inductor's node-current F contribution, while the companion is
    /// stamped after the circuit-wide static half-scaling.  The branch-row
    /// voltage equation remains unscaled here and is owned by the device
    /// companion correction.
    pub fn scale_transient_kcl_rows(
        &self,
        matrix: &mut StaticMatrix,
        num_nodes: usize,
        factor: Value,
    ) {
        for i in 0..self.names.len() {
            let np = self.node_pos[i];
            let nn = self.node_neg[i];
            let branch = num_nodes + self.branch_indices[i];
            if np > 0 {
                matrix.add(np - 1, branch - 1, factor - 1.0);
            }
            if nn > 0 {
                matrix.add(nn - 1, branch - 1, -factor + 1.0);
            }
        }
    }

    /// Replace native inductor branch entries in a Newton correction RHS with
    /// a cancellation-resistant constitutive residual.
    ///
    /// The absolute companion source contains terms such as
    /// `2*L*i_prev/dt + v_prev`. On a current plateau the voltage history can
    /// be many orders of magnitude smaller than the first term and is rounded
    /// away before a linear solve begins. Evaluating the DAE residual from
    /// current differences is algebraically identical while retaining the
    /// small physical voltage that drives the Newton correction.
    pub fn overwrite_transient_correction_rhs(
        &self,
        correction_rhs: &mut [Value],
        iterate: &[Value],
        dt: Value,
        coeff: &CompanionCoefficients,
        num_nodes: usize,
    ) {
        self.overwrite_transient_correction_rhs_excluding(
            correction_rhs,
            iterate,
            dt,
            coeff,
            num_nodes,
            &[],
        );
    }

    /// As [`Self::overwrite_transient_correction_rhs`], but leaves selected
    /// inductor rows untouched so a device-specific Newton residual can own
    /// those rows.
    pub fn overwrite_transient_correction_rhs_excluding(
        &self,
        correction_rhs: &mut [Value],
        iterate: &[Value],
        dt: Value,
        coeff: &CompanionCoefficients,
        num_nodes: usize,
        excluded_indices: &[usize],
    ) {
        self.overwrite_transient_correction_rhs_with_current_map(
            correction_rhs,
            iterate,
            dt,
            coeff,
            num_nodes,
            |index, currents| (!excluded_indices.contains(&index)).then_some(currents),
        );
    }

    /// Transform each winding's three current samples before forming flux,
    /// or return `None` to leave a device-owned row intact. The map uses the
    /// storage index; accepted histories stay intact.
    pub(crate) fn overwrite_transient_correction_rhs_with_current_map(
        &self,
        correction_rhs: &mut [Value],
        iterate: &[Value],
        dt: Value,
        coeff: &CompanionCoefficients,
        num_nodes: usize,
        current_map: impl Fn(usize, [Value; 3]) -> Option<[Value; 3]>,
    ) {
        debug_assert!(dt.is_finite() && dt > 0.0);
        for index in 0..self.names.len() {
            let np = self.node_pos[index];
            let nn = self.node_neg[index];
            let branch = num_nodes + self.branch_indices[index];
            let Some(rhs_slot) = correction_rhs.get_mut(branch - 1) else {
                continue;
            };
            let Some(&current) = iterate.get(branch - 1) else {
                continue;
            };
            let voltage = if np == 0 {
                0.0
            } else {
                iterate.get(np - 1).copied().unwrap_or(0.0)
            } - if nn == 0 {
                0.0
            } else {
                iterate.get(nn - 1).copied().unwrap_or(0.0)
            };

            let Some([current, previous, older]) = current_map(
                index,
                [current, self.i_prev[index], self.i_prev_prev[index]],
            ) else {
                continue;
            };
            let derivative = coeff.inductor_charge_derivative_correction(
                self.inductances[index],
                dt,
                current,
                previous,
                older,
            );
            let history_voltage = if coeff.coeff_i_n != 0.0 {
                coeff.coeff_i_n * self.v_prev[index]
            } else {
                0.0
            };
            *rhs_slot = derivative - voltage - history_voltage;
        }
    }

    /// Take the current and voltage every winding has at an accepted
    /// `solution`, whose first `num_nodes` unknowns are voltages.
    pub(crate) fn accept_history(&mut self, solution: &[Value], num_nodes: usize) {
        std::mem::swap(&mut self.i_prev_prev_prev, &mut self.i_prev_prev);
        std::mem::swap(&mut self.i_prev_prev, &mut self.i_prev);
        let at = |node: NodeId| if node == 0 { 0.0 } else { solution[node - 1] };
        for (current, &ordinal) in self.i_prev.iter_mut().zip(&self.branch_indices) {
            *current = solution[num_nodes + ordinal - 1];
        }
        let nodes = self.node_pos.iter().zip(&self.node_neg);
        for (voltage, (&positive, &negative)) in self.v_prev.iter_mut().zip(nodes) {
            *voltage = at(positive) - at(negative);
        }
    }

    /// Stamp all inductors (legacy TripletMatrix support)
    #[inline]
    pub fn stamp_all(
        &self,
        matrix: &mut TripletMatrix,
        rhs: &mut [Value],
        num_nodes: usize,
        dt: Value,
    ) {
        for i in 0..self.names.len() {
            let np = self.node_pos[i];
            let nn = self.node_neg[i];
            let br_ordinal = self.branch_indices[i];
            let br = num_nodes + br_ordinal;

            let req = 2.0 * self.inductances[i] / dt;
            // Trapezoidal branch row: v - req*i_{n+1} = -(req*i_n + v_n);
            // same sign convention as stamp_transient_companion above.
            let veq = req * self.i_prev[i] + self.v_prev[i];

            if np > 0 {
                matrix.push(br - 1, np - 1, 1.0);
                matrix.push(np - 1, br - 1, 1.0);
            }
            if nn > 0 {
                matrix.push(br - 1, nn - 1, -1.0);
                matrix.push(nn - 1, br - 1, -1.0);
            }
            matrix.push(br - 1, br - 1, -req);
            rhs[br - 1] = -veq;
        }
    }

    /// Update state after timestep using trapezoidal rule
    pub fn step(&mut self, voltages: &[Value], currents: &[Value], dt: Value) {
        for i in 0..self.names.len() {
            let np = self.node_pos[i];
            let nn = self.node_neg[i];
            let br = self.branch_indices[i];

            let v_pos = if np == 0 {
                0.0
            } else {
                voltages.get(np - 1).copied().unwrap_or(0.0)
            };
            let v_neg = if nn == 0 {
                0.0
            } else {
                voltages.get(nn - 1).copied().unwrap_or(0.0)
            };
            let v = v_pos - v_neg;

            // Update current: i = i_prev + (dt / 2L) * (v + v_prev)
            let l = self.inductances[i];
            self.i_prev[i] += (dt / (2.0 * l)) * (v + self.v_prev[i]);
            self.v_prev[i] = v;

            // Also get branch current from solution for accuracy
            if br > 0
                && let Some(&i_br) = currents.get(br - 1)
            {
                self.i_prev[i] = i_br;
            }
        }
    }
}

#[cfg(test)]
mod transient_correction_tests {
    use super::*;

    #[test]
    fn inductor_correction_rhs_preserves_small_plateau_voltage_history() {
        let mut inductors = Inductors::new();
        inductors.add("L1".to_string(), 1, 0, 1, 1.0);
        inductors.i_prev[0] = 5.0;
        inductors.i_prev_prev[0] = 5.0;
        inductors.v_prev[0] = 3.0e-10;
        let iterate = [2.0e-10, 5.0];
        let mut correction_rhs = [Value::NAN, Value::NAN];

        inductors.overwrite_transient_correction_rhs(
            &mut correction_rhs,
            &iterate,
            1.0e-12,
            &CompanionCoefficients::trapezoidal(),
            1,
        );

        assert_eq!(correction_rhs[1].to_bits(), (-5.0e-10_f64).to_bits());
    }

    #[test]
    fn inductor_correction_rhs_matches_each_companion_polynomial() {
        let mut inductors = Inductors::new();
        inductors.add("L1".to_string(), 1, 0, 1, 0.25);
        inductors.i_prev[0] = 3.0;
        inductors.i_prev_prev[0] = 2.5;
        inductors.v_prev[0] = -0.125;
        let iterate = [0.75, 3.25];
        let dt = 0.5;

        for coeff in [
            CompanionCoefficients::backward_euler(),
            CompanionCoefficients::trapezoidal(),
            CompanionCoefficients::gear2_variable_step(dt, 0.25),
        ] {
            let mut correction_rhs = [0.0, 0.0];
            inductors.overwrite_transient_correction_rhs(
                &mut correction_rhs,
                &iterate,
                dt,
                &coeff,
                1,
            );
            let req = coeff.inductor_req(inductors.inductances[0], dt);
            let veq = coeff.inductor_veq(
                inductors.inductances[0],
                dt,
                inductors.i_prev[0],
                inductors.i_prev_prev[0],
                inductors.v_prev[0],
            );
            let absolute_residual = -veq - iterate[0] + req * iterate[1];
            assert!(
                (correction_rhs[1] - absolute_residual).abs() <= 16.0 * Value::EPSILON,
                "coeff={coeff:?} stable={} absolute={absolute_residual}",
                correction_rhs[1]
            );
        }
    }
}

//=============================================================================
// Nonlinear Device Storage (SoA)
//=============================================================================
