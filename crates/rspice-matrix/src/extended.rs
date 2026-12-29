//! Sparse LU in twice the working precision, for the systems whose pivots
//! cancel to less than a double's rounding: two links of 1e13 S that tie a
//! node to picosiemens.
//!
//! [`crate::StaticMatrix`] knows each stamped sum as a pair of doubles. The
//! elimination works on those pairs in double-double arithmetic (Dekker 1971;
//! Joldes, Muller and Popescu 2017), so its own rounding is no larger than
//! what the stamps leave open. Its pivots are the largest of their columns in
//! the values at hand, never those of an earlier solve: the same system always
//! has the same answer. Only the pattern of the factors is kept, up to the
//! first step whose pivot moves. The columns are ordered for pivots found
//! anywhere, as [`crate::partial_pivot`] orders them.
//!
//! The answer is refined on the same factors with residuals kept to four
//! doubles (Carson and Higham 2018), until each unknown stands to its last
//! digit. The answer itself is kept to three: nodes that a link of 1e27 S ties
//! differ by less than a pair of doubles shows of their voltages, and the link
//! would turn that rounding into microamperes. The refinement also shows a
//! system the pivots alone would pass: where one of them is all rounding, the
//! corrections do not shrink.

use crate::klu::{CANCELLED_PIVOT_RATIO, FillOrdering, KluSolver, btf_fill_order, fill_order};
use crate::{SolverError, Value};

/// The share of its column's largest entry below which a pivot of exact sums
/// is singular. A pair of doubles holds a sum to the square of the rounding
/// unit; this leaves the margin over it that [`CANCELLED_PIVOT_RATIO`] leaves
/// over the rounding unit itself. Sums known only as rounded are taken as they
/// read, and the corrections alone tell whether their pivots hold.
const LEAST_PIVOT: Value = Value::EPSILON * CANCELLED_PIVOT_RATIO;

/// The most times one answer is taken through the factors. Each pass gains the
/// digits by which the factors are better than their worst pivot, so a system
/// that needs more has a pivot good for less than two bits.
const MAX_PASSES: usize = 30;

/// Room for the four terms of a residual below the smallest normal double.
const RESIDUAL_LIFT: Value = Value::from_bits((1023 + 256) << 52);

/// A number as the unevaluated sum of two doubles, the second at most half a
/// unit in the last place of the first.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Wide {
    hi: Value,
    lo: Value,
}

/// `a + b` as a rounded sum and its exact error (Knuth).
#[inline(always)]
fn two_sum(a: Value, b: Value) -> (Value, Value) {
    let sum = a + b;
    let b_virtual = sum - a;
    (sum, (a - (sum - b_virtual)) + (b - b_virtual))
}

/// `a * b` as a rounded product and its exact error, with a fused multiply-add
/// where the processor has one, and by Veltkamp's halves where it has not.
/// Both give the same two numbers.
#[inline(always)]
fn two_product<const FMA: bool>(a: Value, b: Value) -> (Value, Value) {
    let product = a * b;
    if FMA {
        return (product, a.mul_add(b, -product));
    }
    let halves = |value: Value| {
        let scaled = 134_217_729.0 * value;
        let hi = scaled - (scaled - value);
        (hi, value - hi)
    };
    let ((a_hi, a_lo), (b_hi, b_lo)) = (halves(a), halves(b));
    let error = ((a_hi * b_hi - product) + a_hi * b_lo + a_lo * b_hi) + a_lo * b_lo;
    (product, error)
}

impl Wide {
    const ZERO: Self = Self { hi: 0.0, lo: 0.0 };

    /// The sum of an entry's stamps. Its rounded part is zero where all but
    /// what it lost cancelled.
    #[inline(always)]
    fn of_sum((values, values_lo): (&[Value], &[Value]), index: usize) -> Self {
        let rest = values_lo.get(index).copied().unwrap_or(0.0);
        let (hi, lo) = two_sum(values[index], rest);
        Self { hi, lo }
    }

    /// `hi + lo`, for `|hi| >= |lo|` (Dekker).
    #[inline(always)]
    fn normalized(hi: Value, lo: Value) -> Self {
        let sum = hi + lo;
        Self {
            hi: sum,
            lo: lo - (sum - hi),
        }
    }

    #[inline(always)]
    fn plus(self, other: Self) -> Self {
        let (sum, error) = two_sum(self.hi, other.hi);
        let (tail, tail_error) = two_sum(self.lo, other.lo);
        let sum = Self::normalized(sum, error + tail);
        Self::normalized(sum.hi, sum.lo + tail_error)
    }

    #[inline(always)]
    fn times<const FMA: bool>(self, other: Self) -> Self {
        let (product, error) = two_product::<FMA>(self.hi, other.hi);
        Self::normalized(product, error + (self.hi * other.lo + self.lo * other.hi))
    }

    /// `self - a * b`.
    #[inline(always)]
    fn minus_product<const FMA: bool>(self, a: Self, b: Self) -> Self {
        let product = a.times::<FMA>(b);
        self.plus(Self {
            hi: -product.hi,
            lo: -product.lo,
        })
    }

    /// `1 / self`, by one Newton step from the rounded reciprocal.
    #[inline(always)]
    fn reciprocal<const FMA: bool>(self) -> Self {
        let near = Self {
            hi: 1.0 / self.hi,
            lo: 0.0,
        };
        let one = Self { hi: 1.0, lo: 0.0 };
        let rest = one.minus_product::<FMA>(self, near);
        near.plus(near.times::<FMA>(rest))
    }

    /// `self` times a power of two.
    #[inline(always)]
    fn scaled(self, scale: Value) -> Self {
        Self {
            hi: self.hi * scale,
            lo: self.lo * scale,
        }
    }
}

/// A sum kept to four doubles, the largest first.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct LongSum([Value; 4]);

impl LongSum {
    /// Round a pair of independently accumulated dot products only after
    /// their leading terms have had a chance to cancel.
    #[inline]
    pub(crate) fn combined(self, other: Self) -> Value {
        self.rounded().plus(other.rounded()).hi
    }

    #[inline]
    pub(crate) fn add_product(&mut self, a: Value, b: Value) {
        if a != 0.0 && b != 0.0 {
            let (product, error) = two_product::<true>(a, b);
            self.add(product);
            if error != 0.0 {
                self.add(error);
            }
        }
    }

    #[inline(always)]
    pub(crate) fn add(&mut self, mut term: Value) {
        for part in &mut self.0[..3] {
            (*part, term) = two_sum(*part, term);
        }
        self.0[3] += term;
    }

    /// A large correction can cancel the leading component, leaving
    /// the largest term in a lower slot. The convergence test reads
    /// the first slot and the next residual reads only the first three.
    #[inline]
    fn renormalize(&mut self) {
        for first in 0..3 {
            for i in (first..3).rev() {
                (self.0[i], self.0[i + 1]) = two_sum(self.0[i], self.0[i + 1]);
            }
        }
    }

    /// Subtract `a` times the first three doubles of `x` without rounding a
    /// product.
    #[inline(always)]
    fn subtract_product<const FMA: bool>(&mut self, a: Wide, x: &Self) {
        for &x in &x.0[..3] {
            for a in [a.hi, a.lo] {
                let (product, error) = two_product::<FMA>(-a, x);
                self.add(product);
                self.add(error);
            }
        }
    }

    #[inline(always)]
    fn rounded(self) -> Wide {
        let [a, b, c, d] = self.0;
        let (b, c) = two_sum(b, c + d);
        let (a, b) = two_sum(a, b);
        Wide::normalized(a, b + c)
    }
}

/// The power of two next below `1 / largest`, within the range whose products
/// with a double neither vanish nor overflow.
fn binary_scale(largest: Value) -> Value {
    let least = Value::MIN_POSITIVE / Value::EPSILON;
    let exponent = largest.clamp(least, 1.0 / least).to_bits() & Value::INFINITY.to_bits();
    1.0 / Value::from_bits(exponent)
}

/// Whether to solve `A x = b` or `A^T x = b`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Side {
    Normal,
    Transpose,
}

impl Side {
    /// The equation and the unknown an entry of the matrix ties.
    #[inline(always)]
    fn of(self, row: usize, column: usize) -> (usize, usize) {
        match self {
            Self::Normal => (row, column),
            Self::Transpose => (column, row),
        }
    }
}

/// Double-double factors of one matrix pattern.
#[derive(Debug, Default)]
pub(crate) struct ExtendedLu {
    col_ptr: Vec<usize>,
    rows: Vec<u32>,
    /// The column each step eliminates.
    order: Vec<u32>,
    row_scale: Vec<Value>,
    col_scale: Vec<Value>,
    /// The row each step pivots on, and the step of each row or `u32::MAX`.
    pivot_rows: Vec<u32>,
    steps: Vec<u32>,
    /// L by steps, its rows as the matrix numbers them, the pivot's own first.
    l_ptr: Vec<usize>,
    l_rows: Vec<u32>,
    l: Vec<Wide>,
    /// U by steps, without the pivots, in an order that eliminates.
    u_ptr: Vec<usize>,
    u_steps: Vec<u32>,
    u: Vec<Wide>,
    pivot_reciprocals: Vec<Wide>,
    /// The sums the factors are of; empty while they are of none.
    factored: Vec<Value>,
    factored_lo: Vec<Value>,
    /// Zero between any two columns and any two solves.
    work: Vec<Wide>,
    by_step: Vec<Wide>,
    answer: Vec<LongSum>,
    correction: Vec<Wide>,
    residual: Vec<Wide>,
    sums: Vec<LongSum>,
    flags: Vec<u32>,
    reach: Vec<u32>,
    candidates: Vec<u32>,
    /// A change to differential coordinates can leave a well-determined
    /// current hundreds of orders below the largest unknown.
    pub(crate) resolve_small_currents: bool,
    stack: Vec<(u32, usize)>,
}

impl ExtendedLu {
    pub(crate) fn new(n: usize, col_ptr: &[usize], row_idx: &[usize]) -> Result<Self, SolverError> {
        let order = match btf_fill_order(n, col_ptr, row_idx, FillOrdering::AnyPivots)? {
            Some(blocks) => blocks.col_perm,
            None => fill_order(n, col_ptr, row_idx, FillOrdering::AnyPivots)?,
        };
        let narrow = |indices: &[usize]| indices.iter().map(|&index| index as u32).collect();
        Ok(Self {
            col_ptr: col_ptr.to_vec(),
            rows: narrow(row_idx),
            order: narrow(&order),
            row_scale: vec![0.0; n],
            col_scale: vec![0.0; n],
            steps: vec![u32::MAX; n],
            l_ptr: vec![0],
            u_ptr: vec![0],
            work: vec![Wide::ZERO; n],
            by_step: vec![Wide::ZERO; n],
            correction: vec![Wide::ZERO; n],
            flags: vec![0; n],
            ..Self::default()
        })
    }

    /// Solve the system of the sums `values + values_lo` for `rhs`. The
    /// factors of the last call serve while the sums have not changed.
    ///
    /// `values_lo` is empty for sums known only as rounded. Every unknown of
    /// the answer stands to its last digit, or as far as exact sums settle it:
    /// a current of picoamperes through ties of 1e23 S does not to the last. A
    /// system that leaves an unknown open in twice the working precision is
    /// singular; `solution` then keeps what it held.
    pub(crate) fn solve(
        &mut self,
        sums: (&[Value], &[Value]),
        rhs: &[Value],
        side: Side,
        solution: &mut [Value],
    ) -> Result<(), SolverError> {
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("fma") {
            // SAFETY: the processor has FMA, the one requirement of the call.
            return unsafe { self.solve_fused(sums, rhs, side, solution) };
        }
        self.solve_with::<false>(sums, rhs, side, solution)
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "fma")]
    fn solve_fused(
        &mut self,
        sums: (&[Value], &[Value]),
        rhs: &[Value],
        side: Side,
        solution: &mut [Value],
    ) -> Result<(), SolverError> {
        self.solve_with::<true>(sums, rhs, side, solution)
    }

    #[inline(always)]
    fn solve_with<const FMA: bool>(
        &mut self,
        (values, values_lo): (&[Value], &[Value]),
        rhs: &[Value],
        side: Side,
        solution: &mut [Value],
    ) -> Result<(), SolverError> {
        if self.factored != values || self.factored_lo != values_lo {
            self.factored.clear();
            self.factor::<FMA>((values, values_lo))?;
            self.factored.extend_from_slice(values);
            self.factored_lo.clear();
            self.factored_lo.extend_from_slice(values_lo);
        }
        // A right-hand side near one keeps the products and their errors
        // within the range of a double.
        let scale = binary_scale(rhs.iter().fold(0.0, |m: Value, value| m.max(value.abs())));
        self.residual.clear();
        self.residual.extend(rhs.iter().map(|&value| Wide {
            hi: value * scale,
            lo: 0.0,
        }));
        self.answer.clear();
        self.answer.resize(rhs.len(), LongSum::default());
        let exact = !values_lo.is_empty();
        let mut moved_before = Value::INFINITY;
        let mut lifted = false;
        for pass in 0..MAX_PASSES {
            self.substitute::<FMA>(side);
            if lifted {
                for correction in &mut self.correction {
                    *correction = correction.scaled(RESIDUAL_LIFT.recip());
                }
                lifted = false;
            }
            let mut largest: Value = 0.0;
            for (value, correction) in self.answer.iter_mut().zip(&self.correction) {
                value.add(correction.hi);
                value.add(correction.lo);
                if pass != 0 && correction.hi.abs() > 0.25 * value.0[0].abs() {
                    value.renormalize();
                }
                largest = largest.max(value.0[0].abs());
                if !(value.0[0] / scale).is_finite() {
                    return Err(SolverError::Overflow);
                }
            }
            // An unknown that is zero but for rounding is corrected by as
            // much as it reads, at a size nothing beside it tells from zero.
            let least = Value::EPSILON * Value::EPSILON * largest;
            let stands = |value: &LongSum, moved: &Wide| {
                moved.hi.abs() <= 0.5 * Value::EPSILON * value.0[0].abs()
            };
            let mut unknowns = self.answer.iter().zip(&self.correction);
            let steady =
                unknowns.all(|(value, moved)| stands(value, moved) || moved.hi.abs() <= least);
            if steady && !self.resolve_small_currents {
                for (value, moved) in self.answer.iter_mut().zip(&self.correction) {
                    if !stands(value, moved) && value.0[0].abs() <= least {
                        *value = LongSum::default();
                    }
                }
                self.publish(scale, solution);
                return Ok(());
            }
            let moved = self.equilibrated_size(side, |factors, index| factors.correction[index].hi);
            self.find_residual::<FMA>((values, values_lo), rhs, scale, side);
            if self.resolve_small_currents {
                if self.settled_rows(rhs, scale, side, steady) && steady {
                    self.publish(scale, solution);
                    return Ok(());
                }
                if steady
                    && !exact
                    && self
                        .residual
                        .iter()
                        .all(|r| r.hi.abs() < Value::MIN_POSITIVE)
                {
                    lifted = self.lift_residual::<FMA>(values, rhs, scale, side, largest);
                }
            }
            // The pivots of exact sums have been held against their rounding,
            // so a pass that gains nothing more has reached it.
            if exact && moved > 0.5 * moved_before && self.residual_is_rounding(rhs, scale, side) {
                self.publish(scale, solution);
                return Ok(());
            }
            moved_before = moved;
        }
        Err(SolverError::SingularMatrix)
    }

    /// Equilibration can round a subnormal residual to zero before it
    /// reaches the factors. Recompute the products too, since rounding a
    /// single one here can reverse the sign of the remaining correction.
    /// Return to the original units before checking convergence again.
    fn lift_residual<const FMA: bool>(
        &mut self,
        values: &[Value],
        rhs: &[Value],
        scale: Value,
        side: Side,
        largest: Value,
    ) -> bool {
        // Leave room for the split in the unfused product as well.
        const LIMIT: Value = Value::MAX / RESIDUAL_LIFT / 268_435_456.0;
        if scale > LIMIT || largest > LIMIT || !self.sums.iter().all(|sum| sum.0[0] <= LIMIT) {
            return false;
        }
        let rescale = |answer: &mut [LongSum], factor: Value| {
            for value in answer {
                for part in &mut value.0 {
                    *part *= factor;
                }
            }
        };
        rescale(&mut self.answer, RESIDUAL_LIFT);
        let scale = scale * RESIDUAL_LIFT;
        self.find_residual::<FMA>((values, &[]), rhs, scale, side);
        self.settled_rows(rhs, scale, side, true);
        rescale(&mut self.answer, RESIDUAL_LIFT.recip());
        true
    }

    fn publish(&self, scale: Value, solution: &mut [Value]) {
        for (solution, value) in solution.iter_mut().zip(&self.answer) {
            *solution = value.rounded().hi / scale;
        }
    }

    /// The largest of a value of each unknown, measured on the equilibrated
    /// system.
    fn equilibrated_size(&self, side: Side, value: impl Fn(&Self, usize) -> Value) -> Value {
        let scale = match side {
            Side::Normal => &self.col_scale,
            Side::Transpose => &self.row_scale,
        };
        scale
            .iter()
            .enumerate()
            .fold(0.0, |m: Value, (index, scale)| {
                m.max((value(self, index) / scale).abs())
            })
    }

    /// Put the size of each equation's terms at the answer into `sums`, and
    /// one more than their number beside it.
    fn size_equations(&mut self, side: Side) {
        self.sums.clear();
        self.sums
            .resize(self.order.len(), LongSum([0.0, 1.0, 0.0, 0.0]));
        for (column, span) in self.col_ptr.windows(2).enumerate() {
            for index in span[0]..span[1] {
                let (equation, unknown) = side.of(self.rows[index] as usize, column);
                let [size, count, ..] = &mut self.sums[equation].0;
                *size += (self.factored[index] * self.answer[unknown].0[0]).abs();
                *count += 1.0;
            }
        }
    }

    // A small correction beside the largest unknown need not be small
    // in its own KCL row. Require local accuracy before publishing. During
    // refinement, feeding the roundoff of an already resolved row through
    // a very weak return can swamp every current still to be determined.
    fn settled_rows(&mut self, rhs: &[Value], scale: Value, side: Side, steady: bool) -> bool {
        self.size_equations(side);
        let tolerance = if steady {
            8. * Value::EPSILON
        } else {
            Value::EPSILON * Value::EPSILON
        };
        let mut settled = true;
        for ((residual, rhs), LongSum([size, ..])) in
            self.residual.iter_mut().zip(rhs).zip(&self.sums)
        {
            let gross = size + (rhs * scale).abs();
            if gross.is_finite() && residual.hi.abs() <= tolerance * gross {
                *residual = Wide::ZERO;
            } else {
                settled = false;
            }
        }
        settled
    }

    /// Whether the residual at hand is no more than a change of the sums
    /// within the square of the rounding unit makes of it.
    fn residual_is_rounding(&mut self, rhs: &[Value], scale: Value, side: Side) -> bool {
        self.size_equations(side);
        let mut equations = self.residual.iter().zip(rhs).zip(&self.sums);
        equations.all(|((residual, rhs), LongSum([size, ..]))| {
            residual.hi.abs() <= Value::EPSILON * Value::EPSILON * (size + (rhs * scale).abs())
        })
    }

    /// Whether rounding the matrix's entries could move the last answer by
    /// more than its size, both measured on the equilibrated system. A net
    /// that nothing holds gives such a system, and an answer of 1e15 V.
    pub(crate) fn is_open_to_rounding(&mut self, side: Side) -> bool {
        self.size_equations(side);
        for (residual, LongSum([size, count, ..])) in self.residual.iter_mut().zip(&self.sums) {
            *residual = Wide {
                hi: count * Value::EPSILON * size,
                lo: 0.0,
            };
        }
        self.substitute::<false>(side);
        self.equilibrated_size(side, |factors, index| factors.correction[index].hi)
            > self.equilibrated_size(side, |factors, index| factors.answer[index].0[0])
    }

    /// `rhs - A x` for the answer at hand, the products and their sum kept to
    /// four doubles.
    #[inline(always)]
    fn find_residual<const FMA: bool>(
        &mut self,
        sums: (&[Value], &[Value]),
        rhs: &[Value],
        scale: Value,
        side: Side,
    ) {
        self.sums.clear();
        self.sums.extend(
            rhs.iter()
                .map(|&value| LongSum([value * scale, 0.0, 0.0, 0.0])),
        );
        for (column, span) in self.col_ptr.windows(2).enumerate() {
            for index in span[0]..span[1] {
                let (equation, unknown) = side.of(self.rows[index] as usize, column);
                self.sums[equation]
                    .subtract_product::<FMA>(Wide::of_sum(sums, index), &self.answer[unknown]);
            }
        }
        for (residual, sum) in self.residual.iter_mut().zip(&self.sums) {
            *residual = sum.rounded();
        }
    }

    /// Solve for the residual at hand on the factors, into `correction`.
    #[inline(always)]
    fn substitute<const FMA: bool>(&mut self, side: Side) {
        let n = self.order.len();
        let Self {
            order,
            row_scale,
            col_scale,
            pivot_rows,
            l_ptr,
            l_rows,
            l,
            u_ptr,
            u_steps,
            u,
            pivot_reciprocals,
            by_step,
            correction,
            residual,
            ..
        } = self;
        match side {
            Side::Normal => {
                for (value, &scale) in residual.iter_mut().zip(&*row_scale) {
                    *value = value.scaled(scale);
                }
                for step in 0..n {
                    let known = residual[pivot_rows[step] as usize];
                    by_step[step] = known;
                    if known.hi != 0.0 {
                        let below = l_ptr[step] + 1..l_ptr[step + 1];
                        for (&row, &factor) in l_rows[below.clone()].iter().zip(&l[below]) {
                            let value = &mut residual[row as usize];
                            *value = value.minus_product::<FMA>(known, factor);
                        }
                    }
                }
                for step in (0..n).rev() {
                    let known = by_step[step].times::<FMA>(pivot_reciprocals[step]);
                    if known.hi != 0.0 {
                        let above = u_ptr[step]..u_ptr[step + 1];
                        for (&earlier, &factor) in u_steps[above.clone()].iter().zip(&u[above]) {
                            let value = &mut by_step[earlier as usize];
                            *value = value.minus_product::<FMA>(known, factor);
                        }
                    }
                    let column = order[step] as usize;
                    correction[column] = known.scaled(col_scale[column]);
                }
            }
            Side::Transpose => {
                for step in 0..n {
                    let column = order[step] as usize;
                    let mut value = residual[column].scaled(col_scale[column]);
                    let above = u_ptr[step]..u_ptr[step + 1];
                    for (&earlier, &factor) in u_steps[above.clone()].iter().zip(&u[above]) {
                        value = value.minus_product::<FMA>(by_step[earlier as usize], factor);
                    }
                    by_step[step] = value.times::<FMA>(pivot_reciprocals[step]);
                }
                for step in (0..n).rev() {
                    let mut value = by_step[step];
                    let below = l_ptr[step] + 1..l_ptr[step + 1];
                    for (&row, &factor) in l_rows[below.clone()].iter().zip(&l[below]) {
                        value = value.minus_product::<FMA>(correction[row as usize], factor);
                    }
                    correction[pivot_rows[step] as usize] = value;
                }
                for (value, &scale) in correction.iter_mut().zip(&*row_scale) {
                    *value = value.scaled(scale);
                }
            }
        }
    }

    /// Scale each column and then each row to a largest entry between one and
    /// two, by powers of two so that no sum is rounded.
    fn equilibrate(&mut self, sums: (&[Value], &[Value])) -> Result<(), SolverError> {
        self.row_scale.fill(0.0);
        for (column, span) in self.col_ptr.windows(2).enumerate() {
            let entries = span[0]..span[1];
            let mut largest: Value = 0.0;
            for index in entries.clone() {
                let entry = Wide::of_sum(sums, index).hi;
                if !entry.is_finite() {
                    return Err(SolverError::Overflow);
                }
                largest = largest.max(entry.abs());
            }
            if largest == 0.0 {
                return Err(SolverError::SingularMatrix);
            }
            let scale = binary_scale(largest);
            self.col_scale[column] = scale;
            for index in entries {
                let largest = &mut self.row_scale[self.rows[index] as usize];
                *largest = largest.max((Wide::of_sum(sums, index).hi * scale).abs());
            }
        }
        for scale in &mut self.row_scale {
            if *scale == 0.0 {
                return Err(SolverError::SingularMatrix);
            }
            *scale = binary_scale(*scale);
        }
        Ok(())
    }

    /// Forget the pattern of the factors from `step` on.
    fn forget_steps_from(&mut self, step: usize) {
        for row in self.pivot_rows.drain(step..) {
            self.steps[row as usize] = u32::MAX;
        }
        self.l_ptr.truncate(step + 1);
        self.u_ptr.truncate(step + 1);
        let (l_len, u_len) = (self.l_ptr[step], self.u_ptr[step]);
        self.l_rows.truncate(l_len);
        self.l.truncate(l_len);
        self.u_steps.truncate(u_len);
        self.u.truncate(u_len);
        self.pivot_reciprocals.truncate(step);
    }

    /// Append the pattern of the next step: the earlier steps that eliminate
    /// its column and the rows it can pivot on.
    fn search(&mut self, step: usize) {
        let stamp = step as u32 + 1;
        let column = self.order[step] as usize;
        self.reach.clear();
        self.candidates.clear();
        for &row in &self.rows[self.col_ptr[column]..self.col_ptr[column + 1]] {
            if self.flags[row as usize] != stamp {
                KluSolver::dfs_reach(
                    row,
                    stamp,
                    &mut self.flags,
                    &self.steps,
                    &self.l_ptr,
                    &self.l_rows,
                    &mut self.stack,
                    &mut self.reach,
                    &mut self.candidates,
                );
            }
        }
        self.u_steps.extend(self.reach.iter().rev());
        self.u.resize(self.u_steps.len(), Wide::ZERO);
        self.u_ptr.push(self.u_steps.len());
        self.l_rows.extend_from_slice(&self.candidates);
        self.l.resize(self.l_rows.len(), Wide::ZERO);
        self.l_ptr.push(self.l_rows.len());
    }

    /// Factor the sums by left-looking elimination with partial pivoting
    /// (Gilbert and Peierls 1988).
    #[inline(always)]
    fn factor<const FMA: bool>(&mut self, sums: (&[Value], &[Value])) -> Result<(), SolverError> {
        self.equilibrate(sums)?;
        self.flags.fill(0);
        let mut step = 0;
        while step < self.order.len() {
            let known = step < self.pivot_rows.len();
            if !known {
                self.search(step);
            }
            let pivot = self.eliminate::<FMA>(step, sums);
            let below = self.l_ptr[step]..self.l_ptr[step + 1];
            let moved = known && !matches!(pivot, Ok(slot) if slot == below.start);
            match pivot {
                Ok(slot) if !moved => {
                    self.l_rows.swap(below.start, slot);
                    let pivot_row = self.l_rows[below.start];
                    let reciprocal =
                        std::mem::take(&mut self.work[pivot_row as usize]).reciprocal::<FMA>();
                    for slot in below.start + 1..below.end {
                        let value = std::mem::take(&mut self.work[self.l_rows[slot] as usize]);
                        self.l[slot] = value.times::<FMA>(reciprocal);
                    }
                    if known {
                        self.pivot_reciprocals[step] = reciprocal;
                    } else {
                        self.pivot_rows.push(pivot_row);
                        self.pivot_reciprocals.push(reciprocal);
                        self.steps[pivot_row as usize] = step as u32;
                    }
                    step += 1;
                }
                _ => {
                    for &row in &self.l_rows[below] {
                        self.work[row as usize] = Wide::ZERO;
                    }
                    self.forget_steps_from(step);
                    if !moved {
                        pivot?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Eliminate the column of `step` into `work`, and find the slot of L that
    /// holds the row to pivot on, the one of the largest value.
    #[inline(always)]
    fn eliminate<const FMA: bool>(
        &mut self,
        step: usize,
        sums: (&[Value], &[Value]),
    ) -> Result<usize, SolverError> {
        let column = self.order[step] as usize;
        let mut largest_entry: Value = 0.0;
        for index in self.col_ptr[column]..self.col_ptr[column + 1] {
            let row = self.rows[index] as usize;
            let entry = Wide::of_sum(sums, index)
                .scaled(self.col_scale[column])
                .scaled(self.row_scale[row]);
            largest_entry = largest_entry.max(entry.hi.abs());
            self.work[row] = entry;
        }
        for slot in self.u_ptr[step]..self.u_ptr[step + 1] {
            let earlier = self.u_steps[slot] as usize;
            let known = std::mem::take(&mut self.work[self.pivot_rows[earlier] as usize]);
            self.u[slot] = known;
            if known.hi != 0.0 {
                let below = self.l_ptr[earlier] + 1..self.l_ptr[earlier + 1];
                for (&row, &factor) in self.l_rows[below.clone()].iter().zip(&self.l[below]) {
                    let value = &mut self.work[row as usize];
                    *value = value.minus_product::<FMA>(known, factor);
                }
            }
        }
        // Equal candidates go by their rows, as their order depends on
        // whether the pattern was found or kept.
        let (mut largest, mut pivot) = (0.0, (u32::MAX, usize::MAX));
        for slot in self.l_ptr[step]..self.l_ptr[step + 1] {
            let row = self.l_rows[slot];
            let size = self.work[row as usize].hi.abs();
            if !size.is_finite() {
                return Err(SolverError::Overflow);
            }
            if size > largest || (size == largest && row < pivot.0) {
                (largest, pivot) = (size, (row, slot));
            }
        }
        let least = if sums.1.is_empty() {
            0.0
        } else {
            LEAST_PIVOT * largest_entry
        };
        if largest == 0.0 || largest < least {
            return Err(SolverError::SingularMatrix);
        }
        Ok(pivot.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subnormal_correction_survives_equilibration_on_both_sides() {
        let mut lu = ExtendedLu::new(3, &[0, 1, 3, 4], &[0, 1, 2, 2]).unwrap();
        lu.resolve_small_currents = true;
        let tiny = Value::from_bits(1);
        for (side, rhs) in [
            (Side::Normal, [1., tiny, 4. * tiny]),
            (Side::Transpose, [1., 4. * tiny, tiny]),
        ] {
            let mut answer = [0.; 3];
            lu.solve((&[1., 1., 3., 1.], &[]), &rhs, side, &mut answer)
                .unwrap();
            assert_eq!(answer, [1., tiny, tiny]);
        }
    }

    #[test]
    fn cancelled_solution_keeps_its_next_residual_visible() {
        let mut value = LongSum::default();
        for term in [1e200, 1e100, 1., 1e-100, -1e200] {
            value.add(term);
        }
        value.renormalize();
        assert_eq!(value.0, [1e100, 1., 1e-100, 0.]);
        let mut residual = LongSum::default();
        residual.add(1e100);
        residual.add(1.);
        residual.subtract_product::<false>(Wide { hi: 1., lo: 0. }, &value);
        assert_eq!(residual.rounded().hi, -1e-100);
    }
}
