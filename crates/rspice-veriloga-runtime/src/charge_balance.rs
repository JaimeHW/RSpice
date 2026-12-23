//! The charge each `ddt` keeps from one accepted step to the next.
//!
//! Newton solves a step's balance with every charge linearized at the point
//! `xe` the models were loaded at, so at its solution `x` the balance holds
//! with `q(xe) + C(xe)·(x − xe)`. The model's own `q(x)` differs from it by
//! half `q''·(x − xe)²`. Were `q(x)` kept as the next step's history, each
//! step would create that much charge, and a junction, whose `q''` has one
//! sign, would create it always the same way: the charge on a node grows with
//! the number of steps. What the balance held is kept instead, as a native
//! capacitor keeps it, and charge is conserved to the solver's rounding.
//!
//! [`ChargeBalance`] holds what that takes: the last evaluation's charges and
//! their derivatives, and those of the evaluation whose system was solved.

/// The charges of an instance's last evaluation and those a solved balance
/// held.
///
/// An evaluation writes its record at every Newton iteration, so both records
/// lie in one buffer that is allocated once: each has a half of it, with the
/// charges, the unknowns they were found at, and their derivatives in the
/// owner's layout, and the solve swaps the halves.
#[derive(Debug, Default)]
pub struct ChargeBalance {
    cells: Vec<f64>,
    charges: usize,
    unknowns: usize,
    partials: usize,
    /// Where the last evaluation's half begins.
    load: usize,
    /// Whether that evaluation ran to its end.
    loaded: bool,
    /// Whether the other half is a solved balance's.
    solved: bool,
}

/// A copy takes the records only where there are any: an instance is copied
/// at every step, between them.
impl Clone for ChargeBalance {
    fn clone(&self) -> Self {
        let mut copy = Self::default();
        copy.clone_from(self);
        copy
    }

    fn clone_from(&mut self, source: &Self) {
        self.loaded = source.loaded;
        self.solved = source.solved;
        if source.loaded || source.solved {
            self.cells.clone_from(&source.cells);
            self.charges = source.charges;
            self.unknowns = source.unknowns;
            self.partials = source.partials;
            self.load = source.load;
        }
    }
}

/// An evaluation at the solution beside the one the solved balance was loaded
/// from.
#[derive(Debug, Clone, Copy)]
pub struct SolvedCharges<'a> {
    /// The charges at the solution.
    evaluated: &'a [f64],
    /// The unknowns there.
    at: &'a [f64],
    /// The charges where the balance was loaded.
    loaded: &'a [f64],
    /// The unknowns there.
    from: &'a [f64],
    /// The derivatives of the charges there, in the owner's layout.
    pub partials: &'a [f64],
}

impl ChargeBalance {
    /// Make room for the record of an evaluation.
    #[inline]
    fn shape(&mut self, charges: usize, unknowns: usize, partials: usize) {
        if (self.charges, self.unknowns, self.partials) != (charges, unknowns, partials) {
            self.cells.clear();
            self.cells.resize(2 * (charges + unknowns + partials), 0.0);
            (self.charges, self.unknowns, self.partials) = (charges, unknowns, partials);
            self.load = 0;
            self.solved = false;
        }
    }

    /// Start an evaluation's record of `charges` charges and as many
    /// `unknowns` and `partials` as given, the derivatives zero.
    #[inline]
    pub fn begin_load(&mut self, charges: usize, unknowns: usize, partials: usize) {
        self.loaded = false;
        self.shape(charges, unknowns, partials);
        self.partials_mut().fill(0.0);
    }

    /// The evaluation about to run is one no balance is loaded from.
    #[inline]
    pub fn discard_load(&mut self) {
        self.loaded = false;
    }

    /// The derivatives of the evaluation being recorded.
    #[inline]
    pub fn partials_mut(&mut self) -> &mut [f64] {
        let from = self.load + self.charges + self.unknowns;
        &mut self.cells[from..from + self.partials]
    }

    /// The unknowns and the derivatives of the last evaluation, also where the
    /// system solved since was loaded from it. Both are empty before the first.
    #[inline]
    pub fn last_load(&self) -> (&[f64], &[f64]) {
        let half = self.cells.len() / 2;
        let from = if self.solved && !self.loaded {
            half - self.load
        } else {
            self.load
        };
        self.cells[from..from + half][self.charges..].split_at(self.unknowns)
    }

    /// End the record with the charges the evaluation found and the unknowns
    /// it found them at.
    #[inline]
    pub fn finish_load(
        &mut self,
        charges: impl Iterator<Item = f64>,
        unknowns: impl Iterator<Item = f64>,
    ) {
        let half = &mut self.cells[self.load..];
        let (kept, half) = half.split_at_mut(self.charges);
        for (kept, charge) in kept.iter_mut().zip(charges) {
            *kept = charge;
        }
        for (kept, unknown) in half[..self.unknowns].iter_mut().zip(unknowns) {
            *kept = unknown;
        }
        self.loaded = true;
    }

    /// The record of a whole evaluation, which is `complete` where the step
    /// integrates its charges and the evaluation did not fail. `evaluated`
    /// tells the charges it found from those it left as they were.
    pub fn record_load(
        &mut self,
        complete: bool,
        charges: &[f64],
        evaluated: &[bool],
        partials: &[f64],
        unknowns: &[f64],
    ) {
        if !complete {
            self.loaded = false;
            return;
        }
        self.shape(charges.len(), unknowns.len(), partials.len());
        self.partials_mut().copy_from_slice(partials);
        self.finish_load(
            std::iter::zip(charges, evaluated)
                .map(|(&charge, &evaluated)| if evaluated { charge } else { f64::NAN }),
            unknowns.iter().copied(),
        );
    }

    /// The system about to be solved is the one the last evaluation was
    /// loaded into.
    #[inline]
    pub fn hold_solved_load(&mut self) {
        self.solved = std::mem::take(&mut self.loaded);
        if self.solved {
            self.load = self.cells.len() / 2 - self.load;
        }
    }

    /// No balance of the step at hand has been solved.
    #[inline]
    pub fn forget_solved_load(&mut self) {
        self.solved = false;
    }

    /// The solved balance beside the last evaluation, which is one at the
    /// solution, or `None` where either is missing. Each is given once.
    #[inline]
    pub fn take_solved_charges(&mut self) -> Option<SolvedCharges<'_>> {
        if !(std::mem::take(&mut self.solved) & std::mem::take(&mut self.loaded)) {
            return None;
        }
        let (first, second) = self.cells.split_at(self.cells.len() / 2);
        let (load, solved) = if self.load == 0 {
            (first, second)
        } else {
            (second, first)
        };
        let (evaluated, load) = load.split_at(self.charges);
        let (loaded, solved) = solved.split_at(self.charges);
        let (from, partials) = solved.split_at(self.unknowns);
        Some(SolvedCharges {
            evaluated,
            at: &load[..self.unknowns],
            loaded,
            from,
            partials,
        })
    }

    /// Give `settle` what each charge held in the solved balance over the one
    /// evaluated at the solution. `places` names the charge and the unknown
    /// of each derivative in the record, ascending by charge; the place after
    /// the last unknown is the displacement of a `$limit`, which the balance
    /// takes back out. A charge without a derivative is left alone.
    pub fn settle_places(&mut self, places: &[(u16, u16)], mut settle: impl FnMut(usize, f64)) {
        let Some(solved) = self.take_solved_charges() else {
            return;
        };
        let mut places = std::iter::zip(places, solved.partials).peekable();
        while let Some(&(&(charge, _), _)) = places.peek() {
            let mut change = 0.0;
            while let Some((&(_, unknown), partial)) = places.next_if(|((at, _), _)| *at == charge)
            {
                let unknown = usize::from(unknown);
                change += match solved.at.get(unknown) {
                    Some(at) => partial * (at - solved.from[unknown]),
                    None => -partial,
                };
            }
            let charge = usize::from(charge);
            if let Some(excess) = solved.excess(charge, change) {
                settle(charge, excess);
            }
        }
    }
}

impl SolvedCharges<'_> {
    /// How far the solution moved each unknown from where the balance was
    /// loaded.
    #[inline]
    pub fn moved(&self) -> impl Iterator<Item = f64> + '_ {
        std::iter::zip(self.at, self.from).map(|(at, from)| at - from)
    }

    /// What the balance's charge `index` has over the charge evaluated at the
    /// solution, given `change`, the change its derivatives make of it over
    /// the move. Nothing where a derivative or a charge is missing, which
    /// makes one of them NaN.
    #[inline]
    pub fn excess(&self, index: usize, change: f64) -> Option<f64> {
        let excess = self.loaded[index] + change - self.evaluated[index];
        excess.is_finite().then_some(excess)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(balance: &mut ChargeBalance, x: f64) {
        balance.begin_load(1, 1, 1);
        balance.partials_mut()[0] = 2.0 * x;
        balance.finish_load([x * x].into_iter(), [x].into_iter());
    }

    fn excess(balance: &mut ChargeBalance) -> Option<f64> {
        let solved = balance.take_solved_charges()?;
        let moved = solved.moved().next()?;
        solved.excess(0, solved.partials[0] * moved)
    }

    #[test]
    fn the_last_load_is_found_before_and_after_its_solve() {
        let mut balance = ChargeBalance::default();
        assert_eq!(balance.last_load(), (&[][..], &[][..]));
        for x in [3.0, 4.0] {
            load(&mut balance, x);
            assert_eq!(balance.last_load(), (&[x][..], &[2.0 * x][..]));
            balance.hold_solved_load();
            assert_eq!(balance.last_load(), (&[x][..], &[2.0 * x][..]));
        }
    }

    #[test]
    fn the_solved_charge_is_the_tangent_of_the_load_that_was_solved() {
        let mut balance = ChargeBalance::default();
        load(&mut balance, 3.0);
        balance.hold_solved_load();
        // Probes between the solve and the acceptance replace the last
        // evaluation, never the solved one.
        load(&mut balance, 7.0);
        load(&mut balance, 3.5);
        // 9 + 6·0.5 − 12.25
        assert_eq!(excess(&mut balance), Some(-0.25));
        load(&mut balance, 3.5);
        assert_eq!(excess(&mut balance), None, "a solve serves one acceptance");
    }

    #[test]
    fn each_charge_is_settled_along_its_own_places() {
        // Two unknowns; charge 0 = 2x + xy, charge 1 is of nothing, charge 2
        // = y² with a limiter that moved its derivative's part by 0.5.
        let places = [(0, 0), (0, 1), (2, 1), (2, 2)];
        let mut balance = ChargeBalance::default();
        balance.record_load(
            true,
            &[3.0, 5.0, 1.0],
            &[true; 3],
            &[3.0, 1.0, 2.0, 0.5],
            &[1.0, 1.0],
        );
        balance.hold_solved_load();
        balance.record_load(
            true,
            &[4.375, 6.0, 1.5625],
            &[true; 3],
            &[0.0; 4],
            &[1.25, 1.25],
        );
        let mut settled = Vec::new();
        balance.settle_places(&places, |charge, excess| settled.push((charge, excess)));
        // 3 + 3/4 + 1/4 − 4.375 and 1 + 2/4 − 0.5 − 1.5625
        assert_eq!(settled, [(0, -0.375), (2, -0.5625)]);
    }

    #[test]
    fn a_copy_keeps_both_loads_and_a_new_attempt_forgets_the_solved_one() {
        let mut balance = ChargeBalance::default();
        load(&mut balance, 1.0);
        let mut copy = balance.clone();
        copy.hold_solved_load();
        load(&mut copy, 1.5);
        assert_eq!(excess(&mut copy), Some(-0.25));
        balance.hold_solved_load();
        let mut copy = balance.clone();
        load(&mut copy, 1.5);
        assert_eq!(excess(&mut copy), Some(-0.25));
        balance.forget_solved_load();
        load(&mut balance, 1.5);
        assert_eq!(excess(&mut balance), None);
    }
}
