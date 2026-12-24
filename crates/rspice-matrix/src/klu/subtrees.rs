//! Values-only refactorization shared among threads.
//!
//! The columns of a circuit's factors form an elimination tree: a column
//! depends only on columns below it, and what it changes lies above it. The
//! tree is cut into *parts*, unions of whole subtrees that need nothing from
//! one another, and the *top*, the few columns above them all. A part factors
//! its own columns, and works out what they subtract from the top's columns
//! into storage of its own. The top adds those contributions up in the order
//! of the parts and is then factored in blocks, by several threads where a
//! block has enough to do.
//!
//! The cut follows from the pattern alone and every sum is formed in a fixed
//! order, so the factors do not depend on how many threads took part.

use std::marker::PhantomData;
use std::ops::Range;

use super::supernodes::{
    Block, Blocks, LANES, Lanes, Largest, NO_SLOT, Pattern, Pivots, larger, narrow, scaled_entry,
};
use super::{reserve_for, resize_fallible};
use crate::team::WorkerTeam;
use crate::{SolverError, Value};

/// Parts the subtrees are gathered into: more than the threads of a team, so
/// that a slow thread takes fewer.
const PARTS: usize = 16;
/// Threads the cut is balanced for, and how many of them the top keeps busy.
const THREADS: usize = 8;
const TOP_THREADS: usize = 2;
/// Units of work, about a nanosecond each, from which sharing a
/// refactorization saves more than handing it out costs.
const WORTH_SHARING: usize = 60_000;
/// The same for one block's updates to the rest of the top.
const WORTH_SHARING_UPDATES: usize = 24_000;
/// Columns of the top that are factored before the rest takes them up.
const PANEL: usize = 32;
const TOP: u32 = u32::MAX;

/// A slice whose elements are written by different threads, each element by
/// one of them.
pub(super) struct Shared<'a, T> {
    first: *mut T,
    len: usize,
    borrowed: PhantomData<&'a mut [T]>,
}

// SAFETY: every access goes through the unsafe methods below, whose callers
// keep the elements they touch apart.
unsafe impl<T: Send + Sync> Sync for Shared<'_, T> {}

impl<'a, T> Shared<'a, T> {
    pub(super) fn new(values: &'a mut [T]) -> Self {
        Self {
            first: values.as_mut_ptr(),
            len: values.len(),
            borrowed: PhantomData,
        }
    }

    /// # Safety
    /// No thread writes an element of `range` while the result is in use.
    #[inline(always)]
    pub(super) unsafe fn slice(&self, range: Range<usize>) -> &[T] {
        assert!(range.start <= range.end && range.end <= self.len);
        // SAFETY: the range lies in the borrowed slice; the caller keeps
        // writers away.
        unsafe { std::slice::from_raw_parts(self.first.add(range.start), range.len()) }
    }

    /// # Safety
    /// No thread, this one included, reaches an element of `range` in another
    /// way while the result is in use.
    #[inline(always)]
    #[allow(clippy::mut_from_ref)]
    pub(super) unsafe fn slice_mut(&self, range: Range<usize>) -> &mut [T] {
        assert!(range.start <= range.end && range.end <= self.len);
        // SAFETY: the range lies in the borrowed slice; the caller keeps
        // everyone else away.
        unsafe { std::slice::from_raw_parts_mut(self.first.add(range.start), range.len()) }
    }

    /// # Safety
    /// No other thread reaches the element at the same time.
    #[inline(always)]
    pub(super) unsafe fn set(&self, index: usize, value: T) {
        assert!(index < self.len);
        // SAFETY: the element lies in the borrowed slice; the caller keeps
        // everyone else away.
        unsafe { self.first.add(index).write(value) };
    }
}

/// The matrix values a refactorization reads.
#[derive(Clone, Copy)]
pub(super) struct Input<'a> {
    pub entry_scale: &'a [Value],
    pub values: &'a [Value],
}

/// The factors a refactorization overwrites.
pub(super) struct Factors<'a> {
    pub l_vals: Shared<'a, Value>,
    pub u_vals: Shared<'a, Value>,
    pub u_diag_recip: Shared<'a, Value>,
}

/// One matrix entry and where it goes: a lane of a local row.
#[derive(Debug, Clone, Copy)]
struct Entry {
    value: u32,
    row: u32,
    lane: u32,
}

/// One source column of a lane, and the slot its U value is stored in.
#[derive(Debug, Clone, Copy)]
struct Step {
    column: u32,
    slot: u32,
}

/// A part's share of one block of the top.
#[derive(Debug, Clone)]
struct Visit {
    block: u32,
    entries: (u32, u32),
    /// Where each lane's steps begin and the last one's end in
    /// [`Sparse::steps`], or first the range of its updates in [`Blocks`].
    ranges: [u32; LANES + 1],
    /// Border rows it changes, in [`Part::touched`], and as many
    /// contributions.
    touched: (u32, u32),
    largest: Largest,
}

/// The column loop over local rows.
#[derive(Debug, Default)]
struct Sparse {
    /// Each own column's L entries: the range of local rows, and where its
    /// values begin.
    l_columns: Vec<(u32, u32, u32)>,
    l_rows: Vec<u32>,
    /// The sources of each own column.
    sources: Vec<u32>,
    source_ranges: Vec<u32>,
    /// The sources of the visits, lane after lane.
    steps: Vec<Step>,
    work: Vec<Value>,
}

#[derive(Debug)]
enum Kernel {
    Sparse(Sparse),
    Blocks { blocks: Blocks, work: Vec<Lanes> },
}

#[derive(Debug)]
struct Part {
    /// The pivot positions of the part's own columns. Local rows number them
    /// first and the border rows after them.
    columns: Vec<u32>,
    /// The top's number of each border row.
    border: Vec<u32>,
    entries: Vec<Entry>,
    /// Range of `entries` of each own column.
    entry_ranges: Vec<u32>,
    kernel: Kernel,
    visits: Vec<Visit>,
    touched: Vec<u32>,
    contributions: Vec<Lanes>,
    solved: Vec<Lanes>,
    outcome: Result<Pivots, SolverError>,
    substitution: Substitution,
}

/// What forward and back substitution need of a set of columns.
#[derive(Debug, Default)]
struct Substitution {
    /// Local rows of the columns' L entries, and of their U entries that
    /// belong to the set, with where each column's begin.
    l_rows: Vec<u32>,
    l_ranges: Vec<u32>,
    above: Vec<Step>,
    above_ranges: Vec<u32>,
    /// A part's rows in the top's columns: the top's number of the column,
    /// the own row, and the slot.
    across: Vec<(u32, u32, u32)>,
    unknowns: Vec<Value>,
    finite: bool,
}

/// Finished factors and the scaling of the equations, to solve with.
pub(super) struct Solve<'a> {
    pub row_perm: &'a [u32],
    pub row_scale: &'a [Value],
    pub l_vals: &'a [Value],
    pub u_vals: &'a [Value],
    /// Reciprocal pivots, unless the pivots themselves are to divide.
    pub u_diag_recip: Option<&'a [Value]>,
}

/// Up to [`PANEL`] neighbouring columns of the top.
#[derive(Debug, Clone)]
struct Panel {
    blocks: Range<u32>,
    /// What it subtracts from later blocks, in [`Top::updates`].
    updates: Range<u32>,
    /// Multiply-adds of those updates.
    work: usize,
}

/// The columns above the parts.
#[derive(Debug, Default)]
struct Top {
    columns: Vec<u32>,
    blocks: Blocks,
    entries: Vec<Entry>,
    entry_ranges: Vec<u32>,
    /// For each block, the parts' visits that contribute to it.
    visits: Vec<(u32, u32)>,
    visit_ranges: Vec<u32>,
    /// Additions of the parts' contributions.
    load_work: usize,
    panels: Vec<Panel>,
    /// Block, and its range of block updates.
    updates: Vec<(u32, (u32, u32))>,
    /// One block after another, a local row to an element.
    work: Vec<Lanes>,
    largest: Vec<Largest>,
    /// Whether the later updates of each block stayed finite.
    finite: Vec<bool>,
    substitution: Substitution,
}

/// The pattern-only part of a shared refactorization, and its storage.
#[derive(Debug)]
pub(super) struct TreePlan {
    parts: Vec<Part>,
    top: Top,
}

/// Cut the elimination tree. The part of every column, or [`TOP`]; None
/// where sharing the work would not pay.
fn cut(pattern: &Pattern<'_>) -> Result<Option<Vec<u32>>, SolverError> {
    let n = pattern.col_perm.len();
    let mut in_row = Vec::new();
    resize_fallible(&mut in_row, n, 0usize)?;
    for column in 0..n {
        for &row in &pattern.u_rows[pattern.u_span(column)] {
            in_row[row as usize] += 1;
        }
    }
    // A column is charged with everything it subtracts from later ones.
    let mut work = Vec::new();
    reserve_for(&mut work, n)?;
    work.extend((0..n).map(|column| {
        let (below, across) = (pattern.l_span(column).len(), in_row[column]);
        below * across + 3 * (below + across) + 20
    }));
    let total: usize = work.iter().sum();
    if total < WORTH_SHARING {
        return Ok(None);
    }
    let parent = elimination_tree(pattern)?;
    let mut subtree = work.clone();
    let (mut first_child, mut next_sibling) = (Vec::new(), Vec::new());
    resize_fallible(&mut first_child, n + 1, TOP)?;
    resize_fallible(&mut next_sibling, n, TOP)?;
    for column in 0..n {
        let above = (parent[column] as usize).min(n);
        next_sibling[column] = std::mem::replace(&mut first_child[above], column as u32);
        if above < n {
            subtree[above] += subtree[column];
        }
    }
    let some = |column: u32| Some(column).filter(|&column| column != TOP);
    let children = |of: usize| {
        std::iter::successors(some(first_child[of]), |&child| {
            some(next_sibling[child as usize])
        })
    };

    // Move the root of the heaviest subtree to the top for as long as that
    // shortens the longest way through the work.
    let mut roots: std::collections::BinaryHeap<_> = children(n)
        .map(|root| (subtree[root as usize], root))
        .collect();
    let stored = pattern.l_rows.len() + pattern.u_rows.len();
    let (mut opened, mut above, mut below) = (Vec::new(), 0, total);
    let (mut best, mut best_opened) = (total, 0);
    while let Some(&(heaviest, root)) = roots.peek() {
        let longest = above / TOP_THREADS + heaviest.max(below / THREADS);
        if longest < best {
            (best, best_opened) = (longest, opened.len());
        }
        // The top is stored densely: a few times the factors, at the most.
        if above / TOP_THREADS >= best || opened.len() * opened.len() > 4 * stored {
            break;
        }
        roots.pop();
        opened.push(root);
        above += work[root as usize];
        below -= work[root as usize];
        roots.extend(children(root as usize).map(|child| (subtree[child as usize], child)));
    }
    if best > total / 4 * 3 {
        return Ok(None);
    }

    let mut part = Vec::new();
    resize_fallible(&mut part, n, 0)?;
    for &column in &opened[..best_opened] {
        part[column as usize] = TOP;
    }
    let is_root = |column: usize| {
        part[column] != TOP
            && part
                .get(parent[column] as usize)
                .is_none_or(|&above| above == TOP)
    };
    let mut roots: Vec<_> = (0..n).filter(|&column| is_root(column)).collect();
    roots.sort_by_key(|&root| (std::cmp::Reverse(subtree[root]), root));
    let mut loads = [0usize; PARTS];
    for root in roots {
        let lightest = (0..PARTS).min_by_key(|&part| loads[part]).unwrap_or(0);
        loads[lightest] += subtree[root];
        // Marked apart until its columns below take the number over.
        part[root] = lightest as u32 + 1;
    }
    for column in (0..n).rev() {
        if part[column] == 0 {
            part[column] = part[parent[column] as usize];
        }
    }
    for part in &mut part {
        if *part != TOP {
            *part -= 1;
        }
    }
    Ok(Some(part))
}

/// The parent of every column in the elimination tree of the symmetrized
/// factors, [`TOP`] for a root.
fn elimination_tree(pattern: &Pattern<'_>) -> Result<Vec<u32>, SolverError> {
    let n = pattern.col_perm.len();
    // The columns of L that hold each row, ascending.
    let mut begin = Vec::new();
    resize_fallible(&mut begin, n + 2, 0usize)?;
    for &row in pattern.l_rows {
        begin[row as usize + 2] += 1;
    }
    for row in 0..n {
        begin[row + 2] += begin[row + 1];
    }
    let mut holders = Vec::new();
    resize_fallible(&mut holders, pattern.l_rows.len(), 0u32)?;
    for column in 0..n {
        for &row in &pattern.l_rows[pattern.l_span(column)] {
            holders[begin[row as usize + 1]] = column as u32;
            begin[row as usize + 1] += 1;
        }
    }
    let (mut parent, mut ancestor) = (Vec::new(), Vec::new());
    resize_fallible(&mut parent, n, TOP)?;
    resize_fallible(&mut ancestor, n, TOP)?;
    for column in 0..n {
        let above = &pattern.u_rows[pattern.u_span(column)];
        for &below in above
            .iter()
            .chain(&holders[begin[column]..begin[column + 1]])
        {
            let mut at = below;
            while at != TOP && (at as usize) < column {
                let next = std::mem::replace(&mut ancestor[at as usize], column as u32);
                if next == TOP {
                    parent[at as usize] = column as u32;
                }
                at = next;
            }
        }
    }
    Ok(parent)
}

/// A U value of the top's columns in a part's rows.
struct ShareStep {
    block: u32,
    lane: u32,
    /// The top's number of the column.
    column: u32,
    /// Pivot position of the row.
    source: u32,
    slot: u32,
}

/// A step or an entry of the top's columns that belongs to a part.
#[derive(Default)]
struct Share {
    steps: Vec<ShareStep>,
    /// Block, lane, matrix value, row by pivot position.
    entries: Vec<(u32, u32, u32, u32)>,
}

impl TreePlan {
    /// A plan for the pattern where one pays: `filled` says that blocks do.
    pub(super) fn new(pattern: &Pattern<'_>, filled: bool) -> Result<Option<Self>, SolverError> {
        let part_of = match cut(pattern)? {
            Some(part_of) => part_of,
            None if filled => {
                let mut part_of = Vec::new();
                resize_fallible(&mut part_of, pattern.col_perm.len(), 0)?;
                part_of
            }
            None => return Ok(None),
        };
        Self::of_parts(pattern, &part_of, filled).map(Some)
    }

    /// The plan for the given part of every column.
    fn of_parts(pattern: &Pattern<'_>, part_of: &[u32], filled: bool) -> Result<Self, SolverError> {
        let n = pattern.col_perm.len();
        let mut place = Vec::new();
        resize_fallible(&mut place, n, NO_SLOT)?;
        let mut shares = Vec::new();
        shares.resize_with(PARTS, Share::default);
        let top = Top::new(pattern, part_of, &mut place, &mut shares)?;

        let mut columns = vec![Vec::new(); PARTS];
        for (column, &part) in part_of.iter().enumerate() {
            if part != TOP {
                columns[part as usize].push(column as u32);
            }
        }
        // `place` numbers the top's columns; a part puts its own rows over
        // them while it is built.
        let mut parts = Vec::new();
        for (columns, share) in columns.into_iter().zip(&shares) {
            if !columns.is_empty() {
                parts.push(Part::new(
                    pattern, columns, share, part_of, &mut place, filled,
                )?);
            }
        }
        let mut plan = Self { parts, top };
        plan.top.list_visits(&plan.parts)?;
        Ok(plan)
    }

    /// Refactor over the plan's pattern. `pivot_alarm` is the smallest pivot
    /// accepted relative to its column; an error leaves the plan reusable.
    pub(super) fn refactor(
        &mut self,
        pattern: &Pattern<'_>,
        input: Input<'_>,
        factors: &Factors<'_>,
        pivot_alarm: Value,
        team: &mut WorkerTeam,
    ) -> Result<Pivots, SolverError> {
        team.for_each_mut(&mut self.parts, |_, part| {
            // SAFETY: a part reaches the factors of its own columns, whose L
            // and diagonal nobody else does, and of the top's columns the
            // slots of its own rows.
            part.outcome =
                vectorized(|| unsafe { part.refactor(pattern, input, factors, pivot_alarm) });
        });
        let mut pivots = Pivots::default();
        for part in &mut self.parts {
            pivots.merge(&std::mem::replace(
                &mut part.outcome,
                Ok(Pivots::default()),
            )?);
        }
        let outcome = self.top.refactor(
            &self.parts,
            pattern,
            input,
            factors,
            pivot_alarm,
            team,
            &mut pivots,
        );
        if let Err(error) = outcome {
            self.top.work.fill([0.0; LANES]);
            return Err(error);
        }
        Ok(pivots)
    }
}

impl TreePlan {
    /// Whether solving with the factors is shared as well.
    pub(super) fn shares_solves(&self) -> bool {
        self.parts.len() > 1
    }

    /// Solve `A x = b` for `out`, with the arithmetic of the factorization:
    /// every part by itself up to the top, the top, and back down.
    pub(super) fn solve(
        &mut self,
        pattern: &Pattern<'_>,
        solve: &Solve<'_>,
        b: &[Value],
        out: &mut [Value],
        team: &mut WorkerTeam,
    ) -> Result<(), SolverError> {
        team.for_each_mut(&mut self.parts, |_, part| {
            let own = &mut part.substitution;
            own.load(&part.columns, solve, b);
            own.forward(&part.columns, pattern, solve);
        });
        let top = &mut self.top;
        let above = &mut top.substitution;
        above.load(&top.columns, solve, b);
        for part in &self.parts {
            let below = &part.substitution.unknowns[part.columns.len()..];
            for (&row, contribution) in part.border.iter().zip(below) {
                above.unknowns[row as usize] += contribution;
            }
        }
        above.forward(&top.columns, pattern, solve);
        above.backward(&top.columns, pattern, solve);
        let above = &*above;
        team.for_each_mut(&mut self.parts, |_, part| {
            let own = &mut part.substitution;
            for &(column, row, slot) in &own.across {
                own.unknowns[row as usize] -=
                    above.unknowns[column as usize] * solve.u_vals[slot as usize];
            }
            own.backward(&part.columns, pattern, solve);
        });
        let sets = (self.parts.iter())
            .map(|part| (&part.columns, &part.substitution))
            .chain([(&top.columns, &top.substitution)]);
        for (columns, set) in sets {
            if !set.finite {
                return Err(SolverError::Overflow);
            }
            for (&column, &unknown) in columns.iter().zip(&set.unknowns) {
                out[pattern.col_perm[column as usize] as usize] = unknown;
            }
        }
        Ok(())
    }
}

impl Substitution {
    /// `place` gives the local rows of `columns`, of which there are `size`;
    /// of a column's U rows those that `belong` to the set are its own.
    fn new(
        pattern: &Pattern<'_>,
        columns: &[u32],
        place: &[u32],
        size: usize,
        belong: impl Fn(u32) -> bool,
    ) -> Result<Self, SolverError> {
        let mut set = Self {
            l_ranges: vec![0],
            above_ranges: vec![0],
            ..Self::default()
        };
        for &column in columns {
            let rows = &pattern.l_rows[pattern.l_span(column as usize)];
            reserve_for(&mut set.l_rows, rows.len())?;
            set.l_rows
                .extend(rows.iter().map(|&row| place[row as usize]));
            set.l_ranges.push(narrow(set.l_rows.len())?);
            for slot in pattern.u_span(column as usize) {
                let row = pattern.u_rows[slot];
                if belong(row) {
                    reserve_for(&mut set.above, 1)?;
                    set.above.push(Step {
                        column: place[row as usize],
                        slot: narrow(slot)?,
                    });
                }
            }
            set.above_ranges.push(narrow(set.above.len())?);
        }
        resize_fallible(&mut set.unknowns, size, 0.0)?;
        Ok(set)
    }

    /// The scaled right-hand side of the set's own rows, and nothing yet in
    /// the rows beyond them.
    fn load(&mut self, columns: &[u32], solve: &Solve<'_>, b: &[Value]) {
        self.finite = true;
        let (own, beyond) = self.unknowns.split_at_mut(columns.len());
        for (unknown, &column) in own.iter_mut().zip(columns) {
            let row = solve.row_perm[column as usize] as usize;
            *unknown = b[row] * solve.row_scale[row];
            self.finite &= unknown.is_finite();
        }
        beyond.fill(0.0);
    }

    fn forward(&mut self, columns: &[u32], pattern: &Pattern<'_>, solve: &Solve<'_>) {
        let unknowns = self.unknowns.as_mut_slice();
        for (local, &column) in columns.iter().enumerate() {
            let known = unknowns[local];
            if known != 0.0 {
                let rows = self.l_ranges[local] as usize..self.l_ranges[local + 1] as usize;
                let values = &solve.l_vals[pattern.l_span(column as usize)];
                for (&row, &l) in self.l_rows[rows].iter().zip(values) {
                    unknowns[row as usize] -= known * l;
                }
            }
        }
    }

    fn backward(&mut self, columns: &[u32], pattern: &Pattern<'_>, solve: &Solve<'_>) {
        let unknowns = self.unknowns.as_mut_slice();
        for (local, &column) in columns.iter().enumerate().rev() {
            let known = match solve.u_diag_recip {
                Some(reciprocals) => unknowns[local] * reciprocals[column as usize],
                None => unknowns[local] / solve.u_vals[pattern.u_span(column as usize).end],
            };
            unknowns[local] = known;
            self.finite &= known.is_finite();
            if known != 0.0 {
                let steps =
                    self.above_ranges[local] as usize..self.above_ranges[local + 1] as usize;
                for step in &self.above[steps] {
                    unknowns[step.column as usize] -= known * solve.u_vals[step.slot as usize];
                }
            }
        }
    }
}

/// Run `work` as compiled for 256-bit vectors where the processor has them.
/// AVX2 has no fused multiply-add, so the arithmetic is the portable build's.
#[inline(always)]
fn vectorized<R>(work: impl FnOnce() -> R) -> R {
    #[cfg(target_arch = "x86_64")]
    {
        #[target_feature(enable = "avx2")]
        fn wide<R>(work: impl FnOnce() -> R) -> R {
            work()
        }
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: the processor has AVX2, the one requirement of the call.
            return unsafe { wide(work) };
        }
    }
    work()
}

impl Part {
    fn new(
        pattern: &Pattern<'_>,
        columns: Vec<u32>,
        share: &Share,
        part_of: &[u32],
        place: &mut [u32],
        filled: bool,
    ) -> Result<Self, SolverError> {
        let own = columns.len();
        let mut border: Vec<u32> = Vec::new();
        for &column in &columns {
            let rows = &pattern.l_rows[pattern.l_span(column as usize)];
            border.extend(rows.iter().filter(|&&row| part_of[row as usize] == TOP));
        }
        border.sort_unstable();
        border.dedup();
        let of_top: Vec<u32> = border.iter().map(|&row| place[row as usize]).collect();
        for (local, &row) in columns.iter().chain(&border).enumerate() {
            place[row as usize] = local as u32;
        }
        let size = own + border.len();

        let (mut entries, mut entry_ranges) = (Vec::new(), vec![0]);
        for &column in &columns {
            let span = pattern.a_span(column as usize);
            reserve_for(&mut entries, span.len())?;
            for value in span {
                entries.push(Entry {
                    value: narrow(value)?,
                    row: place[pattern.scatter[value] as usize],
                    lane: 0,
                });
            }
            entry_ranges.push(narrow(entries.len())?);
        }
        let mut kernel = if filled {
            let mut blocks = Blocks::new(pattern, &columns, place, size)?;
            let mut sources = Vec::new();
            for index in 0..blocks.blocks.len() {
                let block = blocks.blocks[index];
                for lane in 0..block.width as usize {
                    let column = columns[block.first as usize + lane] as usize;
                    for slot in pattern.u_span(column) {
                        let source = place[pattern.u_rows[slot] as usize];
                        if source < block.first
                            && blocks.note_source(source as usize, lane, narrow(slot)?)
                        {
                            sources.push(source);
                        }
                    }
                }
                sources.sort_unstable();
                blocks.blocks[index].updates = blocks.list_updates(&sources)?.0;
                sources.clear();
            }
            let mut work = Vec::new();
            resize_fallible(&mut work, size, [0.0; LANES])?;
            Kernel::Blocks { blocks, work }
        } else {
            Kernel::Sparse(Sparse::new(pattern, &columns, place, size)?)
        };

        let mut substitution = Substitution::new(pattern, &columns, place, size, |_| true)?;
        reserve_for(&mut substitution.across, share.steps.len())?;
        (substitution.across).extend((share.steps.iter()).map(|step| {
            let own = place[step.source as usize];
            (step.column, own, step.slot)
        }));
        let mut part = Self {
            columns,
            border: of_top,
            entries,
            entry_ranges,
            kernel: Kernel::Sparse(Sparse::default()),
            visits: Vec::new(),
            touched: Vec::new(),
            contributions: Vec::new(),
            solved: Vec::new(),
            outcome: Ok(Pivots::default()),
            substitution,
        };
        part.list_visits(share, &mut kernel, place)?;
        if let Kernel::Blocks { blocks, .. } = &kernel {
            resize_fallible(&mut part.solved, blocks.widest(), [0.0; LANES])?;
        }
        part.kernel = kernel;
        resize_fallible(&mut part.contributions, part.touched.len(), [0.0; LANES])?;
        // The border's rows are the top's again.
        for (&row, &top) in border.iter().zip(&part.border) {
            place[row as usize] = top;
        }
        Ok(part)
    }

    /// Plan this part's share of the top's columns.
    fn list_visits(
        &mut self,
        share: &Share,
        kernel: &mut Kernel,
        place: &[u32],
    ) -> Result<(), SolverError> {
        let own = self.columns.len();
        let mut entries = share.entries.as_slice();
        let (mut sources, mut seen) = (Vec::new(), vec![NO_SLOT; self.border.len()]);
        for steps in share.steps.chunk_by(|a, b| a.block == b.block) {
            let block = steps[0].block;
            let entries_begin = narrow(self.entries.len())?;
            let count = entries.iter().take_while(|entry| entry.0 == block).count();
            for &(_, lane, value, row) in entries.split_off(..count).unwrap_or_default() {
                self.entries.push(Entry {
                    value,
                    row: place[row as usize],
                    lane,
                });
            }
            let touched_begin = self.touched.len();
            let mut touch = |row: u32| {
                let border = row as usize - own;
                if std::mem::replace(&mut seen[border], block) != block {
                    self.touched.push(border as u32);
                }
            };
            let mut ranges = [0; LANES + 1];
            match kernel {
                Kernel::Sparse(sparse) => {
                    for lane in 0..LANES as u32 {
                        ranges[lane as usize] = narrow(sparse.steps.len())?;
                        for step in steps.iter().filter(|step| step.lane == lane) {
                            let column = place[step.source as usize];
                            let slot = step.slot;
                            sparse.steps.push(Step { column, slot });
                            let (begin, end, _) = sparse.l_columns[column as usize];
                            (sparse.l_rows[begin as usize..end as usize].iter())
                                .filter(|&&row| row as usize >= own)
                                .for_each(|&row| touch(row));
                        }
                    }
                    ranges[LANES] = narrow(sparse.steps.len())?;
                }
                Kernel::Blocks { blocks, .. } => {
                    for step in steps {
                        let source = place[step.source as usize];
                        if blocks.note_source(source as usize, step.lane as usize, step.slot) {
                            sources.push(source);
                        }
                    }
                    sources.sort_unstable();
                    let mut last = NO_SLOT;
                    for &source in &sources {
                        let supernode = blocks.supernode_of(source as usize);
                        if std::mem::replace(&mut last, supernode) != supernode {
                            (blocks.rows_below(source as usize).iter())
                                .filter(|&&row| row as usize >= own)
                                .for_each(|&row| touch(row));
                        }
                    }
                    (ranges[0], ranges[1]) = blocks.list_updates(&sources)?.0;
                    sources.clear();
                }
            }
            self.touched[touched_begin..].sort_unstable();
            self.visits.push(Visit {
                block,
                entries: (entries_begin, narrow(self.entries.len())?),
                ranges,
                touched: (narrow(touched_begin)?, narrow(self.touched.len())?),
                largest: Largest::default(),
            });
        }
        Ok(())
    }

    /// # Safety
    /// No other thread reaches the factors of the part's columns, or the
    /// slots its visits store U values in.
    #[inline(always)]
    unsafe fn refactor(
        &mut self,
        pattern: &Pattern<'_>,
        input: Input<'_>,
        factors: &Factors<'_>,
        pivot_alarm: Value,
    ) -> Result<Pivots, SolverError> {
        let outcome = match &mut self.kernel {
            // SAFETY: the caller's, here and below.
            Kernel::Sparse(sparse) => unsafe {
                let own = sparse.refactor(
                    &self.columns,
                    &self.entries,
                    &self.entry_ranges,
                    pattern,
                    input,
                    factors,
                    pivot_alarm,
                );
                own.and_then(|pivots| {
                    for visit in &mut self.visits {
                        let touched = visit.touched.0 as usize..visit.touched.1 as usize;
                        sparse.visit(
                            visit,
                            &self.entries,
                            &self.touched[touched.clone()],
                            self.columns.len(),
                            input,
                            factors,
                            &mut self.contributions[touched],
                        )?;
                    }
                    Ok(pivots)
                })
            },
            Kernel::Blocks { blocks, work } => {
                let mut pivots = Pivots::default();
                let mut own = Ok(());
                for index in 0..blocks.blocks.len() {
                    let block = blocks.blocks[index];
                    // SAFETY: the caller's.
                    own = unsafe {
                        load_columns(block, &self.entries, &self.entry_ranges, input, work)
                            .and_then(|mut largest| {
                                let finite = blocks.apply(
                                    block.updates,
                                    work,
                                    &mut self.solved,
                                    &factors.u_vals,
                                    &mut largest.reached,
                                );
                                if !finite {
                                    return Err(SolverError::Overflow);
                                }
                                blocks.pivot(
                                    block,
                                    &self.columns,
                                    pattern,
                                    factors,
                                    pivot_alarm,
                                    &largest,
                                    work,
                                    &mut pivots,
                                )
                            })
                    };
                    if own.is_err() {
                        break;
                    }
                }
                let border = self.columns.len();
                for visit in &mut self.visits {
                    if own.is_err() {
                        break;
                    }
                    visit.largest = Largest::default();
                    let entries = &self.entries[visit.entries.0 as usize..visit.entries.1 as usize];
                    own = load(entries, input, work, &mut visit.largest.input);
                    // SAFETY: the caller's.
                    let finite = own.is_ok()
                        && unsafe {
                            blocks.apply(
                                (visit.ranges[0], visit.ranges[1]),
                                work,
                                &mut self.solved,
                                &factors.u_vals,
                                &mut visit.largest.reached,
                            )
                        };
                    if own.is_ok() && !finite {
                        own = Err(SolverError::Overflow);
                    }
                    let touched = visit.touched.0 as usize..visit.touched.1 as usize;
                    for (contribution, &row) in self.contributions[touched.clone()]
                        .iter_mut()
                        .zip(&self.touched[touched])
                    {
                        *contribution = std::mem::take(&mut work[border + row as usize]);
                    }
                }
                own.map(|()| pivots)
            }
        };
        if outcome.is_err() {
            match &mut self.kernel {
                Kernel::Sparse(sparse) => sparse.work.fill(0.0),
                Kernel::Blocks { work, .. } => work.fill([0.0; LANES]),
            }
        }
        outcome
    }
}

/// Scatter matrix entries into their rows and lanes.
#[inline(always)]
fn load(
    entries: &[Entry],
    input: Input<'_>,
    work: &mut [Lanes],
    largest: &mut Lanes,
) -> Result<(), SolverError> {
    for entry in entries {
        let index = entry.value as usize;
        let scaled = scaled_entry(input.values[index], input.entry_scale[index])?;
        let lane = entry.lane as usize % LANES;
        work[entry.row as usize][lane] = scaled;
        largest[lane] = larger(largest[lane], scaled.abs());
    }
    Ok(())
}

/// Scatter the matrix columns of a block of the entries' own columns.
#[inline(always)]
fn load_columns(
    block: Block,
    entries: &[Entry],
    entry_ranges: &[u32],
    input: Input<'_>,
    work: &mut [Lanes],
) -> Result<Largest, SolverError> {
    let mut largest = Largest::default();
    let lanes = largest.input.iter_mut().take(block.width as usize);
    for (lane, largest) in lanes.enumerate() {
        let column = block.first as usize + lane;
        let span = entry_ranges[column] as usize..entry_ranges[column + 1] as usize;
        for entry in &entries[span] {
            let index = entry.value as usize;
            let scaled = scaled_entry(input.values[index], input.entry_scale[index])?;
            work[entry.row as usize][lane] = scaled;
            *largest = larger(*largest, scaled.abs());
        }
    }
    Ok(largest)
}

impl Sparse {
    fn new(
        pattern: &Pattern<'_>,
        columns: &[u32],
        place: &[u32],
        size: usize,
    ) -> Result<Self, SolverError> {
        let mut sparse = Self::default();
        sparse.source_ranges.push(0);
        for &column in columns {
            let begin = narrow(sparse.l_rows.len())?;
            let rows = &pattern.l_rows[pattern.l_span(column as usize)];
            reserve_for(&mut sparse.l_rows, rows.len())?;
            sparse
                .l_rows
                .extend(rows.iter().map(|&row| place[row as usize]));
            let end = narrow(sparse.l_rows.len())?;
            let values = narrow(pattern.l_col_ptr[column as usize])?;
            sparse.l_columns.push((begin, end, values));
            let sources = &pattern.u_rows[pattern.u_span(column as usize)];
            reserve_for(&mut sparse.sources, sources.len())?;
            (sparse.sources).extend(sources.iter().map(|&source| place[source as usize]));
            sparse.source_ranges.push(narrow(sparse.sources.len())?);
        }
        resize_fallible(&mut sparse.work, size, 0.0)?;
        Ok(sparse)
    }

    /// Subtract `alpha` times a source column.
    ///
    /// # Safety
    /// No other thread writes the L values of the part's columns, and this
    /// one holds none of them.
    #[inline(always)]
    unsafe fn subtract(
        l_columns: &[(u32, u32, u32)],
        l_rows: &[u32],
        l_vals: &Shared<'_, Value>,
        source: usize,
        alpha: Value,
        work: &mut [Value],
    ) {
        let (begin, end, values) = l_columns[source];
        let rows = &l_rows[begin as usize..end as usize];
        // SAFETY: the caller's.
        let values = unsafe { l_vals.slice(values as usize..values as usize + rows.len()) };
        for (&row, &l) in rows.iter().zip(values) {
            work[row as usize] -= alpha * l;
        }
    }

    /// # Safety
    /// As [`Part::refactor`].
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    unsafe fn refactor(
        &mut self,
        columns: &[u32],
        entries: &[Entry],
        entry_ranges: &[u32],
        pattern: &Pattern<'_>,
        input: Input<'_>,
        factors: &Factors<'_>,
        pivot_alarm: Value,
    ) -> Result<Pivots, SolverError> {
        let work = self.work.as_mut_slice();
        let (l_columns, l_rows) = (self.l_columns.as_slice(), self.l_rows.as_slice());
        let mut pivots = Pivots::default();
        for (local, &column) in columns.iter().enumerate() {
            let column = column as usize;
            let mut input_max = 0.0_f64;
            // A value times zero is zero where it is finite and NaN otherwise:
            // one test per column finds what overflowed in it.
            let mut poison = 0.0_f64;
            for entry in &entries[entry_ranges[local] as usize..entry_ranges[local + 1] as usize] {
                let index = entry.value as usize;
                let scaled = scaled_entry(input.values[index], input.entry_scale[index])?;
                work[entry.row as usize] = scaled;
                input_max = larger(input_max, scaled.abs());
            }
            let mut largest = 0.0_f64;
            let sources =
                self.source_ranges[local] as usize..self.source_ranges[local + 1] as usize;
            // SAFETY: the values are the part's own column's.
            let u_vals = unsafe { factors.u_vals.slice_mut(pattern.u_span(column)) };
            for (&source, u) in self.sources[sources].iter().zip(u_vals) {
                let alpha = std::mem::take(&mut work[source as usize]);
                poison += alpha * 0.0;
                *u = alpha;
                largest = larger(largest, alpha.abs());
                if alpha != 0.0 {
                    // SAFETY: the source is the part's own finished column.
                    unsafe {
                        Self::subtract(
                            l_columns,
                            l_rows,
                            &factors.l_vals,
                            source as usize,
                            alpha,
                            work,
                        );
                    }
                }
            }
            let pivot = std::mem::take(&mut work[local]);
            let reciprocal = 1.0 / pivot;
            let (begin, end, _) = l_columns[local];
            // SAFETY: the values are the part's own column's.
            let l_vals = unsafe { factors.l_vals.slice_mut(pattern.l_span(column)) };
            for (&row, l) in l_rows[begin as usize..end as usize].iter().zip(l_vals) {
                let value = std::mem::take(&mut work[row as usize]);
                poison += value * 0.0;
                largest = larger(largest, value.abs());
                *l = if reciprocal.is_finite() {
                    value * reciprocal
                } else {
                    value / pivot
                };
            }
            if poison != 0.0 || poison.is_nan() || !pivot.is_finite() {
                return Err(SolverError::Overflow);
            }
            if pivot == 0.0 || pivot.abs() < pivot_alarm * larger(largest, pivot.abs()) {
                return Err(SolverError::PivotGrowth);
            }
            // SAFETY: both elements are the part's own column's.
            unsafe {
                factors.u_vals.set(pattern.u_span(column).end, pivot);
                factors.u_diag_recip.set(column, reciprocal);
            }
            pivots.record(pivot, reciprocal, input_max);
        }
        Ok(pivots)
    }

    /// What the part subtracts from one block of the top.
    ///
    /// # Safety
    /// As [`Part::refactor`].
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    unsafe fn visit(
        &mut self,
        visit: &mut Visit,
        entries: &[Entry],
        touched: &[u32],
        border: usize,
        input: Input<'_>,
        factors: &Factors<'_>,
        contributions: &mut [Lanes],
    ) -> Result<(), SolverError> {
        let work = self.work.as_mut_slice();
        let (l_columns, l_rows) = (self.l_columns.as_slice(), self.l_rows.as_slice());
        visit.largest = Largest::default();
        let mut entries = &entries[visit.entries.0 as usize..visit.entries.1 as usize];
        let mut poison = 0.0_f64;
        for lane in 0..LANES {
            let steps = visit.ranges[lane] as usize..visit.ranges[lane + 1] as usize;
            if steps.is_empty() {
                continue;
            }
            let mut largest = 0.0_f64;
            while let Some((entry, rest)) = entries.split_first()
                && entry.lane as usize == lane
            {
                let index = entry.value as usize;
                let scaled = scaled_entry(input.values[index], input.entry_scale[index])?;
                work[entry.row as usize] = scaled;
                largest = larger(largest, scaled.abs());
                entries = rest;
            }
            visit.largest.input[lane] = largest;
            let mut reached = 0.0_f64;
            for step in &self.steps[steps] {
                let alpha = std::mem::take(&mut work[step.column as usize]);
                poison += alpha * 0.0;
                reached = larger(reached, alpha.abs());
                // SAFETY: the slot is one of this part's rows in the top's
                // column, and the source one of its own finished columns.
                unsafe {
                    factors.u_vals.set(step.slot as usize, alpha);
                    if alpha != 0.0 {
                        Self::subtract(
                            l_columns,
                            l_rows,
                            &factors.l_vals,
                            step.column as usize,
                            alpha,
                            work,
                        );
                    }
                }
            }
            visit.largest.reached[lane] = reached;
            for (contribution, &row) in contributions.iter_mut().zip(touched) {
                contribution[lane] = std::mem::take(&mut work[border + row as usize]);
            }
        }
        if poison != 0.0 || poison.is_nan() {
            return Err(SolverError::Overflow);
        }
        Ok(())
    }
}

impl Top {
    /// Block the top's columns, and give every part its share of them.
    fn new(
        pattern: &Pattern<'_>,
        part_of: &[u32],
        place: &mut [u32],
        shares: &mut [Share],
    ) -> Result<Self, SolverError> {
        let columns: Vec<u32> = (0..part_of.len() as u32)
            .filter(|&column| part_of[column as usize] == TOP)
            .collect();
        for (local, &column) in columns.iter().enumerate() {
            place[column as usize] = local as u32;
        }
        let size = columns.len();
        let mut blocks = Blocks::new(pattern, &columns, place, size)?;
        let mut top = Self {
            entry_ranges: vec![0],
            ..Self::default()
        };

        // Neighbouring blocks of a supernode form a panel.
        let mut panel_of = Vec::new();
        resize_fallible(&mut panel_of, size, 0u32)?;
        for (index, block) in blocks.blocks.iter().enumerate() {
            let first = block.first as usize;
            let joins = top.panels.last().is_some_and(|panel: &Panel| {
                let begin = blocks.blocks[panel.blocks.start as usize].first as usize;
                blocks.supernode_of(begin) == blocks.supernode_of(first)
                    && first + block.width as usize - begin <= PANEL
            });
            if !joins {
                top.panels.push(Panel {
                    blocks: index as u32..index as u32,
                    updates: 0..0,
                    work: 0,
                });
            }
            let number = top.panels.len() - 1;
            top.panels[number].blocks.end = index as u32 + 1;
            panel_of[first..first + block.width as usize].fill(number as u32);
        }

        let mut later: Vec<Vec<(u32, (u32, u32))>> = vec![Vec::new(); top.panels.len()];
        let mut sources = Vec::new();
        for index in 0..blocks.blocks.len() {
            let block = blocks.blocks[index];
            for lane in 0..block.width as usize {
                let column = columns[block.first as usize + lane] as usize;
                for slot in pattern.u_span(column) {
                    let row = pattern.u_rows[slot];
                    let slot = narrow(slot)?;
                    let part = part_of[row as usize];
                    if part != TOP {
                        shares[part as usize].steps.push(ShareStep {
                            block: index as u32,
                            lane: lane as u32,
                            column: block.first + lane as u32,
                            source: row,
                            slot,
                        });
                        continue;
                    }
                    let source = place[row as usize];
                    if source < block.first && blocks.note_source(source as usize, lane, slot) {
                        sources.push(source);
                    }
                }
                for value in pattern.a_span(column) {
                    let row = pattern.scatter[value];
                    let part = part_of[row as usize];
                    let value = narrow(value)?;
                    if part == TOP {
                        top.entries.push(Entry {
                            value,
                            row: place[row as usize],
                            lane: lane as u32,
                        });
                    } else {
                        let entry = (index as u32, lane as u32, value, row);
                        shares[part as usize].entries.push(entry);
                    }
                }
            }
            top.entry_ranges.push(narrow(top.entries.len())?);
            sources.sort_unstable();
            for from in sources.chunk_by(|&a, &b| panel_of[a as usize] == panel_of[b as usize]) {
                let panel = panel_of[from[0] as usize];
                let (updates, multiply_adds) = blocks.list_updates(from)?;
                if panel == panel_of[block.first as usize] {
                    blocks.blocks[index].updates = updates;
                } else {
                    later[panel as usize].push((index as u32, updates));
                    top.panels[panel as usize].work += multiply_adds;
                }
            }
            sources.clear();
        }
        for (panel, later) in top.panels.iter_mut().zip(later) {
            let begin = top.updates.len() as u32;
            top.updates.extend(later);
            panel.updates = begin..top.updates.len() as u32;
        }
        top.substitution = Substitution::new(pattern, &columns, place, size, |row| {
            part_of[row as usize] == TOP
        })?;
        let blocks_len = blocks.blocks.len();
        resize_fallible(&mut top.work, size.saturating_mul(blocks_len), [0.0; LANES])?;
        resize_fallible(&mut top.largest, blocks_len, Largest::default())?;
        resize_fallible(&mut top.finite, blocks_len, true)?;
        (top.columns, top.blocks) = (columns, blocks);
        Ok(top)
    }

    fn list_visits(&mut self, parts: &[Part]) -> Result<(), SolverError> {
        let mut visits = vec![Vec::new(); self.blocks.blocks.len()];
        for (index, part) in parts.iter().enumerate() {
            for (number, visit) in part.visits.iter().enumerate() {
                visits[visit.block as usize].push((index as u32, number as u32));
                self.load_work += (visit.touched.1 - visit.touched.0) as usize * LANES;
            }
        }
        self.visit_ranges.push(0);
        for visits in visits {
            self.visits.extend(visits);
            self.visit_ranges.push(narrow(self.visits.len())?);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn refactor(
        &mut self,
        parts: &[Part],
        pattern: &Pattern<'_>,
        input: Input<'_>,
        factors: &Factors<'_>,
        pivot_alarm: Value,
        team: &mut WorkerTeam,
        pivots: &mut Pivots,
    ) -> Result<(), SolverError> {
        let size = self.columns.len();
        let count = self.blocks.blocks.len();
        let (work, largest) = (Shared::new(&mut self.work), Shared::new(&mut self.largest));
        let finite = Shared::new(&mut self.finite);
        let (entries, entry_ranges) = (&self.entries, &self.entry_ranges);
        let (visits, visit_ranges) = (&self.visits, &self.visit_ranges);

        // What the matrix holds there, and then every part's contribution.
        let refused = std::sync::Mutex::new(None);
        let gather = |index: usize| {
            // SAFETY: each block's lanes and record belong to one call.
            let (work, largest) = unsafe {
                (
                    work.slice_mut(index * size..(index + 1) * size),
                    &mut largest.slice_mut(index..index + 1)[0],
                )
            };
            *largest = Largest::default();
            let own = entry_ranges[index] as usize..entry_ranges[index + 1] as usize;
            if let Err(error) = load(&entries[own], input, work, &mut largest.input) {
                *refused
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(error);
                return;
            }
            let own = visit_ranges[index] as usize..visit_ranges[index + 1] as usize;
            for &(part, visit) in &visits[own] {
                let part = &parts[part as usize];
                let visit = &part.visits[visit as usize];
                largest.merge(&visit.largest);
                let touched = visit.touched.0 as usize..visit.touched.1 as usize;
                for (&row, contribution) in part.touched[touched.clone()]
                    .iter()
                    .zip(&part.contributions[touched])
                {
                    let target = &mut work[part.border[row as usize] as usize];
                    for (value, contribution) in target.iter_mut().zip(contribution) {
                        *value += contribution;
                    }
                }
            }
        };
        if self.load_work >= WORTH_SHARING_UPDATES {
            team.run(count, &gather);
        } else {
            (0..count).for_each(gather);
        }
        if let Some(error) = refused.into_inner().unwrap_or_default() {
            return Err(error);
        }

        let mut solved = [[0.0; LANES]; PANEL];
        for panel in &self.panels {
            for index in panel.blocks.start as usize..panel.blocks.end as usize {
                let block = self.blocks.blocks[index];
                // SAFETY: no other thread runs; the factors are the top's.
                vectorized(|| unsafe {
                    let work = work.slice_mut(index * size..(index + 1) * size);
                    let largest = &mut largest.slice_mut(index..index + 1)[0];
                    let own = self.blocks.apply(
                        block.updates,
                        work,
                        &mut solved,
                        &factors.u_vals,
                        &mut largest.reached,
                    );
                    if !(own && finite.slice(index..index + 1)[0]) {
                        return Err(SolverError::Overflow);
                    }
                    self.blocks.pivot(
                        block,
                        &self.columns,
                        pattern,
                        factors,
                        pivot_alarm,
                        largest,
                        work,
                        pivots,
                    )
                })?;
            }
            let updates = &self.updates[panel.updates.start as usize..panel.updates.end as usize];
            let blocks = &self.blocks;
            let update = |number: usize| {
                let (index, updates) = updates[number];
                let index = index as usize;
                // SAFETY: a panel updates a later block once, so its lanes,
                // its records and its slots belong to this call.
                vectorized(|| unsafe {
                    let mut solved = [[0.0; LANES]; PANEL];
                    let own = blocks.apply(
                        updates,
                        work.slice_mut(index * size..(index + 1) * size),
                        &mut solved,
                        &factors.u_vals,
                        &mut largest.slice_mut(index..index + 1)[0].reached,
                    );
                    if !own {
                        finite.set(index, false);
                    }
                });
            };
            if panel.work >= WORTH_SHARING_UPDATES {
                team.run(updates.len(), &update);
            } else {
                (0..updates.len()).for_each(update);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::{KluSolver, Replay};
    use super::*;
    use crate::team::SharedTeam;

    type Matrix = (Vec<usize>, Vec<usize>, Vec<Value>);

    fn random() -> impl FnMut() -> Value {
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as Value / (1_u64 << 53) as Value
        }
    }

    fn matrix(n: usize, neighbours: impl Fn(usize) -> Vec<usize>) -> Matrix {
        let mut unit = random();
        let (mut col_ptr, mut rows, mut values) = (vec![0], Vec::new(), Vec::new());
        for column in 0..n {
            let mut touched = neighbours(column);
            touched.push(column);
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

    /// A square grid with unequal conductances both ways, and columns that
    /// couple to rows across it, so that the factors fill in.
    fn grid(side: usize) -> Matrix {
        let n = side * side;
        matrix(n, |column| {
            let (x, y) = (column % side, column / side);
            let mut touched = vec![(column * 7 + 3) % n];
            touched.extend((x > 0).then(|| column - 1));
            touched.extend((x + 1 < side).then(|| column + 1));
            touched.extend((y > 0).then(|| column - side));
            touched.extend((y + 1 < side).then(|| column + side));
            touched
        })
    }

    /// A network that branches like a clock tree, neighbours coupled: large,
    /// and hardly any fill.
    fn branches(n: usize) -> Matrix {
        matrix(n, |column| {
            let mut touched = vec![(column ^ 1).min(n - 1)];
            touched.extend((column > 0).then(|| (column - 1) / 2));
            touched.extend(
                [2 * column + 1, 2 * column + 2]
                    .into_iter()
                    .filter(|&row| row < n),
            );
            touched
        })
    }

    fn factored((col_ptr, rows, values): &Matrix) -> KluSolver {
        let mut solver = KluSolver::new();
        solver.analyze(col_ptr.len() - 1, col_ptr, rows).unwrap();
        solver.factor(values).unwrap();
        solver
    }

    fn scaled(values: &[Value], pass: usize) -> Vec<Value> {
        (values.iter().enumerate())
            .map(|(index, value)| value * (1.0 + 1e-2 * ((index * 7919 + pass) % 97) as Value))
            .collect()
    }

    fn plan(solver: &KluSolver) -> &TreePlan {
        match &solver.replay {
            Replay::Planned(plan) => plan,
            other => panic!("no plan: {other:?}"),
        }
    }

    fn factors(solver: &KluSolver) -> Vec<u64> {
        (solver.l_vals.iter().chain(&solver.u_vals))
            .chain(&solver.u_diag_recip)
            .map(|value| value.to_bits())
            .collect()
    }

    /// Blocks change how fast a refactorization is and nothing else: every
    /// stored factor equals the column loop's over the same source order, and
    /// no value stays behind for the next pass. Zeroed inputs leave lanes
    /// with zero sources.
    #[test]
    fn blocks_leave_the_factors_of_the_column_loop() {
        for side in [2, 5, 13, 24] {
            let (col_ptr, rows, base) = grid(side);
            let n = side * side;
            let solver = || {
                let mut solver = factored(&(col_ptr.clone(), rows.clone(), base.clone()));
                // Blocks take the sources of a column in ascending order.
                for column in 0..n {
                    let span = solver.u_col_ptr[column]..solver.u_col_ptr[column + 1];
                    solver.u_rows[span].sort_unstable();
                }
                solver
            };
            let (mut columns, mut blocks) = (solver(), solver());
            columns.replay = Replay::Columns;
            let plan = TreePlan::of_parts(&blocks.pattern(), &vec![0; n], true).unwrap();
            assert!(plan.top.columns.is_empty() && plan.parts.len() == 1);
            blocks.replay = Replay::Planned(Box::new(plan));
            for pass in 0..6 {
                let mut values = scaled(&base, pass);
                if pass == 3 {
                    (values.iter_mut().filter(|value| value.abs() < 0.3))
                        .for_each(|value| *value = 0.0);
                }
                columns.refactor_keeping_nonzero_pivots(&values).unwrap();
                blocks.refactor_keeping_nonzero_pivots(&values).unwrap();
                assert_eq!(columns.l_vals, blocks.l_vals, "side {side} pass {pass}");
                assert_eq!(columns.u_vals, blocks.u_vals, "side {side} pass {pass}");
                assert_eq!(columns.u_diag_recip, blocks.u_diag_recip);
                assert_eq!(columns.diagnostics, blocks.diagnostics);
                assert_eq!(columns.lost_digits, blocks.lost_digits);
            }
        }
    }

    /// Shared factors multiply back to the matrix as closely as the column
    /// loop's do, their solutions satisfy it as closely, and both are the
    /// same bits for every size of team.
    #[test]
    fn shared_factors_are_accurate_and_do_not_depend_on_the_team() {
        for (name, matrix, filled) in [
            ("grid", grid(40), true),
            ("branches", branches(5000), false),
        ] {
            let n = matrix.0.len() - 1;
            let mut columns = factored(&matrix);
            columns.replay = Replay::Columns;
            let mut expected = Vec::new();
            for workers in [1, 2, 5] {
                let mut shared = factored(&matrix);
                shared.set_team(&SharedTeam::new(workers));
                for pass in 0..4 {
                    shared.refactor(&scaled(&matrix.2, pass)).unwrap();
                }
                let plan = plan(&shared);
                assert!(plan.parts.len() > 4 && plan.top.columns.len() > 2, "{name}");
                let blocks = |part: &Part| matches!(part.kernel, Kernel::Blocks { .. });
                assert!(
                    plan.parts.iter().all(|part| blocks(part) == filled),
                    "{name}"
                );
                let values = scaled(&matrix.2, 3);
                let mut bits = factors(&shared);
                let b: Vec<Value> = (0..n).map(|row| (row % 11) as Value - 5.0).collect();
                let mut solution = Vec::new();
                shared.solve(&b, &mut solution).unwrap();
                bits.extend(solution.iter().map(|value| value.to_bits()));
                let (mut left, mut gross) = (b.clone(), vec![0.0; n]);
                for (entries, unknown) in matrix.0.windows(2).zip(&solution) {
                    for entry in entries[0]..entries[1] {
                        let product = values[entry] * unknown;
                        left[matrix.1[entry]] -= product;
                        gross[matrix.1[entry]] += product.abs();
                    }
                }
                for (row, (left, gross)) in left.iter().zip(&gross).enumerate() {
                    let bound = 64.0 * Value::EPSILON * (gross + b[row].abs());
                    assert!(left.abs() <= bound, "{name}: {left:e} over {bound:e}");
                }
                if expected.is_empty() {
                    expected = bits;
                } else {
                    assert!(expected == bits, "{name} with {workers} workers");
                }

                // |A - LU| <= gamma |L||U| holds for elimination in any order
                // of its sums, gamma counting the sums' rounding.
                columns.refactor(&values).unwrap();
                for solver in [&columns, &shared] {
                    let pattern = solver.pattern();
                    for column in 0..n {
                        let (mut left, mut gross) = (vec![0.0; n], vec![0.0; n]);
                        for value in pattern.a_span(column) {
                            left[pattern.scatter[value] as usize] =
                                values[value] * solver.a_entry_scale[value];
                        }
                        let span = pattern.u_span(column);
                        for slot in span.start..=span.end {
                            let (source, u) = (solver.u_rows[slot] as usize, solver.u_vals[slot]);
                            let source = if slot == span.end { column } else { source };
                            left[source] -= u;
                            gross[source] += u.abs();
                            for entry in pattern.l_span(source) {
                                let product = solver.l_vals[entry] * u;
                                left[solver.l_rows[entry] as usize] -= product;
                                gross[solver.l_rows[entry] as usize] += product.abs();
                            }
                        }
                        let terms = span.len() as Value + 4.0;
                        for (left, gross) in left.iter().zip(&gross) {
                            let bound = 2.0 * terms * Value::EPSILON * gross;
                            assert!(left.abs() <= bound, "{name}: {left:e} over {bound:e}");
                        }
                    }
                }
            }
        }
    }

    /// A refused refactorization names the column loop's reason, wherever in
    /// the tree it is refused, and the plan serves the next values as if it
    /// had not happened.
    #[test]
    fn a_refused_refactorization_leaves_the_plan_usable() {
        for matrix in [grid(40), branches(5000)] {
            let base = &matrix.2;
            let mut shared = factored(&matrix);
            shared.set_team(&SharedTeam::new(3));
            for _ in 0..3 {
                shared.refactor(base).unwrap();
            }
            let expected = factors(&shared);
            let low = plan(&shared).parts[0].columns[0];
            let high = plan(&shared).top.columns[0];
            for column in [low, high] {
                let own = shared.pattern().a_span(column as usize);
                let changes: [&dyn Fn(Value) -> Value; 3] =
                    [&|_| Value::NAN, &|value| value * 1e308, &|_| 0.0];
                for change in changes {
                    let mut values = base.clone();
                    values[own.clone()]
                        .iter_mut()
                        .for_each(|value| *value = change(*value));
                    let mut columns = factored(&matrix);
                    columns.replay = Replay::Columns;
                    let reason = columns.refactor_keeping_nonzero_pivots(&values);
                    let refused = shared.refactor_keeping_nonzero_pivots(&values);
                    assert_eq!(format!("{refused:?}"), format!("{reason:?}"));
                    shared.factored = true;
                    shared.refactor(base).unwrap();
                    assert!(factors(&shared) == expected);
                }
            }
        }
    }

    /// Large or filled factors are planned from their second replay on, small
    /// sparse ones never are, and a new pivot search decides again.
    #[test]
    fn a_solver_plans_where_a_plan_pays() {
        let matrix = grid(40);
        let mut solver = factored(&matrix);
        solver.refactor(&matrix.2).unwrap();
        assert!(matches!(solver.replay, Replay::PlanNext));
        solver.refactor(&matrix.2).unwrap();
        assert!(matches!(solver.replay, Replay::Planned(_)));
        solver.invalidate_analysis();
        assert!(matches!(solver.replay, Replay::Undecided));

        let small = branches(100);
        let mut solver = factored(&small);
        for _ in 0..3 {
            solver.refactor(&small.2).unwrap();
        }
        assert!(matches!(solver.replay, Replay::Columns));
    }
}
