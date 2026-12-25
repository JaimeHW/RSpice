//! The derivatives of a module's `ddt` operands, taken from the evaluation
//! that computes them for its Jacobian.
//!
//! See [`rspice_veriloga_runtime::ChargeBalance`] for what they are kept for.
//! Every backend passes a `ddt`'s derivative action the operand's derivative
//! along one column; this record takes it there, so no evaluation is added.

use super::periodic::{DerivativeColumn, PeriodicOperatorAxis};
use rspice_veriloga_runtime::ChargeBalance;

/// One row per state slot in the balance's record, one place per unknown (the
/// nodes, then the branch currents), and a last one for the displacement of a
/// `$limit`. A flag per slot stands before the rows: how many derivatives the
/// evaluation passed, zero where nothing the balance reads depends on the
/// operator or its operand depends on no unknown, and NaN where one had no
/// column. That is a `ddx`'s, whose own derivatives reach the same slot as
/// second ones, not to be told from the operand's first.
#[derive(Debug, Default)]
pub(crate) struct ChargeLedger {
    balance: ChargeBalance,
    /// Whether the running evaluation is one a step's balance may be solved
    /// from.
    recording: bool,
    slots: usize,
    nodes: usize,
    unknowns: usize,
}

/// A copy records nothing until an evaluation of its own begins.
impl Clone for ChargeLedger {
    fn clone(&self) -> Self {
        let mut copy = Self::default();
        copy.clone_from(self);
        copy
    }

    fn clone_from(&mut self, source: &Self) {
        self.balance.clone_from(&source.balance);
        self.recording = false;
        self.slots = source.slots;
        self.nodes = source.nodes;
        self.unknowns = source.unknowns;
    }
}

impl ChargeLedger {
    /// Record the evaluation about to run, of a module with `slots` state
    /// slots of which `charges` are a `ddt`'s, or record nothing of it.
    #[inline]
    pub(crate) fn begin(
        &mut self,
        record: bool,
        charges: usize,
        slots: usize,
        nodes: usize,
        branches: usize,
    ) {
        self.recording = record;
        if !record {
            self.discard_load();
            return;
        }
        (self.slots, self.nodes, self.unknowns) = (slots, nodes, nodes + branches);
        let partials = slots + slots * (self.unknowns + 1);
        self.balance.begin_load(charges, self.unknowns, partials);
    }

    /// A failed evaluation did not publish a system the solver can use.
    pub(crate) fn discard_load(&mut self) {
        self.recording = false;
        self.balance.discard_load();
    }

    /// Whether compiled code is to pass its derivatives here.
    #[cfg(feature = "native")]
    #[inline]
    pub(crate) fn recording(&self) -> bool {
        self.recording
    }

    /// The derivative of `slot`'s operand along `column`.
    #[inline]
    pub(crate) fn record(&mut self, slot: usize, column: DerivativeColumn, derivative: f64) {
        if !self.recording || slot >= self.slots {
            return;
        }
        let row = self.slots + slot * (self.unknowns + 1);
        let partials = self.balance.partials_mut();
        let place = match column {
            DerivativeColumn::Unknown(PeriodicOperatorAxis::Node(node)) => node,
            DerivativeColumn::Unknown(PeriodicOperatorAxis::Branch(branch)) => self.nodes + branch,
            DerivativeColumn::Limiter => self.unknowns,
            DerivativeColumn::Value | DerivativeColumn::Noise(_) => {
                partials[slot] = f64::NAN;
                return;
            }
        };
        partials[slot] += 1.0;
        partials[row + place] = derivative;
    }

    /// End the record: `charges` gives each `ddt`'s operand, NaN where the
    /// evaluation left none, and `unknowns` the unknowns it left them at.
    #[inline]
    pub(crate) fn finish(
        &mut self,
        charges: impl Iterator<Item = f64>,
        unknowns: impl Iterator<Item = f64>,
    ) {
        if std::mem::take(&mut self.recording) {
            self.balance.finish_load(charges, unknowns);
        }
    }

    /// The sum over the unknowns of how much of the operand of the `ddt` at
    /// `slot` each of them makes, by size, in the last recorded evaluation:
    /// the derivative along it times the unknown. Zero before the first.
    pub(crate) fn size_along_unknowns(&self, slot: usize) -> f64 {
        let (unknowns, partials) = self.balance.last_load();
        if slot >= self.slots || partials.is_empty() || partials[slot].is_nan() {
            return 0.0;
        }
        let along = &partials[self.slots + slot * (self.unknowns + 1)..][..self.unknowns];
        std::iter::zip(along, unknowns)
            .map(|(partial, unknown)| (partial * unknown).abs())
            .sum()
    }

    /// See [`ChargeBalance::hold_solved_load`].
    #[inline]
    pub(crate) fn hold_solved_load(&mut self) {
        self.balance.hold_solved_load();
    }

    /// See [`ChargeBalance::forget_solved_load`].
    #[inline]
    pub(crate) fn forget_solved_load(&mut self) {
        self.balance.forget_solved_load();
    }

    /// Give `settle` what each of the `ddt` at `slots` held in the solved
    /// balance over its operand at the solution, which the last evaluation
    /// was made at.
    #[inline]
    pub(crate) fn settle(&mut self, slots: &[usize], mut settle: impl FnMut(usize, f64)) {
        let (count, unknowns) = (self.slots, self.unknowns);
        let Some(solved) = self.balance.take_solved_charges() else {
            return;
        };
        let (flags, rows) = solved.partials.split_at(count);
        for (index, &slot) in slots.iter().enumerate() {
            if flags[slot].is_nan() || flags[slot] == 0.0 {
                continue;
            }
            let (along, displacement) =
                rows[slot * (unknowns + 1)..][..unknowns + 1].split_at(unknowns);
            // The balance holds the charge less what the displacement of a
            // `$limit` adds to its derivatives' part.
            let change = std::iter::zip(along, solved.moved())
                .map(|(partial, moved)| partial * moved)
                .sum::<f64>()
                - displacement[0];
            if let Some(excess) = solved.excess(index, change) {
                settle(slot, excess);
            }
        }
    }
}
