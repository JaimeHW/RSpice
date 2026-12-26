//! What a certified solve of a circuit without devices can leave unbalanced.
//!
//! Every equation of such a solve holds to within a known multiple of the
//! rounding of its terms. Where that much is below the absolute tolerance of
//! every row, summing the currents at the solution once more can only say so.

use rspice_matrix::certified_backward_error;

use super::load_rows::Rows;
use super::*;
use crate::circuit::CircuitData;

/// The largest sums of a row's coefficients. A stored charge or flux has a
/// coefficient per unit of the step's gain.
pub(super) struct RowSums {
    nodes: usize,
    /// Of a node's row: on voltages, on currents, and its capacitances.
    node: [Value; 3],
    /// Of a branch's row: on voltages, on currents, and its inductances.
    branch: [Value; 3],
    /// The most terms a row sums.
    terms: usize,
}

/// The largest voltage and the largest current of a vector of unknowns.
type Largest = [Value; 2];

impl RowSums {
    /// Of the `fixed` entries of `circuit`'s matrix, its resistors and what it
    /// stores: each `induction` has a row and an inductance.
    pub(super) fn of(
        circuit: &CircuitData,
        fixed: &Rows<(u32, Value)>,
        size: usize,
        inductions: impl Iterator<Item = (usize, Value)>,
    ) -> Self {
        let nodes = circuit.num_nodes();
        // On voltages, on currents, of storage, and how many.
        let mut rows = vec![[0.0; 4]; size];
        for (row, sums) in rows.iter_mut().enumerate() {
            for &(column, factor) in fixed.row(row) {
                sums[usize::from(column as usize >= nodes)] += factor.abs();
                sums[3] += 1.0;
            }
        }
        let resistors = (circuit.resistors.stamps.iter())
            .zip(&circuit.resistors.conductances)
            .map(|(stamp, conductance)| (stamp, conductance.abs(), 0));
        let capacitors = (circuit.capacitors.stamps.iter())
            .zip(&circuit.capacitors.capacitances)
            .map(|(stamp, capacitance)| (stamp, capacitance.abs(), 2));
        for (stamp, value, kind) in resistors.chain(capacitors) {
            for node in [stamp.pp.row, stamp.nn.row] {
                if node > 0 {
                    // It carries the voltages of both its ends.
                    rows[node - 1][kind] += 2.0 * value;
                    rows[node - 1][3] += 2.0;
                }
            }
        }
        for (row, inductance) in inductions {
            rows[row][2] += inductance.abs();
            rows[row][3] += 2.0;
        }
        let largest = |rows: &[[Value; 4]]| {
            (rows.iter()).fold([0.0; 4], |largest: [Value; 4], row| {
                std::array::from_fn(|kind| largest[kind].max(row[kind]))
            })
        };
        let (of_nodes, of_branches) = rows.split_at(nodes.min(size));
        let ([a, b, c, few], [d, e, f, many]) = (largest(of_nodes), largest(of_branches));
        Self {
            nodes,
            node: [a, b, c],
            branch: [d, e, f],
            terms: few.max(many) as usize,
        }
    }

    /// Whether the currents at `solved` surely balance to within `absolute`,
    /// the absolute tolerance of a node's row and of a branch's.
    ///
    /// `solved` is the iterate `from` plus the certified solution of the
    /// system whose right-hand side was the `residual` there, in a step from
    /// the `accepted` point under `coeff`.
    pub(super) fn balance(
        &self,
        circuit: &CircuitData,
        (coeff, dt): (&CompanionCoefficients, Value),
        [accepted, from, solved]: [&[Value]; 3],
        residual: &[Value],
        absolute: [Value; 2],
    ) -> bool {
        if coeff.needs_two_history {
            return false;
        }
        let size = |largest: Value, value: &Value| largest.max(value.abs());
        let of = |part: std::ops::Range<usize>| {
            let (mut value, mut change, mut left): (Value, Value, Value) = (0.0, 0.0, 0.0);
            for (((accepted, from), solved), residual) in (accepted[part.clone()].iter())
                .zip(&from[part.clone()])
                .zip(&solved[part.clone()])
                .zip(&residual[part])
            {
                value = value.max(accepted.abs()).max(from.abs()).max(solved.abs());
                change = change.max((solved - from).abs());
                left = left.max(residual.abs());
            }
            (value, change, left)
        };
        let (voltage, voltage_change, node_left) = of(0..self.nodes);
        let (current, current_change, branch_left) = of(self.nodes..solved.len());
        let charging = circuit.capacitors.i_prev.iter().fold(0.0, size);
        let inducing = circuit.inductors.v_prev.iter().fold(0.0, size);
        let gains = [
            coeff.capacitor_geq(1.0, dt).abs(),
            coeff.inductor_req(1.0, dt).abs(),
        ];
        // The products of a row with unknowns so large. What is stored comes
        // as a difference to the last point's.
        let products = |[voltage, current]: Largest| {
            [
                (self.node[0] + 2.0 * gains[0] * self.node[2]) * voltage + self.node[1] * current,
                self.branch[0] * voltage
                    + (self.branch[1] + 2.0 * gains[1] * self.branch[2]) * current,
            ]
        };
        let whole = products([voltage, current]);
        let changes = products([voltage_change, current_change]);
        let terms = self.terms as Value;
        // Each term is rounded a few times and each sum once per term, here
        // and in the system that was solved.
        let rounding = 8.0 * (terms + 8.0) * Value::EPSILON;
        let certified = certified_backward_error(solved.len());
        let history = [terms * charging, terms * inducing];
        let left = [node_left, branch_left];
        (0..2).all(|row| {
            rounding * (whole[row] + changes[row] + history[row] + left[row])
                + certified * (changes[row] + left[row])
                <= absolute[row]
        })
    }
}
