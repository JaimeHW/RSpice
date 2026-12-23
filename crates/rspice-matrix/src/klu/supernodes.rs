//! Block refactorization of factors with heavy fill.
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

use super::{CANCELLED_PIVOT_RATIO, reserve_for, resize_fallible};
use crate::{SolverError, Value};

/// Target columns eliminated together.
const LANES: usize = 4;
/// Panel rows updated together, so that their dependent subtractions overlap.
const ROWS: usize = 4;
/// Blocks pay for their bookkeeping from this many multiply-adds per stored
/// factor entry; below it the column loop is faster.
const MULTIPLY_ADDS_PER_ENTRY: usize = 10;
const NO_SLOT: u32 = u32::MAX;

type Lanes = [Value; LANES];

/// A run of pivot columns whose L columns hold the same rows below the run.
#[derive(Debug, Clone, Copy)]
struct Supernode {
    first: u32,
    width: u32,
    /// Range in [`BlockPlan::rows`]: the run's own pivots, then the rows
    /// below it in ascending order.
    rows: (u32, u32),
    /// Start in [`BlockPlan::panel`] of the row-major values, `width` per row.
    panel: usize,
}

/// Up to [`LANES`] consecutive target columns of one supernode.
#[derive(Debug, Clone, Copy)]
struct Target {
    first: u32,
    width: u32,
    sources: (u32, u32),
}

/// Consecutive source columns of one supernode.
#[derive(Debug, Clone, Copy)]
struct Source {
    first: u32,
    width: u32,
    /// Start in [`BlockPlan::u_slots`], one entry per source column.
    u_slots: u32,
}

/// The pattern-only part of a block refactorization, and its storage.
#[derive(Debug, Default)]
pub(super) struct BlockPlan {
    supernodes: Vec<Supernode>,
    supernode_of: Vec<u32>,
    rows: Vec<u32>,
    panel: Vec<Value>,
    /// Panel position of every stored L entry.
    panel_slot: Vec<u32>,
    targets: Vec<Target>,
    sources: Vec<Source>,
    /// Where each lane stores a source column's U value.
    u_slots: Vec<[u32; LANES]>,
    /// The target columns, by pivot position; zero between refactorizations.
    work: Vec<Lanes>,
    /// The U values of the source run being applied.
    solved: Vec<Lanes>,
}

/// The matrix columns a refactorization scatters.
pub(super) struct Input<'a> {
    pub col_ptr: &'a [usize],
    pub col_perm: &'a [u32],
    pub scatter: &'a [u32],
    pub entry_scale: &'a [Value],
    pub values: &'a [Value],
}

/// The factors a refactorization overwrites.
pub(super) struct Factors<'a> {
    pub l_col_ptr: &'a [usize],
    pub l_rows: &'a [u32],
    pub l_vals: &'a mut [Value],
    pub u_col_ptr: &'a [usize],
    pub u_rows: &'a [u32],
    pub u_vals: &'a mut [Value],
    pub u_diag_recip: &'a mut [Value],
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

fn narrow(value: usize) -> Result<u32, SolverError> {
    u32::try_from(value)
        .ok()
        .filter(|&value| value != NO_SLOT)
        .ok_or(SolverError::OutOfMemory)
}

impl BlockPlan {
    /// Group the columns of a frozen L/U pattern.
    pub(super) fn new(
        n: usize,
        l_col_ptr: &[usize],
        l_rows: &[u32],
        u_col_ptr: &[usize],
        u_rows: &[u32],
    ) -> Result<Self, SolverError> {
        let mut plan = Self::default();
        plan.group_columns(n, l_col_ptr, l_rows)?;
        plan.group_sources(n, u_col_ptr, u_rows)?;
        resize_fallible(&mut plan.work, n, [0.0; LANES])?;
        let widest = plan
            .supernodes
            .iter()
            .map(|supernode| supernode.width as usize)
            .max()
            .unwrap_or(0);
        resize_fallible(&mut plan.solved, widest, [0.0; LANES])?;
        Ok(plan)
    }

    fn group_columns(
        &mut self,
        n: usize,
        l_col_ptr: &[usize],
        l_rows: &[u32],
    ) -> Result<(), SolverError> {
        let column = |k: usize| &l_rows[l_col_ptr[k]..l_col_ptr[k + 1]];
        let mut seen = Vec::new();
        resize_fallible(&mut seen, n, NO_SLOT)?;
        // Column `k` joins the run of `k + 1` when its rows are that column's
        // rows and `k + 1` itself.
        let mut joins_next = Vec::new();
        resize_fallible(&mut joins_next, n, false)?;
        for (k, joins) in joins_next.iter_mut().enumerate().take(n.saturating_sub(1)) {
            let (this, next) = (column(k), column(k + 1));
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
            reserve_for(&mut self.rows, width + column(last).len())?;
            self.rows.extend((first..=last).map(|row| row as u32));
            self.rows.extend_from_slice(column(last));
            self.rows[rows_begin + width..].sort_unstable();
            for (position, &row) in self.rows[rows_begin..].iter().enumerate() {
                local[row as usize] = position as u32;
            }
            for k in first..=last {
                for entry in l_col_ptr[k]..l_col_ptr[k + 1] {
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

    fn group_sources(
        &mut self,
        n: usize,
        u_col_ptr: &[usize],
        u_rows: &[u32],
    ) -> Result<(), SolverError> {
        let mut slot_of = Vec::new();
        resize_fallible(&mut slot_of, n, [NO_SLOT; LANES])?;
        let mut columns: Vec<u32> = Vec::new();
        reserve_for(&mut columns, n)?;
        let mut first = 0;
        while first < n {
            let home = self.supernodes[self.supernode_of[first] as usize];
            let left = (home.first + home.width) as usize - first;
            let width = left.min(LANES);
            columns.clear();
            for lane in 0..width {
                let column = first + lane;
                for slot in u_col_ptr[column]..u_col_ptr[column + 1] - 1 {
                    let k = u_rows[slot] as usize;
                    if k >= first {
                        continue;
                    }
                    if slot_of[k] == [NO_SLOT; LANES] {
                        columns.push(k as u32);
                    }
                    slot_of[k][lane] = narrow(slot)?;
                }
            }
            columns.sort_unstable();
            let sources_begin = self.sources.len();
            let mut at = 0;
            while at < columns.len() {
                let begin = columns[at] as usize;
                let supernode = self.supernode_of[begin];
                let mut width = 1;
                while columns.get(at + width).is_some_and(|&next| {
                    next as usize == begin + width && self.supernode_of[next as usize] == supernode
                }) {
                    width += 1;
                }
                let u_slots = narrow(self.u_slots.len())?;
                reserve_for(&mut self.u_slots, width)?;
                for slots in &mut slot_of[begin..begin + width] {
                    self.u_slots
                        .push(std::mem::replace(slots, [NO_SLOT; LANES]));
                }
                reserve_for(&mut self.sources, 1)?;
                self.sources.push(Source {
                    first: begin as u32,
                    width: width as u32,
                    u_slots,
                });
                at += width;
            }
            reserve_for(&mut self.targets, 1)?;
            self.targets.push(Target {
                first: first as u32,
                width: width as u32,
                sources: (narrow(sources_begin)?, narrow(self.sources.len())?),
            });
            first += width;
        }
        Ok(())
    }

    /// Refactor over the plan's pattern. `pivot_alarm` is the smallest pivot
    /// accepted relative to its column; an error leaves the plan reusable.
    pub(super) fn refactor(
        &mut self,
        input: &Input<'_>,
        factors: &mut Factors<'_>,
        pivot_alarm: Value,
    ) -> Result<Pivots, SolverError> {
        #[cfg(target_arch = "x86_64")]
        let outcome = if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: the processor has AVX2, the one requirement of the call.
            unsafe { self.eliminate_avx2(input, factors, pivot_alarm) }
        } else {
            self.eliminate(input, factors, pivot_alarm)
        };
        #[cfg(not(target_arch = "x86_64"))]
        let outcome = self.eliminate(input, factors, pivot_alarm);
        if outcome.is_err() {
            self.work.fill([0.0; LANES]);
        }
        outcome
    }

    /// [`Self::eliminate`] compiled for 256-bit vectors. AVX2 has no fused
    /// multiply-add, so the arithmetic is the portable build's.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    fn eliminate_avx2(
        &mut self,
        input: &Input<'_>,
        factors: &mut Factors<'_>,
        pivot_alarm: Value,
    ) -> Result<Pivots, SolverError> {
        self.eliminate(input, factors, pivot_alarm)
    }

    #[inline(always)]
    fn eliminate(
        &mut self,
        input: &Input<'_>,
        factors: &mut Factors<'_>,
        pivot_alarm: Value,
    ) -> Result<Pivots, SolverError> {
        let mut pivots = Pivots::default();
        for index in 0..self.targets.len() {
            let target = self.targets[index];
            let first = target.first as usize;
            let mut input_max = [0.0; LANES];
            for lane in 0..target.width as usize {
                input_max[lane] = self.scatter(input, first + lane, lane)?;
            }
            let mut column_max = [0.0; LANES];
            let mut finite = true;
            for source in target.sources.0..target.sources.1 {
                finite &= self.apply(
                    self.sources[source as usize],
                    factors.u_vals,
                    &mut column_max,
                );
            }
            if !finite {
                return Err(SolverError::Overflow);
            }
            self.form(
                target,
                factors,
                pivot_alarm,
                &input_max,
                &column_max,
                &mut pivots,
            )?;
        }
        Ok(pivots)
    }

    /// Load one matrix column into a lane; its largest magnitude.
    #[inline(always)]
    fn scatter(
        &mut self,
        input: &Input<'_>,
        column: usize,
        lane: usize,
    ) -> Result<Value, SolverError> {
        let original = input.col_perm[column] as usize;
        let span = input.col_ptr[original]..input.col_ptr[original + 1];
        let mut largest = 0.0_f64;
        for ((&slot, &scale), &value) in input.scatter[span.clone()]
            .iter()
            .zip(&input.entry_scale[span.clone()])
            .zip(&input.values[span])
        {
            let scaled = scaled_entry(value, scale)?;
            self.work[slot as usize][lane] = scaled;
            largest = larger(largest, scaled.abs());
        }
        Ok(largest)
    }

    /// Eliminate one run of source columns from every lane. False when a U
    /// value is not finite.
    #[inline(always)]
    fn apply(&mut self, source: Source, u_vals: &mut [Value], column_max: &mut Lanes) -> bool {
        let (first, width) = (source.first as usize, source.width as usize);
        let supernode = self.supernodes[self.supernode_of[first] as usize];
        let stride = supernode.width as usize;
        let offset = first - supernode.first as usize;
        let rows = &self.rows[supernode.rows.0 as usize..supernode.rows.1 as usize];
        let panel = &self.panel[supernode.panel..supernode.panel + rows.len() * stride];
        let solved = &mut self.solved[..width];
        let slots = &self.u_slots[source.u_slots as usize..][..width];
        // A slice held here stays in registers across the stores below.
        let work = self.work.as_mut_slice();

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
                column_max[lane] = larger(column_max[lane], value[lane].abs());
            }
            for (&slot, &value) in slots.iter().zip(&value) {
                if slot != NO_SLOT {
                    u_vals[slot as usize] = value;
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

    /// Pivot the target columns, storing their part of U and their L.
    #[inline(always)]
    fn form(
        &mut self,
        target: Target,
        factors: &mut Factors<'_>,
        pivot_alarm: Value,
        input_max: &Lanes,
        source_max: &Lanes,
        pivots: &mut Pivots,
    ) -> Result<(), SolverError> {
        let (first, width) = (target.first as usize, target.width as usize);
        let work = self.work.as_mut_slice();
        let panel = self.panel.as_mut_slice();
        for lane in 0..width {
            let column = first + lane;
            let mut column_max = source_max[lane];
            let mut finite = true;
            let (u_begin, u_end) = (factors.u_col_ptr[column], factors.u_col_ptr[column + 1]);
            if lane > 0 {
                for slot in u_begin..u_end - 1 {
                    let k = factors.u_rows[slot] as usize;
                    if k >= first {
                        let value = work[k][lane];
                        finite &= value.is_finite();
                        column_max = larger(column_max, value.abs());
                        factors.u_vals[slot] = value;
                    }
                }
            }
            let pivot = work[column][lane];
            // The later lanes' U values in this pivot's row.
            let mut across = work[column];
            across[..=lane].fill(0.0);
            let reciprocal = 1.0 / pivot;
            let span = factors.l_col_ptr[column]..factors.l_col_ptr[column + 1];
            for ((&row, l), &slot) in factors.l_rows[span.clone()]
                .iter()
                .zip(&mut factors.l_vals[span.clone()])
                .zip(&self.panel_slot[span])
            {
                let target = &mut work[row as usize];
                let value = target[lane];
                column_max = larger(column_max, value.abs());
                let coefficient = if reciprocal.is_finite() {
                    value * reciprocal
                } else {
                    value / pivot
                };
                finite &= value.is_finite();
                *l = coefficient;
                panel[slot as usize] = coefficient;
                subtract_product(target, coefficient, &across);
            }
            let pivot_abs = pivot.abs();
            if !finite || !pivot.is_finite() {
                return Err(SolverError::Overflow);
            }
            if pivot == 0.0 || pivot_abs < pivot_alarm * larger(column_max, pivot_abs) {
                return Err(SolverError::PivotGrowth);
            }
            factors.u_vals[u_end - 1] = pivot;
            factors.u_diag_recip[column] = reciprocal;
            pivots.finite_reciprocals &= reciprocal.is_finite();
            pivots.min_abs = pivots.min_abs.min(pivot_abs);
            pivots.max_abs = pivots.max_abs.max(pivot_abs);
            pivots.lost_digits |= pivot_abs < CANCELLED_PIVOT_RATIO * input_max[lane];
        }
        // The first column's L rows are the block's: its own later pivots and
        // the rows below them.
        work[first] = [0.0; LANES];
        for &row in &factors.l_rows[factors.l_col_ptr[first]..factors.l_col_ptr[first + 1]] {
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

#[cfg(test)]
mod tests {
    use super::super::{KluSolver, Replay};
    use super::*;

    /// A square grid with unequal conductances both ways, and columns that
    /// couple to rows across it, so that the factors fill in.
    fn grid(side: usize) -> (Vec<usize>, Vec<usize>, Vec<Value>) {
        let n = side * side;
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        let mut unit = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as Value / (1_u64 << 53) as Value
        };
        let (mut col_ptr, mut rows, mut values) = (vec![0], Vec::new(), Vec::new());
        for column in 0..n {
            let (x, y) = (column % side, column / side);
            let mut touched = vec![column, (column * 7 + 3) % n];
            if x > 0 {
                touched.push(column - 1);
            }
            if x + 1 < side {
                touched.push(column + 1);
            }
            if y > 0 {
                touched.push(column - side);
            }
            if y + 1 < side {
                touched.push(column + side);
            }
            touched.sort_unstable();
            touched.dedup();
            for row in touched {
                rows.push(row);
                values.push(if row == column { 4.0 + unit() } else { -unit() });
            }
            col_ptr.push(rows.len());
        }
        (col_ptr, rows, values)
    }

    /// A solver whose U columns list their sources in ascending pivot order,
    /// which the column loop then replays as the blocks do.
    fn ascending(n: usize, col_ptr: &[usize], rows: &[usize], values: &[Value]) -> KluSolver {
        let mut solver = KluSolver::new();
        solver.analyze(n, col_ptr, rows).unwrap();
        solver.factor(values).unwrap();
        for column in 0..n {
            let span = solver.u_col_ptr[column]..solver.u_col_ptr[column + 1];
            solver.u_rows[span].sort_unstable();
        }
        solver
    }

    fn plan_of(solver: &KluSolver) -> BlockPlan {
        BlockPlan::new(
            solver.n,
            &solver.l_col_ptr,
            &solver.l_rows,
            &solver.u_col_ptr,
            &solver.u_rows,
        )
        .unwrap()
    }

    fn replay_blocks(
        plan: &mut BlockPlan,
        solver: &mut KluSolver,
        values: &[Value],
        portable: bool,
    ) -> Result<Pivots, SolverError> {
        let input = Input {
            col_ptr: &solver.a_col_ptr,
            col_perm: &solver.col_perm,
            scatter: &solver.a_scatter,
            entry_scale: &solver.a_entry_scale,
            values,
        };
        let mut factors = Factors {
            l_col_ptr: &solver.l_col_ptr,
            l_rows: &solver.l_rows,
            l_vals: &mut solver.l_vals,
            u_col_ptr: &solver.u_col_ptr,
            u_rows: &solver.u_rows,
            u_vals: &mut solver.u_vals,
            u_diag_recip: &mut solver.u_diag_recip,
        };
        if portable {
            plan.eliminate(&input, &mut factors, 0.0)
        } else {
            plan.refactor(&input, &mut factors, 0.0)
        }
    }

    /// Blocks change how fast a refactorization is and nothing else: every
    /// stored factor equals the column loop's over the same source order, on
    /// this processor's vectors and on the portable code, and no value stays
    /// behind for the next pass. Zeroed inputs leave lanes with zero sources.
    #[test]
    fn blocks_leave_the_factors_of_the_column_loop() {
        for side in [2, 5, 13, 24] {
            let n = side * side;
            let (col_ptr, rows, base) = grid(side);
            let mut columns = ascending(n, &col_ptr, &rows, &base);
            let mut blocks = ascending(n, &col_ptr, &rows, &base);
            let mut plan = plan_of(&blocks);
            if side == 24 {
                let widest = plan.supernodes.iter().map(|s| s.width).max().unwrap();
                assert!(widest as usize > LANES, "widest supernode {widest}");
                assert!(plan.targets.iter().any(|t| t.width as usize == LANES));
            }
            let mut values = base.clone();
            for pass in 0..6 {
                for (index, value) in values.iter_mut().enumerate() {
                    *value = base[index] * (1.0 + 1e-2 * ((index * 7919 + pass) % 97) as Value);
                    if pass == 3 && value.abs() < 0.3 {
                        *value = 0.0;
                    }
                }
                columns.replay = Replay::Columns;
                columns.refactor_keeping_nonzero_pivots(&values).unwrap();
                let pivots = replay_blocks(&mut plan, &mut blocks, &values, pass % 2 == 0).unwrap();
                assert_eq!(columns.l_vals, blocks.l_vals, "side {side} pass {pass}");
                assert_eq!(columns.u_vals, blocks.u_vals, "side {side} pass {pass}");
                assert_eq!(columns.u_diag_recip, blocks.u_diag_recip);
                assert_eq!(columns.diagnostics.min_abs_pivot, pivots.min_abs);
                assert_eq!(columns.diagnostics.max_abs_pivot, pivots.max_abs);
                assert_eq!(columns.lost_digits, Some(pivots.lost_digits));
                assert!(plan.work.iter().flatten().all(|&value| value == 0.0));
            }
        }
    }

    /// A refused replay names the column loop's reason, and the plan serves
    /// the next values as if it had not happened.
    #[test]
    fn a_refused_block_replay_leaves_the_plan_usable() {
        let side = 13;
        let n = side * side;
        let (col_ptr, rows, base) = grid(side);
        let mut solver = ascending(n, &col_ptr, &rows, &base);
        let mut plan = plan_of(&solver);
        let changed = |change: &dyn Fn(usize, Value) -> Value| -> Vec<Value> {
            base.iter()
                .enumerate()
                .map(|(entry, &value)| change(entry, value))
                .collect()
        };
        let middle = col_ptr[n / 2]..col_ptr[n / 2 + 1];
        let refusals = [
            changed(&|entry, value| {
                if entry == base.len() / 2 {
                    Value::NAN
                } else {
                    value
                }
            }),
            changed(&|entry, value| {
                if middle.contains(&entry) {
                    value * 1e308
                } else {
                    value
                }
            }),
            changed(&|entry, value| if middle.contains(&entry) { 0.0 } else { value }),
        ];
        for (case, values) in refusals.iter().enumerate() {
            for portable in [false, true] {
                let mut columns = ascending(n, &col_ptr, &rows, &base);
                columns.replay = Replay::Columns;
                let expected = columns.refactor_keeping_nonzero_pivots(values).unwrap_err();
                let refused = replay_blocks(&mut plan, &mut solver, values, portable).unwrap_err();
                assert_eq!(
                    format!("{refused:?}"),
                    format!("{expected:?}"),
                    "case {case}"
                );
                plan.work.fill([0.0; LANES]);
                replay_blocks(&mut plan, &mut solver, &base, portable).unwrap();
                let mut again = ascending(n, &col_ptr, &rows, &base);
                again.replay = Replay::Columns;
                again.refactor_keeping_nonzero_pivots(&base).unwrap();
                assert_eq!(solver.l_vals, again.l_vals, "case {case}");
                assert_eq!(solver.u_vals, again.u_vals, "case {case}");
            }
        }
    }

    /// Filled factors go to blocks from their second replay on, sparse ones
    /// never do, and a new pivot search decides again.
    #[test]
    fn a_solver_replays_filled_factors_in_blocks() {
        let (col_ptr, rows, values) = grid(40);
        let mut solver = KluSolver::new();
        solver.analyze(1600, &col_ptr, &rows).unwrap();
        solver.factor(&values).unwrap();
        solver.refactor(&values).unwrap();
        assert!(matches!(solver.replay, Replay::BlocksNext));
        solver.refactor(&values).unwrap();
        assert!(matches!(solver.replay, Replay::Blocks(_)));
        let rhs: Vec<Value> = (0..1600).map(|row| (row % 11) as Value - 5.0).collect();
        let mut solution = Vec::new();
        solver.solve(&rhs, &mut solution).unwrap();
        let mut left = rhs;
        for column in 0..1600 {
            for entry in col_ptr[column]..col_ptr[column + 1] {
                left[rows[entry]] -= values[entry] * solution[column];
            }
        }
        assert!(left.iter().all(|value| value.abs() < 1e-12));

        let diagonal: Vec<usize> = (0..=50).collect();
        let mut sparse = KluSolver::new();
        sparse.analyze(50, &diagonal, &diagonal[..50]).unwrap();
        sparse.factor(&[2.0; 50]).unwrap();
        sparse.refactor(&[3.0; 50]).unwrap();
        assert!(matches!(sparse.replay, Replay::Columns));
    }
}
