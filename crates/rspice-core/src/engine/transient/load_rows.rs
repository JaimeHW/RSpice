//! What the loads that evaluate every device once per iterate have in common:
//! [`Bsim4TransientLoad`] and [`NetworkLoad`].
//!
//! Such a load keeps the current of every device branch and terminal. A row of
//! the residual adds the currents of its node, and a matrix value the
//! conductances that fall on it, each in a fixed order. The rows and the
//! values are shared out in fixed pieces, so the number of threads changes
//! nothing in the result.

use std::ops::Range;

use rspice_matrix::SharedTeam;

use super::*;
use crate::NodeId;
use crate::circuit::TwoTerminalStamp;

/// Resistors or capacitors whose currents are taken as one piece of work.
pub(super) const BRANCHES_PER_BATCH: usize = 1024;
/// Residual rows summed as one piece of work.
pub(super) const ROWS_PER_BATCH: usize = 512;
/// Matrix values assembled as one piece of work.
const VALUES_PER_BATCH: usize = 4096;
/// Lists summed side by side; see [`in_rounds`].
const LISTS_PER_ROUND: usize = 64;

/// Relative to a row's summed products, twice the rounding floor the
/// assembled system's residual test grants it: beyond this, that test would
/// not accept the row either.
pub(super) const ROUNDING_IN_DOUBT: Value = 512.0 * Value::EPSILON;
/// Relative to the same, an eighth of that floor: what every row may be off by
/// where nothing but rounding is left. A volt's last bit across a milliohm is
/// that of a thousand amperes, and no iterate comes closer.
const ROUNDING_GRANTED: Value = 32.0 * Value::EPSILON;

/// The currents of a row's terms leave the node where this bit is set.
pub(super) const LEAVES: u32 = 1 << 31;

/// How a row's currents balance against its tolerance, best first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Balance {
    Within,
    /// Outside by no more than the rounding the assembled row would allow.
    Open,
    Outside,
}

/// What each row of the residual is judged by.
#[derive(Clone, Copy)]
pub(super) struct RowTolerance {
    /// The rows of nodes, which balance currents; the rest are voltages.
    pub(super) nodes: usize,
    pub(super) current: Value,
    pub(super) voltage: Value,
    pub(super) relative: Value,
    /// The share of a row's products that rounding may account for.
    pub(super) rounding: Value,
}

impl RowTolerance {
    /// The one an accepted step is held to.
    pub(super) fn of(engine: &Engine, nodes: usize) -> Self {
        Self {
            nodes,
            current: engine.current_abstol(),
            voltage: engine.voltage_abstol(),
            relative: engine.residual_reltol(),
            rounding: ROUNDING_IN_DOUBT,
        }
    }

    /// One every row meets, for a residual nobody judges.
    pub(super) const NONE: Self = Self {
        nodes: 0,
        current: Value::INFINITY,
        voltage: Value::INFINITY,
        relative: 0.0,
        rounding: 0.0,
    };

    /// Whether this is [`Self::NONE`].
    pub(super) fn accepts_all(&self) -> bool {
        self.current == Value::INFINITY && self.voltage == Value::INFINITY
    }

    /// Judge a `row` whose currents add up to `sum`. It is to be within its
    /// absolute tolerance plus the relative one of the row's own currents,
    /// the scale the assembled system would give it, and is left open while
    /// the rounding of its products could account for the rest. `products`
    /// are the sum of the row's matrix entries times the solution and that of
    /// their magnitudes.
    #[inline]
    pub(super) fn judge(
        &self,
        row: usize,
        sum: Value,
        products: impl FnOnce() -> (Value, Value),
    ) -> Balance {
        let absolute = if row < self.nodes {
            self.current
        } else {
            self.voltage
        };
        if sum.abs() <= absolute {
            return Balance::Within;
        }
        let (product, gross) = products();
        let scale = product.abs().max((product + sum).abs());
        let tolerance = absolute + self.relative * scale;
        if sum.abs() <= tolerance + ROUNDING_GRANTED.min(self.rounding) * gross {
            Balance::Within
        } else if sum.abs() > tolerance + self.rounding * gross {
            Balance::Outside
        } else {
            Balance::Open
        }
    }
}

/// Rows of entries, end to end.
#[derive(Default)]
pub(super) struct Rows<T> {
    start: Vec<u32>,
    entries: Vec<T>,
}

impl<T> Rows<T> {
    pub(super) fn of(rows: Vec<Vec<T>>) -> Self {
        let mut start = Vec::with_capacity(rows.len() + 1);
        let mut entries = Vec::new();
        start.push(0);
        for row in rows {
            entries.extend(row);
            start.push(entries.len() as u32);
        }
        Self { start, entries }
    }

    /// Every row's number and entries.
    pub(super) fn iter(&self) -> impl Iterator<Item = (u32, &[T])> {
        (0..self.start.len() - 1).map(|row| (row as u32, self.row(row)))
    }

    #[inline]
    pub(super) fn row(&self, row: usize) -> &[T] {
        &self.entries[self.start[row] as usize..self.start[row + 1] as usize]
    }
}

/// The entries of lists, each with its list, in rounds: the first of every
/// list, then the second of every list that has one, and so on.
///
/// One loop goes through them all. It is not left and entered again at every
/// list's end, which a processor cannot foretell, and a sum does not wait for
/// the one just before it, which is another list's. Each list's own entries
/// stay in their order, and so their sum stays the same to the last bit.
pub(super) fn in_rounds<'a, T: Copy + 'a>(
    lists: impl Iterator<Item = (u32, &'a [T])>,
) -> Vec<(u32, T)> {
    let lists: Vec<_> = lists.collect();
    let mut entries = Vec::new();
    // What a round goes through is to stay in the first cache.
    for lists in lists.chunks(LISTS_PER_ROUND) {
        let rounds = lists.iter().map(|(_, list)| list.len()).max().unwrap_or(0);
        for round in 0..rounds {
            let entry = |&(list, of): &(u32, &[T])| Some((list, *of.get(round)?));
            entries.extend(lists.iter().filter_map(entry));
        }
    }
    entries
}

/// `value`, negated where `mark` has the bit of [`LEAVES`] set. A branch would
/// be foretold wrongly half the time.
#[inline]
pub(super) fn negated_where_marked(value: Value, mark: u32) -> Value {
    Value::from_bits(value.to_bits() ^ (u64::from(mark & LEAVES) << 32))
}

/// The columns and offsets of the values a matrix stores in each row.
pub(super) fn stored_columns(size: usize, stored: &[(usize, usize, Value)]) -> Rows<(u32, u32)> {
    let mut rows = vec![Vec::new(); size];
    for (offset, &(row, column, _)) in stored.iter().enumerate() {
        rows[row].push((column as u32, offset as u32));
    }
    Rows::of(rows)
}

/// The sum of a row's products of `values` and `solution`, and that of their
/// magnitudes.
#[inline]
pub(super) fn row_products(
    columns: &[(u32, u32)],
    values: &[Value],
    solution: &[Value],
) -> (Value, Value) {
    let (mut product, mut gross) = (0.0, 0.0);
    for &(column, offset) in columns {
        let term: Value = values[offset as usize] * solution[column as usize];
        product += term;
        gross += term.abs();
    }
    (product, gross)
}

/// Have the rows of the two nodes each branch joins take its current, which
/// is kept at `first` and on.
pub(super) fn add_branch_terms(
    row_terms: &mut [Vec<u32>],
    first: usize,
    branches: impl IntoIterator<Item = (NodeId, NodeId)>,
) {
    for (branch, (positive, negative)) in (first..).zip(branches) {
        if positive == negative {
            continue;
        }
        if positive > 0 {
            row_terms[positive - 1].push(branch as u32 | LEAVES);
        }
        if negative > 0 {
            row_terms[negative - 1].push(branch as u32);
        }
    }
}

/// The sum of the currents in a row's `terms` into its node, on top of `sum`.
#[inline]
pub(super) fn add_currents(mut sum: Value, terms: &[u32], currents: &[Value]) -> Value {
    for &term in terms {
        let current = currents[(term & !LEAVES) as usize];
        sum += negated_where_marked(current, term);
    }
    sum
}

/// The nodes each stamp joins.
pub(super) fn nodes_of(stamps: &[TwoTerminalStamp]) -> Vec<[u32; 2]> {
    let nodes = |stamp: &TwoTerminalStamp| [stamp.pp.row as u32, stamp.nn.row as u32];
    stamps.iter().map(nodes).collect()
}

/// The voltage from the first of `nodes` to the second.
#[inline]
pub(super) fn across(solution: &[Value], nodes: [u32; 2]) -> Value {
    let [positive, negative] = nodes.map(|node| match node as usize {
        0 => 0.0,
        node => solution[node - 1],
    });
    positive - negative
}

/// Split the first `count` elements off `rest`.
pub(super) fn take<'a, T>(rest: &mut &'a mut [T], count: usize) -> &'a mut [T] {
    let (taken, left) = std::mem::take(rest).split_at_mut(count);
    *rest = left;
    taken
}

/// Run `work` as compiled for 256-bit vectors where the processor has them.
/// AVX2 has no fused multiply-add, so the arithmetic is the portable build's.
#[inline(always)]
pub(super) fn vectorized<R>(work: impl FnOnce() -> R) -> R {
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

/// Do `work` on every piece: shared among `team`, or without one in order on
/// the calling thread.
#[inline]
pub(super) fn share<T: Send>(
    team: Option<&SharedTeam>,
    pieces: impl Iterator<Item = T>,
    work: impl Fn(T) + Sync,
) {
    let Some(team) = team else {
        return pieces.for_each(work);
    };
    let mut pieces: Vec<_> = pieces.map(Some).collect();
    team.lock().for_each_mut(&mut pieces, |_, piece| {
        if let Some(piece) = piece.take() {
            work(piece);
        }
    });
}

/// The matrix values the devices add to, and what they add to each.
pub(super) struct DeviceEntries {
    /// The offsets devices add to, ascending, and where the sources of each
    /// begin.
    touched: Vec<u32>,
    start: Vec<u32>,
    sources: Vec<u32>,
    ranges: Vec<ValueRange>,
}

/// A stretch of the matrix values and the offsets in it devices add to.
pub(super) struct ValueRange {
    pub(super) values: Range<usize>,
    touched: Range<usize>,
}

impl DeviceEntries {
    /// Of `(offset, source)` pairs into a matrix of `values`: the source, an
    /// index of the caller's, is added to the value at the offset.
    pub(super) fn of(mut entries: Vec<(u32, u32)>, values: usize) -> Self {
        entries.sort_by_key(|&(offset, _)| offset);
        let (mut touched, mut start) = (Vec::new(), Vec::new());
        for (index, &(offset, _)) in entries.iter().enumerate() {
            if touched.last() != Some(&offset) {
                touched.push(offset);
                start.push(index as u32);
            }
        }
        start.push(entries.len() as u32);
        let ranges = (0..values)
            .step_by(VALUES_PER_BATCH)
            .map(|first| {
                let end = values.min(first + VALUES_PER_BATCH);
                let below = |limit: usize| touched.partition_point(|&at| (at as usize) < limit);
                ValueRange {
                    values: first..end,
                    touched: below(first)..below(end),
                }
            })
            .collect();
        Self {
            touched,
            start,
            sources: entries.into_iter().map(|(_, source)| source).collect(),
            ranges,
        }
    }

    /// The stretches of the values, in order.
    pub(super) fn ranges(&self) -> &[ValueRange] {
        &self.ranges
    }

    /// Each value devices add to, by its offset, with each source of what they
    /// add, as [`in_rounds`] orders them.
    pub(super) fn in_rounds(&self) -> Vec<(u32, u32)> {
        let sources =
            |at: usize| &self.sources[self.start[at] as usize..self.start[at + 1] as usize];
        in_rounds((self.touched.iter().enumerate()).map(|(at, &offset)| (offset, sources(at))))
    }

    /// Each place within `range`'s values devices add to, with the sources
    /// of what they add.
    #[inline]
    pub(super) fn within<'a>(
        &'a self,
        range: &ValueRange,
    ) -> impl Iterator<Item = (usize, &'a [u32])> + use<'a> {
        let first = range.values.start;
        range.touched.clone().map(move |entry| {
            let sources = self.start[entry] as usize..self.start[entry + 1] as usize;
            (self.touched[entry] as usize - first, &self.sources[sources])
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_keep_the_order_within_each_list() {
        let lists: Vec<Vec<u32>> = (0..2 * LISTS_PER_ROUND as u32 + 3)
            .map(|list| (0..list % 5).collect())
            .collect();
        let numbered = (0..).zip(lists.iter().map(Vec::as_slice));
        let mut found = vec![Vec::new(); lists.len()];
        for (list, entry) in in_rounds(numbered) {
            found[list as usize].push(entry);
        }
        assert_eq!(found, lists);
    }

    #[test]
    fn a_mark_negates_every_value() {
        for value in [1.5, -2.0, 0.0, -0.0, Value::INFINITY, 5e-324] {
            assert_eq!(negated_where_marked(value, 7).to_bits(), value.to_bits());
            let negated = negated_where_marked(value, LEAVES | 7);
            assert_eq!(negated.to_bits(), (-value).to_bits());
        }
    }
}
