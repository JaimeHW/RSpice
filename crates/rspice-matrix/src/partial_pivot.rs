//! Circuit LU under partial pivoting, for the Newton iterates whose Jacobian
//! does not hold its pivots near the diagonal.
//!
//! The ordinary column order minimizes fill on the assumption that each
//! column pivots on its matched row. The iterates of an operating point can be
//! far from it: a chain of logic stages in transition multiplies its gains
//! from stage to stage, and the elimination stays stable only on pivots well
//! off the diagonal. Every such pivot leaves the order the columns were given,
//! and on a chain of 10 000 transistors the factors grew to fifty times the
//! work of the ordered ones.
//!
//! These factors take a column order whose fill is bounded for every choice
//! of pivot rows, so the pivot search is free. They also hold only the
//! positions that have carried a nonzero value: at DC every capacitor's
//! position is an exact zero, and leaving it out keeps the nets it bridges
//! apart.

use crate::{
    KluSolver, SolverError, SolverOptions, Value,
    sparse::{ResidualLayout, configure_klu_backend},
};
use faer::sparse::SymbolicSparseColMat;

/// The fraction of its column's largest candidate at which a row keeps the
/// pivot it held in the last factorization: the customary threshold of sparse
/// partial pivoting (Duff, Erisman and Reid), which bounds every multiplier by
/// ten. Factors that still show damaging growth are rebuilt with full partial
/// pivoting, as [`KluSolver::factor`] always does.
const PIVOT_TOLERANCE: Value = 0.1;

/// Partial-pivoting factors of one matrix pattern, and whether the Newton
/// iterations currently solve with them.
#[derive(Debug, Default)]
pub(crate) struct PartialPivotLu {
    klu: KluSolver,
    /// The positions of the matrix's value array that have held a nonzero
    /// value or rounding remainder, in ascending order.
    entries: Vec<u32>,
    /// Whether each position of the value array is among `entries`.
    in_pattern: Vec<bool>,
    /// The rows of the matrix over `entries`.
    layout: Option<ResidualLayout>,
    /// The values at `entries` that the current factors represent.
    values: Vec<Value>,
    in_charge: bool,
    /// Successive factorizations that confirmed the pivots before them.
    confirmations: u32,
    /// How many of those hand the iterations back to the ordinary factors.
    confirmations_to_release: u32,
    /// Whether the ordinary factors have the iterations back and have not
    /// answered one since.
    on_trial: bool,
}

impl PartialPivotLu {
    /// Whether the next Newton iteration solves with these factors.
    pub(crate) fn in_charge(&self) -> bool {
        self.in_charge
    }

    /// Take the Newton iterations over from the ordinary factors, whose
    /// pivots do not suit the Jacobian.
    ///
    /// Ordinary factors that fail again before answering a single solve were
    /// tried too early: each such failure doubles the confirmations asked for
    /// before the next trial, so failed trials cost a vanishing share of a
    /// long iteration.
    pub(crate) fn take_charge(&mut self) {
        self.confirmations_to_release = if self.on_trial {
            self.confirmations_to_release.saturating_mul(2)
        } else {
            1
        };
        self.on_trial = false;
        self.confirmations = 0;
        self.in_charge = true;
    }

    /// Give the Newton iterations back to the ordinary factors.
    pub(crate) fn release(&mut self) {
        self.in_charge = false;
        self.on_trial = true;
    }

    /// The ordinary factors answered a solve themselves.
    pub(crate) fn ordinary_factors_answered(&mut self) {
        self.on_trial = false;
    }

    /// The factors, for solves after [`Self::factor`] succeeded, and the rows
    /// of the matrix they represent without the entries that are zero.
    pub(crate) fn factors(&mut self) -> (&mut KluSolver, Option<&ResidualLayout>) {
        (&mut self.klu, self.layout.as_ref())
    }

    /// Factor the matrix `values` on the pattern `csc`, choosing its pivots
    /// from these values. `remainders` are the rounding remainders the system
    /// may still be refined with. Returns whether the factors were rebuilt;
    /// values that have not changed keep them.
    ///
    /// Once enough successive factorizations have kept their pivots the
    /// Newton iteration has settled, and the next one goes back to the
    /// ordinary factors.
    pub(crate) fn factor(
        &mut self,
        csc: &SymbolicSparseColMat<usize>,
        values: &[Value],
        remainders: &[Value],
        options: SolverOptions,
    ) -> Result<bool, SolverError> {
        configure_klu_backend(
            &mut self.klu,
            SolverOptions {
                pivot_tolerance: PIVOT_TOLERANCE,
                ..options
            },
        )?;
        let widened = self.widen_pattern(values, remainders)?;
        if widened {
            self.analyze(csc)?;
        } else if self.klu.is_factored()
            && self
                .entries
                .iter()
                .zip(&self.values)
                .all(|(&entry, value)| values[entry as usize].to_bits() == value.to_bits())
        {
            return Ok(false);
        }
        self.values.clear();
        self.values
            .extend(self.entries.iter().map(|&entry| values[entry as usize]));
        self.klu.factor(&self.values)?;
        self.confirmations = if self.klu.pivots_confirmed() {
            self.confirmations + 1
        } else {
            0
        };
        if self.confirmations >= self.confirmations_to_release {
            self.release();
        }
        Ok(true)
    }

    /// Add the positions that hold a nonzero value for the first time. The
    /// pattern only grows, so a position that comes and goes with a device's
    /// region is analyzed once.
    fn widen_pattern(
        &mut self,
        values: &[Value],
        remainders: &[Value],
    ) -> Result<bool, SolverError> {
        if self.in_pattern.len() != values.len() {
            self.in_pattern.clear();
            self.in_pattern
                .try_reserve(values.len())
                .map_err(|_| SolverError::OutOfMemory)?;
            self.in_pattern.resize(values.len(), false);
            self.entries.clear();
        }
        let mut widened = false;
        for ((held, &value), &remainder) in self.in_pattern.iter_mut().zip(values).zip(remainders) {
            if (value != 0.0 || remainder != 0.0) && !*held {
                *held = true;
                widened = true;
            }
        }
        if widened {
            self.entries.clear();
            self.entries
                .try_reserve(values.len())
                .map_err(|_| SolverError::OutOfMemory)?;
            self.entries.extend(
                (0u32..)
                    .zip(&self.in_pattern)
                    .filter_map(|(entry, &held)| held.then_some(entry)),
            );
            self.values
                .try_reserve(self.entries.len())
                .map_err(|_| SolverError::OutOfMemory)?;
        }
        Ok(widened)
    }

    fn analyze(&mut self, csc: &SymbolicSparseColMat<usize>) -> Result<(), SolverError> {
        let (col_ptr, row_idx) = (csc.col_ptr(), csc.row_idx());
        let mut held_ptr = Vec::new();
        held_ptr
            .try_reserve(col_ptr.len())
            .map_err(|_| SolverError::OutOfMemory)?;
        let mut held_rows = Vec::new();
        held_rows
            .try_reserve(self.entries.len())
            .map_err(|_| SolverError::OutOfMemory)?;
        held_ptr.push(0);
        for column in col_ptr.windows(2) {
            held_rows.extend(
                (column[0]..column[1])
                    .filter(|&entry| self.in_pattern[entry])
                    .map(|entry| row_idx[entry]),
            );
            held_ptr.push(held_rows.len());
        }
        self.klu
            .analyze_for_any_pivots(csc.ncols(), &held_ptr, &held_rows)?;
        self.layout = Some(ResidualLayout::of_entries(csc, |entry| {
            self.in_pattern[entry]
        }));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Factor a 2x2 system whose values drift and whose pivots stay, until
    /// the ordinary factors have the iterations back.
    fn factorizations_until_release(partial: &mut PartialPivotLu, drift: &mut Value) -> u32 {
        let csc = SymbolicSparseColMat::new_checked(2, 2, vec![0, 2, 4], None, vec![0, 1, 0, 1]);
        let mut count = 0;
        while partial.in_charge() {
            *drift *= 1.0 + 1e-6;
            let values = [2.0 * *drift, 1.0, 1.0, 3.0];
            assert!(
                partial
                    .factor(&csc, &values, &[0.0; 4], SolverOptions::default())
                    .unwrap()
            );
            count += 1;
        }
        count
    }

    /// Ordinary factors that fail as soon as they have the iterations back
    /// wait twice as long for the next trial; one answered solve ends that.
    #[test]
    fn each_failed_trial_doubles_the_wait_for_the_next() {
        let mut partial = PartialPivotLu::default();
        let mut drift = 1.0;
        partial.take_charge();
        // The first factorization has no pivots before it to confirm.
        assert_eq!(factorizations_until_release(&mut partial, &mut drift), 2);
        for wait in [2, 4, 8] {
            partial.take_charge();
            assert_eq!(factorizations_until_release(&mut partial, &mut drift), wait);
        }
        partial.ordinary_factors_answered();
        partial.take_charge();
        assert_eq!(factorizations_until_release(&mut partial, &mut drift), 1);
    }
}
