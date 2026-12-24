//! Refactorization and solution of a small system by lists of single steps.
//!
//! A circuit of ten unknowns has two to five entries in a column of its
//! factors. The loops of [`super::KluSolver`] then turn two or three times
//! each, and starting and leaving them costs more than the arithmetic inside.
//! Here every multiply-add of a pattern is listed once, with the positions it
//! reads and writes, and a replay runs down a few lists instead.
//!
//! The arithmetic is that of the column loop, the same products and
//! differences in the same order, so the factors and the solution are its own
//! to the last bit. What is left out is every verdict: a replay either
//! completes with factors the column loop would have accepted, or declines
//! and leaves that loop to find out what is wrong.

use super::supernodes::{Pattern, larger};
use super::{CANCELLED_PIVOT_RATIO, reserve_for, resize_fallible};
use crate::{SolverError, Value};

/// The row of the work vector that holds zero, for an entry that only the
/// elimination fills.
const EMPTY: u8 = u8::MAX;

/// A byte numbers this many unknowns and leaves [`EMPTY`] free.
pub(super) const MOST_UNKNOWNS: usize = EMPTY as usize;

/// A vector by pivot position. A byte always indexes it, so no access needs a
/// bounds check. Aligned so that no value read or written at once straddles
/// two cache lines, wherever the fields around it end.
#[derive(Debug)]
#[repr(align(64))]
struct Positions<T>([T; 256]);

/// The value of a matrix entry as it stands, or over its column's pivot.
#[derive(Debug, Clone, Copy)]
struct Taken {
    value: u32,
    slot: u32,
    column: u8,
}

/// `work[target] = work[from] - work[by] * l[factor]`.
#[derive(Debug, Clone, Copy)]
struct Update {
    target: u8,
    from: u8,
    by: u8,
    factor: u32,
}

/// A column that others update. Its entries and updates are the ones after
/// the previous such column's.
#[derive(Debug, Clone, Copy)]
struct Column {
    column: u8,
    entries_end: u32,
    updates_end: u32,
    /// The slots of U above the diagonal, which is the next one.
    u: (u32, u32),
    l: (u32, u32),
}

/// The steps of one pattern of factors.
#[derive(Debug)]
pub(super) struct Steps {
    /// The original row and column of every pivot.
    pivots: Vec<(u8, u8)>,
    /// The pivots of the columns no other column updates. Their factors are
    /// matrix entries, scaled or not, and need no work vector.
    lone_pivots: Vec<Taken>,
    lone_u: Vec<Taken>,
    lone_l: Vec<Taken>,
    /// The work row and the matrix value of the other columns' entries.
    entries: Vec<(u8, u32)>,
    updates: Vec<Update>,
    columns: Vec<Column>,
    /// The row and the column of every entry of L, and the slot, row and
    /// column of those of U above the diagonal from the last column back.
    forward: Vec<(u8, u8)>,
    /// The row of every entry of U.
    u_rows: Vec<u8>,
    backward: Vec<(u32, u8, u8)>,
    /// The original row and the pivot column of every matrix value.
    positions: Vec<(u8, u8)>,
    work: Positions<Value>,
    /// Each equation's residual, and the sum of its terms' magnitudes.
    sums: Positions<[Value; 2]>,
}

/// The factors a replay writes, as [`super::KluSolver`] stores them.
pub(super) struct Factors<'a> {
    pub l: &'a mut [Value],
    pub u: &'a mut [Value],
    pub reciprocals: &'a mut [Value],
}

/// `product`, or zero where `factor` is: a step whose factor is zero leaves
/// its target alone, the sign of a zero included.
#[inline(always)]
fn unless_zero(factor: Value, product: Value) -> Value {
    let kept = if factor != 0.0 { u64::MAX } else { 0 };
    Value::from_bits(product.to_bits() & kept)
}

/// `list[index]`, unchecked.
///
/// # Safety
///
/// The index must be within the list.
#[inline(always)]
unsafe fn at<T: Copy>(list: &[T], index: u32) -> T {
    debug_assert!((index as usize) < list.len());
    // SAFETY: as the caller promises.
    unsafe { *list.get_unchecked(index as usize) }
}

/// `list[index] = value`, unchecked.
///
/// # Safety
///
/// The index must be within the list.
#[inline(always)]
unsafe fn put(list: &mut [Value], index: u32, value: Value) {
    debug_assert!((index as usize) < list.len());
    // SAFETY: as the caller promises.
    unsafe { *list.get_unchecked_mut(index as usize) = value };
}

impl Steps {
    /// The steps of a pattern whose matrix values lie on `rows` and whose
    /// pivots on those of `row_perm`, unless a byte cannot number its
    /// unknowns.
    pub(super) fn new(
        pattern: &Pattern<'_>,
        rows: &[u32],
        row_perm: &[u32],
    ) -> Result<Option<Box<Self>>, SolverError> {
        let n = pattern.col_perm.len();
        let entries = [rows.len(), pattern.l_rows.len(), pattern.u_rows.len()];
        if n > MOST_UNKNOWNS || entries.iter().any(|&len| u32::try_from(len).is_err()) {
            return Ok(None);
        }
        let mut steps = Box::new(Self {
            pivots: Vec::new(),
            lone_pivots: Vec::new(),
            lone_u: Vec::new(),
            lone_l: Vec::new(),
            entries: Vec::new(),
            updates: Vec::new(),
            columns: Vec::new(),
            forward: Vec::new(),
            u_rows: Vec::new(),
            backward: Vec::new(),
            positions: Vec::new(),
            work: Positions([0.0; 256]),
            sums: Positions([[0.0; 2]; 256]),
        });
        let seats = row_perm.iter().zip(pattern.col_perm);
        if row_perm.len() != n || !seats.clone().all(|(&row, &col)| row.max(col) < n as u32) {
            return Ok(None);
        }
        reserve_for(&mut steps.pivots, n)?;
        (steps.pivots).extend(seats.map(|(&row, &col)| (row as u8, col as u8)));
        resize_fallible(&mut steps.positions, rows.len(), (0, 0))?;
        reserve_for(&mut steps.u_rows, pattern.u_rows.len())?;
        (steps.u_rows).extend(pattern.u_rows.iter().map(|&row| row as u8));
        for j in 0..n {
            if !steps.list_column(pattern, rows, j)? {
                return Ok(None);
            }
        }
        reserve_for(&mut steps.backward, pattern.u_rows.len() - n)?;
        for j in (0..n).rev() {
            (steps.backward).extend(
                (pattern.u_span(j)).map(|slot| (slot as u32, pattern.u_rows[slot] as u8, j as u8)),
            );
        }
        Ok(Some(steps))
    }

    /// False where the column holds an entry that neither the matrix nor an
    /// update gives a value.
    fn list_column(
        &mut self,
        pattern: &Pattern<'_>,
        rows: &[u32],
        j: usize,
    ) -> Result<bool, SolverError> {
        let column = j as u8;
        let (above, below) = (pattern.u_span(j), pattern.l_span(j));
        // The matrix value on each row of the column.
        let mut value_on = [None; 256];
        for value in pattern.a_span(j) {
            value_on[pattern.scatter[value] as usize] = Some(value as u32);
            self.positions[value] = (rows[value] as u8, column);
        }
        reserve_for(&mut self.forward, below.len())?;
        (self.forward).extend(
            below
                .clone()
                .map(|slot| (pattern.l_rows[slot] as u8, column)),
        );

        let sources = || pattern.u_rows[above.clone()].iter().map(|&k| k as usize);
        let mut given = value_on.map(|value| value.is_some());
        let first_update = self.updates.len();
        for k in sources() {
            reserve_for(&mut self.updates, pattern.l_span(k).len())?;
            for factor in pattern.l_span(k) {
                let target = pattern.l_rows[factor] as u8;
                let met = std::mem::replace(&mut given[usize::from(target)], true);
                self.updates.push(Update {
                    target,
                    from: if met { target } else { EMPTY },
                    by: k as u8,
                    factor: factor as u32,
                });
            }
        }
        let mut held =
            (pattern.u_rows[above.start..=above.end].iter()).chain(&pattern.l_rows[below.clone()]);
        if !held.all(|&row| given[row as usize]) {
            return Ok(false);
        }

        if self.updates.len() == first_update {
            let taken = |slot: usize, row: u32| {
                value_on[row as usize].map(|value| Taken {
                    value,
                    slot: slot as u32,
                    column,
                })
            };
            self.lone_pivots.extend(taken(above.end, j as u32));
            reserve_for(&mut self.lone_u, above.len())?;
            (self.lone_u).extend(above.filter_map(|slot| taken(slot, pattern.u_rows[slot])));
            reserve_for(&mut self.lone_l, below.len())?;
            (self.lone_l).extend(below.filter_map(|slot| taken(slot, pattern.l_rows[slot])));
            return Ok(true);
        }

        reserve_for(&mut self.entries, pattern.a_span(j).len())?;
        (self.entries)
            .extend((pattern.a_span(j)).map(|value| (pattern.scatter[value] as u8, value as u32)));
        self.columns.push(Column {
            column,
            entries_end: self.entries.len() as u32,
            updates_end: self.updates.len() as u32,
            u: (above.start as u32, above.end as u32),
            l: (below.start as u32, below.end as u32),
        });
        Ok(true)
    }

    /// Factor `values` with the pivots of the pattern, and return the
    /// smallest and the largest of them. `None` where the column loop would
    /// refuse the factors, finds that a pivot lost its digits or that its
    /// reciprocal overflows, and where that is too close to say; the factors
    /// are then neither the old ones nor the new.
    pub(super) fn refactor(
        &mut self,
        values: &[Value],
        factors: Factors<'_>,
        pivot_alarm: Value,
    ) -> Option<(Value, Value)> {
        let Factors { l, u, reciprocals } = factors;
        // The lengths the steps were listed for, so that their positions need
        // no check of their own. Those would take a sixth of the time.
        if values.len() != self.positions.len()
            || l.len() != self.forward.len()
            || u.len() != self.u_rows.len()
            || reciprocals.len() != self.pivots.len()
        {
            return None;
        }
        let work = &mut self.work.0;
        // An entry of L is its value over the pivot, so its size says whether
        // the pivot is too small beside it, once a tenth is left for the
        // rounding of both. In a lone column these entries are the matrix's,
        // so the same holds for the digits its pivot has lost.
        let limit = 0.9 / larger(CANCELLED_PIVOT_RATIO, pivot_alarm);
        let (mut smallest, mut largest) = (Value::INFINITY, 0.0);
        // An entry that leaves the finite range never comes back, so each is
        // looked at once, where it is stored.
        let mut sound = true;
        let mut invert = |pivot: Value| {
            let magnitude = pivot.abs();
            smallest = if magnitude < smallest {
                magnitude
            } else {
                smallest
            };
            largest = larger(largest, magnitude);
            let bound = limit * magnitude;
            let bound = if bound < Value::MAX {
                bound
            } else {
                Value::MAX
            };
            (1.0 / pivot, bound)
        };

        let (mut entry, mut update) = (0, 0);
        // SAFETY: `Self::new` met every position listed here in a pattern of
        // the lengths compared above.
        unsafe {
            for pivot in &self.lone_pivots {
                let value = at(values, pivot.value);
                put(u, pivot.slot, value);
                sound &= value.abs() <= Value::MAX;
                let (reciprocal, bound) = invert(value);
                put(reciprocals, pivot.column.into(), reciprocal);
                work[usize::from(pivot.column)] = bound;
            }
            for entry in &self.lone_u {
                let value = at(values, entry.value);
                put(u, entry.slot, value);
                sound &= value.abs() <= work[usize::from(entry.column)];
            }
            for entry in &self.lone_l {
                let value = at(values, entry.value) * at(reciprocals, entry.column.into());
                put(l, entry.slot, value);
                sound &= value.abs() <= limit;
            }

            for column in &self.columns {
                let mut input_max = 0.0;
                for index in entry..column.entries_end {
                    let (row, value) = at(&self.entries, index);
                    let value = at(values, value);
                    work[usize::from(row)] = value;
                    input_max = larger(input_max, value.abs());
                }
                entry = column.entries_end;
                for index in update..column.updates_end {
                    let step = at(&self.updates, index);
                    let by = work[usize::from(step.by)];
                    let product = unless_zero(by, by * at(l, step.factor));
                    work[usize::from(step.target)] = work[usize::from(step.from)] - product;
                }
                update = column.updates_end;

                let pivot = work[usize::from(column.column)];
                let (reciprocal, bound) = invert(pivot);
                put(u, column.u.1, pivot);
                put(reciprocals, column.column.into(), reciprocal);
                sound &= pivot.abs() <= Value::MAX;
                sound &= pivot.abs() >= CANCELLED_PIVOT_RATIO * input_max;
                for slot in column.u.0..column.u.1 {
                    let value = work[usize::from(at(&self.u_rows, slot))];
                    put(u, slot, value);
                    sound &= value.abs() <= bound;
                }
                for slot in column.l.0..column.l.1 {
                    let value = work[usize::from(at(&self.forward, slot).0)] * reciprocal;
                    put(l, slot, value);
                    sound &= value.abs() <= limit;
                }
            }
        }
        // The reciprocal of a subnormal pivot can overflow.
        (sound && smallest >= Value::MIN_POSITIVE).then_some((smallest, largest))
    }

    /// Solve `A x = b` with factors of the pattern, whose rows are not scaled
    /// and whose reciprocals are finite. False, with `out` as it was, where
    /// the solution leaves the finite range.
    pub(super) fn solve(
        &mut self,
        b: &[Value],
        (l, u, reciprocals): (&[Value], &[Value], &[Value]),
        out: &mut Vec<Value>,
    ) -> Result<bool, SolverError> {
        if [b.len(), reciprocals.len()] != [self.pivots.len(); 2]
            || l.len() != self.forward.len()
            || u.len() != self.u_rows.len()
        {
            return Ok(false);
        }
        let work = &mut self.work.0;
        // SAFETY: `Self::new` found the pivots below the number of unknowns
        // and met the other positions in a pattern of these lengths.
        unsafe {
            for (unknown, &(row, _)) in work.iter_mut().zip(&self.pivots) {
                *unknown = at(b, row.into());
            }
            for (&(row, column), &factor) in self.forward.iter().zip(l) {
                let by = work[usize::from(column)];
                work[usize::from(row)] -= unless_zero(by, by * factor);
            }
            for &(slot, row, column) in &self.backward {
                let by = work[usize::from(column)] * at(reciprocals, column.into());
                work[usize::from(row)] -= unless_zero(by, by * at(u, slot));
            }
        }
        // Adds zero for a finite unknown and not a number for any other.
        let mut poison = 0.0;
        let unknowns = &mut work[..reciprocals.len()];
        for (unknown, reciprocal) in unknowns.iter_mut().zip(reciprocals) {
            *unknown *= reciprocal;
            poison += *unknown * 0.0;
        }
        if poison != 0.0 || poison.is_nan() {
            return Ok(false);
        }
        resize_fallible(out, unknowns.len(), 0.0)?;
        for (&(_, column), &unknown) in self.pivots.iter().zip(unknowns.iter()) {
            // SAFETY: as above, and `out` has one place for every unknown.
            unsafe { put(out, column.into(), unknown) };
        }
        Ok(true)
    }

    /// Whether every equation of `values * x = b` holds for the solution
    /// [`Self::solve`] just found to within `limit` of the sum of its terms'
    /// magnitudes, that sum being finite.
    pub(super) fn leaves_within(&mut self, values: &[Value], b: &[Value], limit: Value) -> bool {
        let (work, sums) = (&self.work.0, &mut self.sums.0);
        for (sum, &b) in sums.iter_mut().zip(b) {
            *sum = [b, b.abs()];
        }
        for (&(row, column), &value) in self.positions.iter().zip(values) {
            let term = value * work[usize::from(column)];
            let sum = &mut sums[usize::from(row)];
            sum[0] -= term;
            sum[1] += term.abs();
        }
        (sums.iter().zip(b)).fold(true, |within, (&[residual, magnitude], _)| {
            within & (magnitude <= Value::MAX) & (residual.abs() <= limit * magnitude)
        })
    }
}
