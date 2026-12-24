//! Block elimination for factors with heavy fill.
//!
//! The column loop of [`super::KluSolver`] applies one source column to one
//! target column at a time, through an index per entry. Where elimination has
//! filled the factors in, neighbouring columns of L share their rows, and most
//! of that work repeats the same indices. A *supernode* is a run of pivot
//! columns whose L columns hold the same rows below the run. Its values are
//! kept here a second time as a dense panel, and up to [`LANES`] neighbouring
//! target columns of one supernode are eliminated together, one lane each, by
//! whole source supernodes.
//!
//! Every lane does the arithmetic of the column loop over its own column with
//! the sources taken in ascending pivot order: the same products and the same
//! differences in the same order, never a fused multiply-add. The factors are
//! therefore the same on every processor, and equal to those of the column
//! loop over sorted sources (a zero may differ in sign, because a lane
//! subtracts the zero products the column loop skips).

use super::subtrees::{Factors, Shared};
use super::{CANCELLED_PIVOT_RATIO, reserve_for, resize_fallible};
use crate::{SolverError, Value};

/// Target columns eliminated together.
pub(super) const LANES: usize = 4;
/// Panel rows updated together, so that their dependent subtractions overlap.
const ROWS: usize = 4;
/// Blocks pay for their bookkeeping from this many multiply-adds per stored
/// factor entry; below it the column loop is faster.
const MULTIPLY_ADDS_PER_ENTRY: usize = 10;
pub(super) const NO_SLOT: u32 = u32::MAX;

pub(super) type Lanes = [Value; LANES];

/// The frozen pattern of a factorization, in pivot positions.
#[derive(Clone, Copy)]
pub(super) struct Pattern<'a> {
    pub a_col_ptr: &'a [usize],
    pub col_perm: &'a [u32],
    pub scatter: &'a [u32],
    pub l_col_ptr: &'a [usize],
    pub l_rows: &'a [u32],
    pub u_col_ptr: &'a [usize],
    pub u_rows: &'a [u32],
}

impl Pattern<'_> {
    pub(super) fn l_span(&self, column: usize) -> std::ops::Range<usize> {
        self.l_col_ptr[column]..self.l_col_ptr[column + 1]
    }

    /// The slots of a column of U above its diagonal.
    pub(super) fn u_span(&self, column: usize) -> std::ops::Range<usize> {
        self.u_col_ptr[column]..self.u_col_ptr[column + 1] - 1
    }

    /// The matrix values of a pivot column.
    pub(super) fn a_span(&self, column: usize) -> std::ops::Range<usize> {
        let original = self.col_perm[column] as usize;
        self.a_col_ptr[original]..self.a_col_ptr[original + 1]
    }
}

/// A run of columns whose L columns hold the same rows below the run.
#[derive(Debug, Clone, Copy)]
struct Supernode {
    first: u32,
    width: u32,
    /// Range in [`Blocks::rows`]: the run's own rows, then the rows below it
    /// in ascending order.
    rows: (u32, u32),
    /// Start in [`Blocks::panel`] of the row-major values, `width` per row.
    panel: usize,
}

/// Up to [`LANES`] consecutive target columns of one supernode.
#[derive(Debug, Clone, Copy)]
pub(super) struct Block {
    pub first: u32,
    pub width: u32,
    /// Range in [`Blocks::updates`] of the sources taken before its pivots.
    pub updates: (u32, u32),
}

/// Consecutive source columns of one supernode.
#[derive(Debug, Clone, Copy)]
struct Update {
    first: u32,
    width: u32,
    /// Start in [`Blocks::u_slots`], one entry per source column.
    u_slots: u32,
}

/// What a refactorization measured of its pivots.
#[derive(Debug, Clone, Copy)]
pub(super) struct Pivots {
    pub min_abs: Value,
    pub max_abs: Value,
    pub lost_digits: bool,
    pub finite_reciprocals: bool,
}

impl Default for Pivots {
    fn default() -> Self {
        Self {
            min_abs: Value::INFINITY,
            max_abs: 0.0,
            lost_digits: false,
            finite_reciprocals: true,
        }
    }
}

impl Pivots {
    pub(super) fn merge(&mut self, other: &Self) {
        self.min_abs = self.min_abs.min(other.min_abs);
        self.max_abs = self.max_abs.max(other.max_abs);
        self.lost_digits |= other.lost_digits;
        self.finite_reciprocals &= other.finite_reciprocals;
    }

    #[inline(always)]
    pub(super) fn record(&mut self, pivot: Value, reciprocal: Value, input_max: Value) {
        let magnitude = pivot.abs();
        self.min_abs = self.min_abs.min(magnitude);
        self.max_abs = self.max_abs.max(magnitude);
        self.lost_digits |= magnitude < CANCELLED_PIVOT_RATIO * input_max;
        self.finite_reciprocals &= reciprocal.is_finite();
    }
}

/// The largest magnitudes a block's columns have shown, before and during
/// elimination.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Largest {
    pub input: Lanes,
    pub reached: Lanes,
}

impl Largest {
    #[inline(always)]
    pub(super) fn merge(&mut self, other: &Self) {
        for lane in 0..LANES {
            self.input[lane] = larger(self.input[lane], other.input[lane]);
            self.reached[lane] = larger(self.reached[lane], other.reached[lane]);
        }
    }
}

/// A set of columns eliminated in blocks. Local rows number the set's own
/// columns in ascending order, then whatever other rows they reach.
#[derive(Debug, Default)]
pub(super) struct Blocks {
    supernodes: Vec<Supernode>,
    supernode_of: Vec<u32>,
    rows: Vec<u32>,
    panel: Vec<Value>,
    /// Where each column's entries begin in `l_rows` and `panel_slot`.
    l_start: Vec<u32>,
    /// Local row and panel position of every L entry of the set.
    l_rows: Vec<u32>,
    panel_slot: Vec<u32>,
    pub blocks: Vec<Block>,
    updates: Vec<Update>,
    /// Where each lane stores a source column's U value.
    u_slots: Vec<[u32; LANES]>,
    /// The same for a column's own row, in the later lanes of its block.
    across: Vec<[u32; LANES]>,
    /// Lane slots by source column while updates are listed.
    slot_of: Vec<[u32; LANES]>,
    widest: usize,
}

/// Whether the factors are filled in enough for blocks to pay.
pub(super) fn blocks_pay(l_col_ptr: &[usize], u_col_ptr: &[usize], u_rows: &[u32]) -> bool {
    let entries = l_col_ptr.last().copied().unwrap_or(0) + u_rows.len();
    let enough = entries.saturating_mul(MULTIPLY_ADDS_PER_ENTRY);
    let mut multiply_adds = 0usize;
    for span in u_col_ptr.windows(2) {
        for &k in &u_rows[span[0]..span[1].saturating_sub(1)] {
            let k = k as usize;
            multiply_adds += l_col_ptr[k + 1] - l_col_ptr[k];
        }
        if multiply_adds > enough {
            return true;
        }
    }
    false
}

pub(super) fn narrow(value: usize) -> Result<u32, SolverError> {
    u32::try_from(value)
        .ok()
        .filter(|&value| value != NO_SLOT)
        .ok_or(SolverError::OutOfMemory)
}

impl Blocks {
    /// Group `columns`; `place` gives the local row of every pivot position
    /// they reach, of which there are `size`.
    pub(super) fn new(
        pattern: &Pattern<'_>,
        columns: &[u32],
        place: &[u32],
        size: usize,
    ) -> Result<Self, SolverError> {
        let mut blocks = Self::default();
        blocks.group_columns(pattern, columns, place, size)?;
        blocks.widest = (blocks.supernodes.iter())
            .map(|supernode| supernode.width as usize)
            .max()
            .unwrap_or(0);
        resize_fallible(&mut blocks.slot_of, columns.len(), [NO_SLOT; LANES])?;
        resize_fallible(&mut blocks.across, columns.len(), [NO_SLOT; LANES])?;
        let mut first = 0;
        while first < columns.len() {
            let home = blocks.supernodes[blocks.supernode_of[first] as usize];
            let left = (home.first + home.width) as usize - first;
            let width = left.min(LANES);
            reserve_for(&mut blocks.blocks, 1)?;
            blocks.blocks.push(Block {
                first: first as u32,
                width: width as u32,
                updates: (0, 0),
            });
            for lane in 1..width {
                for slot in pattern.u_span(columns[first + lane] as usize) {
                    let source = place[pattern.u_rows[slot] as usize] as usize;
                    if (first..first + lane).contains(&source) {
                        blocks.across[source][lane] = narrow(slot)?;
                    }
                }
            }
            first += width;
        }
        Ok(blocks)
    }

    fn group_columns(
        &mut self,
        pattern: &Pattern<'_>,
        columns: &[u32],
        place: &[u32],
        size: usize,
    ) -> Result<(), SolverError> {
        for &column in columns {
            self.l_start.push(narrow(self.l_rows.len())?);
            let rows = &pattern.l_rows[pattern.l_span(column as usize)];
            reserve_for(&mut self.l_rows, rows.len())?;
            self.l_rows
                .extend(rows.iter().map(|&row| place[row as usize]));
        }
        self.l_start.push(narrow(self.l_rows.len())?);
        let l_rows = self.l_rows.as_slice();
        let l_start = self.l_start.as_slice();
        let span = |k: usize| l_start[k] as usize..l_start[k + 1] as usize;

        let n = columns.len();
        let mut seen = Vec::new();
        resize_fallible(&mut seen, size, NO_SLOT)?;
        // Column `k` joins the run of `k + 1` when its rows are that column's
        // rows and `k + 1` itself.
        let mut joins_next = Vec::new();
        resize_fallible(&mut joins_next, n, false)?;
        for (k, joins) in joins_next.iter_mut().enumerate().take(n.saturating_sub(1)) {
            let (this, next) = (&l_rows[span(k)], &l_rows[span(k + 1)]);
            if this.len() != next.len() + 1 {
                continue;
            }
            for &row in next {
                seen[row as usize] = k as u32;
            }
            seen[k + 1] = k as u32;
            *joins = this.iter().all(|&row| seen[row as usize] == k as u32);
        }

        let mut local = seen;
        reserve_for(&mut self.supernode_of, n)?;
        resize_fallible(&mut self.panel_slot, l_rows.len(), 0)?;
        let mut panel_len = 0usize;
        let mut first = 0;
        while first < n {
            let mut last = first;
            while joins_next[last] {
                last += 1;
            }
            let width = last - first + 1;
            let rows_begin = self.rows.len();
            reserve_for(&mut self.rows, width + span(last).len())?;
            self.rows.extend((first..=last).map(|row| row as u32));
            self.rows.extend_from_slice(&l_rows[span(last)]);
            self.rows[rows_begin + width..].sort_unstable();
            for (position, &row) in self.rows[rows_begin..].iter().enumerate() {
                local[row as usize] = position as u32;
            }
            for k in first..=last {
                for entry in span(k) {
                    let row = local[l_rows[entry] as usize] as usize;
                    self.panel_slot[entry] = narrow(panel_len + row * width + (k - first))?;
                }
            }
            self.supernode_of
                .extend(std::iter::repeat_n(self.supernodes.len() as u32, width));
            reserve_for(&mut self.supernodes, 1)?;
            self.supernodes.push(Supernode {
                first: first as u32,
                width: width as u32,
                rows: (narrow(rows_begin)?, narrow(self.rows.len())?),
                panel: panel_len,
            });
            panel_len += (self.rows.len() - rows_begin) * width;
            first = last + 1;
        }
        resize_fallible(&mut self.panel, panel_len, 0.0)
    }

    /// Rows a pass over the set's widest supernode solves for.
    pub(super) fn widest(&self) -> usize {
        self.widest
    }

    pub(super) fn supernode_of(&self, column: usize) -> u32 {
        self.supernode_of[column]
    }

    /// Note that lane `lane` of the block being listed takes `source`, whose
    /// U value goes to `slot`. True when it is the block's first lane to.
    pub(super) fn note_source(&mut self, source: usize, lane: usize, slot: u32) -> bool {
        let slots = &mut self.slot_of[source];
        let new = *slots == [NO_SLOT; LANES];
        slots[lane] = slot;
        new
    }

    /// The updates by the noted `sources`, given in ascending order, and
    /// their multiply-adds.
    pub(super) fn list_updates(
        &mut self,
        sources: &[u32],
    ) -> Result<((u32, u32), usize), SolverError> {
        let begin = narrow(self.updates.len())?;
        let mut multiply_adds = 0;
        let mut at = 0;
        while at < sources.len() {
            let first = sources[at] as usize;
            let supernode = self.supernode_of[first];
            let mut width = 1;
            while sources.get(at + width).is_some_and(|&next| {
                next as usize == first + width && self.supernode_of[next as usize] == supernode
            }) {
                width += 1;
            }
            let u_slots = narrow(self.u_slots.len())?;
            reserve_for(&mut self.u_slots, width)?;
            for slots in &mut self.slot_of[first..first + width] {
                self.u_slots
                    .push(std::mem::replace(slots, [NO_SLOT; LANES]));
            }
            reserve_for(&mut self.updates, 1)?;
            self.updates.push(Update {
                first: first as u32,
                width: width as u32,
                u_slots,
            });
            let supernode = self.supernodes[supernode as usize];
            let rows = (supernode.rows.1 - supernode.rows.0) as usize;
            multiply_adds += rows * width * LANES;
            at += width;
        }
        Ok(((begin, narrow(self.updates.len())?), multiply_adds))
    }

    /// The local rows below a source column's supernode.
    pub(super) fn rows_below(&self, source: usize) -> &[u32] {
        let supernode = self.supernodes[self.supernode_of[source] as usize];
        &self.rows[(supernode.rows.0 + supernode.width) as usize..supernode.rows.1 as usize]
    }

    /// Eliminate the source columns of `updates` from every lane of `work`.
    /// False when a U value is not finite.
    ///
    /// # Safety
    /// No other thread reaches the U values of the updates' slots.
    #[inline(always)]
    pub(super) unsafe fn apply(
        &self,
        updates: (u32, u32),
        work: &mut [Lanes],
        solved: &mut [Lanes],
        u_vals: &Shared<'_, Value>,
        reached: &mut Lanes,
    ) -> bool {
        let mut finite = true;
        for &update in &self.updates[updates.0 as usize..updates.1 as usize] {
            // SAFETY: the caller's.
            finite &= unsafe { self.apply_one(update, work, solved, u_vals, reached) };
        }
        finite
    }

    /// # Safety
    /// As [`Self::apply`].
    #[inline(always)]
    unsafe fn apply_one(
        &self,
        update: Update,
        work: &mut [Lanes],
        solved: &mut [Lanes],
        u_vals: &Shared<'_, Value>,
        reached: &mut Lanes,
    ) -> bool {
        let (first, width) = (update.first as usize, update.width as usize);
        let supernode = self.supernodes[self.supernode_of[first] as usize];
        let stride = supernode.width as usize;
        let offset = first - supernode.first as usize;
        let rows = &self.rows[supernode.rows.0 as usize..supernode.rows.1 as usize];
        let panel = &self.panel[supernode.panel..supernode.panel + rows.len() * stride];
        let solved = &mut solved[..width];
        let slots = &self.u_slots[update.u_slots as usize..][..width];
        // A slice held here stays in registers across the stores below.
        let work = &mut *work;

        // The run's own rows: each takes the columns before it, and is then
        // final in U. The sum of `value * 0.0` stays zero only while every
        // value is finite.
        let mut poison = [0.0; LANES];
        for (column, slots) in slots.iter().enumerate() {
            let row = &panel[(offset + column) * stride + offset..][..column];
            let mut value = std::mem::replace(&mut work[first + column], [0.0; LANES]);
            for (&l, u) in row.iter().zip(&*solved) {
                subtract_product(&mut value, l, u);
            }
            for lane in 0..LANES {
                poison[lane] += value[lane] * 0.0;
                reached[lane] = larger(reached[lane], value[lane].abs());
            }
            for (&slot, &value) in slots.iter().zip(&value) {
                if slot != NO_SLOT {
                    // SAFETY: the caller keeps other threads off the slot.
                    unsafe { u_vals.set(slot as usize, value) };
                }
            }
            solved[column] = value;
        }
        let finite = poison.iter().sum::<Value>() == 0.0;

        // Every row after it takes the whole run.
        let solved = &*solved;
        let after = offset + width;
        if let [u] = solved {
            for (&row, block) in rows[after..]
                .iter()
                .zip(panel[after * stride..].chunks_exact(stride))
            {
                subtract_product(&mut work[row as usize], block[offset], u);
            }
            return finite;
        }
        let mut groups = rows[after..].chunks_exact(ROWS);
        let mut coefficients = panel[after * stride..].chunks_exact(ROWS * stride);
        for (group, block) in groups.by_ref().zip(coefficients.by_ref()) {
            let mut values = [[0.0; LANES]; ROWS];
            for (value, &row) in values.iter_mut().zip(group) {
                *value = work[row as usize];
            }
            let (a, rest) = block.split_at(stride);
            let (b, rest) = rest.split_at(stride);
            let (c, d) = rest.split_at(stride);
            let (a, b) = (&a[offset..][..width], &b[offset..][..width]);
            let (c, d) = (&c[offset..][..width], &d[offset..][..width]);
            for ((((u, &a), &b), &c), &d) in solved.iter().zip(a).zip(b).zip(c).zip(d) {
                subtract_product(&mut values[0], a, u);
                subtract_product(&mut values[1], b, u);
                subtract_product(&mut values[2], c, u);
                subtract_product(&mut values[3], d, u);
            }
            for (value, &row) in values.iter().zip(group) {
                work[row as usize] = *value;
            }
        }
        for (&row, block) in groups
            .remainder()
            .iter()
            .zip(coefficients.remainder().chunks_exact(stride))
        {
            let mut value = work[row as usize];
            for (&l, u) in block[offset..][..width].iter().zip(solved) {
                subtract_product(&mut value, l, u);
            }
            work[row as usize] = value;
        }
        finite
    }

    /// Pivot the columns of one block, whose lanes hold what is left of them,
    /// and store their L and their part of U.
    ///
    /// # Safety
    /// No other thread reaches the factors of the block's `columns`, given by
    /// pivot position for the whole set.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn pivot(
        &mut self,
        block: Block,
        columns: &[u32],
        pattern: &Pattern<'_>,
        factors: &Factors<'_>,
        pivot_alarm: Value,
        largest: &Largest,
        work: &mut [Lanes],
        pivots: &mut Pivots,
    ) -> Result<(), SolverError> {
        let (first, width) = (block.first as usize, block.width as usize);
        let mut reached = largest.reached;
        let mut finite = [true; LANES];
        for lane in 0..width {
            let local = first + lane;
            let column = columns[local] as usize;
            let pivot = work[local][lane];
            // The later lanes' U values in this pivot's row.
            let mut across = work[local];
            across[..=lane].fill(0.0);
            for later in lane + 1..width {
                let value = across[later];
                finite[later] &= value.is_finite();
                reached[later] = larger(reached[later], value.abs());
                let slot = self.across[local][later];
                if slot != NO_SLOT {
                    // SAFETY: the slot is one of the block's own columns'.
                    unsafe { factors.u_vals.set(slot as usize, value) };
                }
            }
            let reciprocal = 1.0 / pivot;
            let own = self.l_start[local] as usize..self.l_start[local + 1] as usize;
            // SAFETY: the values are the block's own column's.
            let l_vals = unsafe { factors.l_vals.slice_mut(pattern.l_span(column)) };
            let (mut column_max, mut column_finite) = (reached[lane], finite[lane]);
            for ((&row, l), &slot) in self.l_rows[own.clone()]
                .iter()
                .zip(l_vals)
                .zip(&self.panel_slot[own])
            {
                let target = &mut work[row as usize];
                let value = target[lane];
                column_max = larger(column_max, value.abs());
                let coefficient = if reciprocal.is_finite() {
                    value * reciprocal
                } else {
                    value / pivot
                };
                column_finite &= value.is_finite();
                *l = coefficient;
                self.panel[slot as usize] = coefficient;
                subtract_product(target, coefficient, &across);
            }
            let pivot_abs = pivot.abs();
            if !column_finite || !pivot.is_finite() {
                return Err(SolverError::Overflow);
            }
            if pivot == 0.0 || pivot_abs < pivot_alarm * larger(column_max, pivot_abs) {
                return Err(SolverError::PivotGrowth);
            }
            // SAFETY: both elements are the block's own column's.
            unsafe {
                factors.u_vals.set(pattern.u_span(column).end, pivot);
                factors.u_diag_recip.set(column, reciprocal);
            }
            pivots.record(pivot, reciprocal, largest.input[lane]);
        }
        // The first column's L rows are the block's: its own later pivots and
        // the rows below them.
        work[first] = [0.0; LANES];
        for &row in &self.l_rows[self.l_start[first] as usize..self.l_start[first + 1] as usize] {
            work[row as usize] = [0.0; LANES];
        }
        Ok(())
    }
}

/// One row-scaled matrix entry, refused where scaling lost it.
#[inline(always)]
pub(super) fn scaled_entry(value: Value, scale: Value) -> Result<Value, SolverError> {
    if !value.is_finite() {
        return Err(SolverError::Overflow);
    }
    let scaled = value * scale;
    if !scaled.is_finite() || (scaled == 0.0 && value != 0.0) {
        return Err(SolverError::PivotGrowth);
    }
    Ok(scaled)
}

/// The larger of two magnitudes; `f64::max` without its NaN handling.
#[inline(always)]
pub(super) fn larger(largest: Value, magnitude: Value) -> Value {
    if magnitude > largest {
        magnitude
    } else {
        largest
    }
}

#[inline(always)]
fn subtract_product(target: &mut Lanes, coefficient: Value, source: &Lanes) {
    for (value, &u) in target.iter_mut().zip(source) {
        *value -= coefficient * u;
    }
}
