//! The linearized period solved step by step, as a preconditioner for the
//! conversion matrix.
//!
//! The per-sideband blocks of the time-averaged circuit say little about a
//! device that switches: its average conductance is one it never has. In time
//! the same equations are `d(C(t)x)/dt + G(t)x = r(t)` with the response one
//! period later turned by the offset's phase. Second-order backward
//! differences make each time point one small sparse system with the
//! conductances the devices have at that instant, and the period closes
//! through the linear map from the state before it to the state after it.
//!
//! The steps only steer GMRES. The harmonic equations stay the system that is
//! solved and checked, so the differences' error never reaches an answer. A
//! line, an N-port or a filter enters by the conductance and capacitance that
//! fit it best over the window, an integral by its differentiated equation.

use super::product::{ConversionProduct, periodic_samples, run_transform};
use super::*;
use crate::numerics::krylov::{KrylovPreconditioner, LuFactors};
use rustfft::{Fft, FftPlanner};
use std::cell::RefCell;
use std::sync::Arc;

/// The second-order backward difference `(3x_0 - 4x_1 + x_2)/2h`, with the
/// earlier points on the right-hand side.
const LEAD: Value = 1.5;
const LAST: Value = 2.0;
const BEFORE_LAST: Value = -0.5;

/// States up to which the period map is formed whole. A larger circuit
/// forgets most of its state within a period, so its map is found through
/// the few directions that survive.
const WHOLE_MAP_STATES: usize = 64;
/// What a direction left out of the period map may still carry over a period.
const MAP_TOLERANCE: Value = 1.0e-3;

/// One elimination order and the factors' pattern under it.
struct StepPattern {
    row_perm: Vec<u32>,
    col_perm: Vec<u32>,
    row_scale: Vec<Value>,
    lower_starts: Vec<usize>,
    lower_rows: Vec<u32>,
    /// Without the diagonal, whose reciprocals follow the values.
    upper_starts: Vec<usize>,
    upper_rows: Vec<u32>,
}

/// Every step's factors: consecutive steps share a pattern for as long as its
/// pivots hold.
struct StepFactors {
    patterns: Vec<StepPattern>,
    /// Each step's pattern and where its values start.
    steps: Vec<(usize, usize)>,
    /// Per step: the lower values, the upper ones, the reciprocal pivots.
    values: Vec<Value>,
}

fn allocation(error: std::collections::TryReserveError) -> HbError {
    HbError::InvalidCircuit(format!("the period's steps do not fit in memory: {error}"))
}

impl StepFactors {
    fn push(
        &mut self,
        solver: &rspice_matrix::KluSolver,
        new_pattern: bool,
        remaining: usize,
    ) -> Result<(), HbError> {
        let factors = solver
            .factors()
            .ok_or_else(|| HbError::LinearSolveFailed("a period step has no factors".into()))?;
        let n = factors.row_perm.len();
        if new_pattern {
            let mut upper_starts = Vec::with_capacity(n + 1);
            let mut upper_rows = Vec::with_capacity(factors.u_rows.len() - n);
            upper_starts.push(0);
            for column in factors.u_col_ptr.windows(2) {
                upper_rows.extend_from_slice(&factors.u_rows[column[0]..column[1] - 1]);
                upper_starts.push(upper_rows.len());
            }
            self.patterns.push(StepPattern {
                row_perm: factors.row_perm.to_vec(),
                col_perm: factors.col_perm.to_vec(),
                row_scale: factors.row_scale.to_vec(),
                lower_starts: factors.l_col_ptr.to_vec(),
                lower_rows: factors.l_rows.to_vec(),
                upper_starts,
                upper_rows,
            });
            let per_step = factors.l_values.len() + factors.u_values.len();
            self.values
                .try_reserve(per_step.saturating_mul(remaining))
                .map_err(allocation)?;
        }
        self.steps
            .push((self.patterns.len() - 1, self.values.len()));
        self.values.extend_from_slice(factors.l_values);
        for column in factors.u_col_ptr.windows(2) {
            self.values
                .extend_from_slice(&factors.u_values[column[0]..column[1] - 1]);
        }
        for column in factors.u_col_ptr.windows(2) {
            let reciprocal = 1.0 / factors.u_values[column[1] - 1];
            if !reciprocal.is_finite() {
                return Err(HbError::LinearSolveFailed(
                    "a period step's pivot has no reciprocal".into(),
                ));
            }
            self.values.push(reciprocal);
        }
        Ok(())
    }

    /// Solve step `step`'s matrix, or its transpose, in place.
    fn solve(&self, step: usize, transpose: bool, x: &mut [Complex64], work: &mut [Complex64]) {
        let (pattern, start) = self.steps[step];
        let pattern = &self.patterns[pattern];
        let n = pattern.row_perm.len();
        let (lower_len, upper_len) = (pattern.lower_rows.len(), pattern.upper_rows.len());
        let values = &self.values[start..start + lower_len + upper_len + n];
        let (lower, values) = values.split_at(lower_len);
        let (upper, reciprocals) = values.split_at(upper_len);
        let work = &mut work[..n];
        let column = |starts: &[usize], k: usize| starts[k]..starts[k + 1];
        if transpose {
            for (slot, &unknown) in work.iter_mut().zip(&pattern.col_perm) {
                *slot = x[unknown as usize];
            }
            for k in 0..n {
                let span = column(&pattern.upper_starts, k);
                let mut sum = work[k];
                for (&row, &value) in pattern.upper_rows[span.clone()].iter().zip(&upper[span]) {
                    sum -= work[row as usize] * value;
                }
                work[k] = sum * reciprocals[k];
            }
            for k in (0..n).rev() {
                let span = column(&pattern.lower_starts, k);
                let mut sum = work[k];
                for (&row, &value) in pattern.lower_rows[span.clone()].iter().zip(&lower[span]) {
                    sum -= work[row as usize] * value;
                }
                work[k] = sum;
            }
            for (&value, &row) in work.iter().zip(&pattern.row_perm) {
                x[row as usize] = value * pattern.row_scale[row as usize];
            }
        } else {
            for (slot, &row) in work.iter_mut().zip(&pattern.row_perm) {
                *slot = x[row as usize] * pattern.row_scale[row as usize];
            }
            for k in 0..n {
                let span = column(&pattern.lower_starts, k);
                let solved = work[k];
                for (&row, &value) in pattern.lower_rows[span.clone()].iter().zip(&lower[span]) {
                    work[row as usize] -= solved * value;
                }
            }
            for k in (0..n).rev() {
                let span = column(&pattern.upper_starts, k);
                let solved = work[k] * reciprocals[k];
                work[k] = solved;
                for (&row, &value) in pattern.upper_rows[span.clone()].iter().zip(&upper[span]) {
                    work[row as usize] -= solved * value;
                }
            }
            for (&value, &unknown) in work.iter().zip(&pattern.col_perm) {
                x[unknown as usize] = value;
            }
        }
    }
}

/// The map from the state before a period to the state after it.
enum PeriodMap {
    /// Row-major.
    Whole(Vec<Value>),
    /// `sum(range * weights^T)`, with orthonormal range vectors.
    Surviving {
        range: Vec<Vec<Value>>,
        weights: Vec<Vec<Value>>,
    },
}

/// The factored steps of one period, the same for every offset frequency.
pub(super) struct PeriodSteps {
    unknowns: usize,
    steps: usize,
    transpose: bool,
    factors: StepFactors,
    /// Where the charges sit, and at every step their values over `h`.
    charge_entries: Vec<(usize, usize)>,
    charges: Vec<Value>,
    /// Equations taken as `j*omega` times themselves.
    differentiated: Vec<bool>,
    /// The unknowns whose earlier values enter a step, and the scale that
    /// measures each by the root of its stored energy.
    state: Vec<(usize, Value)>,
    map: PeriodMap,
    to_time: Arc<dyn Fft<Value>>,
    to_harmonics: Arc<dyn Fft<Value>>,
}

struct StepEntries {
    /// `(row, column, conductance, capacitance)`.
    fixed: Vec<(usize, usize, Value, Value)>,
    differentiated: Vec<bool>,
}

/// The real `(a, b)` for which `a + j*omega*b` is nearest to `values`, and
/// the part of them it misses.
fn affine_fit(omegas: &[Value], values: impl Fn(usize) -> Complex64) -> (Value, Value, Value) {
    let (mut real, mut slope, mut squares) = (0.0, 0.0, 0.0);
    for (band, &omega) in omegas.iter().enumerate() {
        let value = values(band);
        real += value.re;
        slope += omega * value.im;
        squares += omega * omega;
    }
    real /= omegas.len() as Value;
    if squares > 0.0 {
        slope /= squares;
    }
    let (mut missed, mut total) = (0.0, 0.0);
    for (band, &omega) in omegas.iter().enumerate() {
        let value = values(band);
        missed += (value - Complex64::new(real, omega * slope)).norm_sqr();
        total += value.norm_sqr();
    }
    let missed = if total > 0.0 { missed / total } else { 0.0 };
    (real, slope, missed)
}

impl StepEntries {
    fn new(product: &ConversionProduct, operator: &PeriodicConversionOperator<'_>) -> Self {
        let unknowns = product.unknowns;
        let omegas = &product.omegas;
        // An equation can be differentiated when nothing in it is pumped or
        // differentiated already; doing so turns an integral's 1/(j*omega)
        // into a constant.
        let mut may_differentiate = vec![true; unknowns];
        for (row, _, _) in operator.g_spectra.iter().chain(operator.c_spectra) {
            may_differentiate[*row] = false;
        }
        for entry in &product.affine {
            may_differentiate[entry.row] &= entry.slope == 0.0;
        }
        let mut missed = vec![[0.0_f64; 2]; unknowns];
        let fits = product
            .sampled
            .iter()
            .map(|entry| {
                let plain = affine_fit(omegas, |band| entry.values[band]);
                let differentiated = affine_fit(omegas, |band| {
                    Complex64::new(0.0, omegas[band]) * entry.values[band]
                });
                let worst = &mut missed[entry.row];
                worst[0] = worst[0].max(plain.2);
                worst[1] = worst[1].max(differentiated.2);
                [plain, differentiated]
            })
            .collect::<Vec<_>>();
        let differentiated = missed
            .iter()
            .zip(&may_differentiate)
            .map(|(missed, &may)| may && missed[1] < 0.5 * missed[0])
            .collect::<Vec<_>>();
        let mut fixed = Vec::with_capacity(product.affine.len() + fits.len());
        for entry in &product.affine {
            fixed.push(if differentiated[entry.row] {
                (entry.row, entry.column, 0.0, entry.constant)
            } else {
                (entry.row, entry.column, entry.constant, entry.slope)
            });
        }
        for (entry, fits) in product.sampled.iter().zip(&fits) {
            let (constant, slope, _) = fits[usize::from(differentiated[entry.row])];
            fixed.push((entry.row, entry.column, constant, slope));
        }
        Self {
            fixed,
            differentiated,
        }
    }
}

impl PeriodSteps {
    /// Factor the period of `operator` in steps at least twice as many as
    /// its sidebands. `None` for a circuit whose period has no such steps:
    /// one with nodal inductances, which are integrals inside its current
    /// equations. A large circuit's steps take a second or more, so `abort`
    /// is read at every step and before every march over the period.
    pub(super) fn build(
        product: &ConversionProduct,
        operator: &PeriodicConversionOperator<'_>,
        transpose: bool,
        abort: &dyn AbortSignal,
    ) -> Result<Option<Self>, HbError> {
        if !operator.l_matrix.is_empty() {
            return Ok(None);
        }
        let n = product.unknowns;
        let steps = Self::steps_for(operator.num_sidebands);
        let rate = steps as Value * operator.fundamental_hz;
        let mut planner = FftPlanner::new();
        let to_time = planner.plan_fft_inverse(steps);
        let to_harmonics = planner.plan_fft_forward(steps);
        let mut scratch = Vec::new();
        let mut sampled = |spectra: &[PeriodicSpectrum]| {
            spectra
                .iter()
                .map(|(row, column, spectrum)| {
                    let samples = periodic_samples(spectrum, steps, to_time.as_ref(), &mut scratch);
                    (*row, *column, samples)
                })
                .collect::<Vec<_>>()
        };
        let conductances = sampled(operator.g_spectra);
        let capacitances = sampled(operator.c_spectra);
        let entries = StepEntries::new(product, operator);

        // Column-major for the factorization.
        let mut pattern = BTreeMap::<(usize, usize), usize>::new();
        let mut charge_pattern = BTreeMap::<(usize, usize), usize>::new();
        for &(row, column, _, capacitance) in &entries.fixed {
            pattern.insert((column, row), 0);
            if capacitance != 0.0 {
                charge_pattern.insert((row, column), 0);
            }
        }
        for &(row, column, _) in &conductances {
            pattern.insert((column, row), 0);
        }
        for &(row, column, _) in &capacitances {
            pattern.insert((column, row), 0);
            charge_pattern.insert((row, column), 0);
        }
        for slots in [&mut pattern, &mut charge_pattern] {
            for (slot, value) in slots.values_mut().enumerate() {
                *value = slot;
            }
        }
        let mut column_starts = vec![0; n + 1];
        for &(column, _) in pattern.keys() {
            column_starts[column + 1] += 1;
        }
        for column in 0..n {
            column_starts[column + 1] += column_starts[column];
        }
        let rows = pattern.keys().map(|&(_, row)| row).collect::<Vec<_>>();
        let mut fixed_values = vec![0.0; pattern.len()];
        let mut fixed_charges = vec![0.0; charge_pattern.len()];
        for &(row, column, conductance, capacitance) in &entries.fixed {
            let charge = capacitance * rate;
            fixed_values[pattern[&(column, row)]] += LEAD.mul_add(charge, conductance);
            if capacitance != 0.0 {
                fixed_charges[charge_pattern[&(row, column)]] += charge;
            }
        }
        let conductance_slots = conductances
            .iter()
            .map(|&(row, column, _)| pattern[&(column, row)])
            .collect::<Vec<_>>();
        let capacitance_slots = capacitances
            .iter()
            .map(|&(row, column, _)| (pattern[&(column, row)], charge_pattern[&(row, column)]))
            .collect::<Vec<_>>();

        let mut charges = Vec::new();
        charges
            .try_reserve_exact(charge_pattern.len().saturating_mul(steps))
            .map_err(allocation)?;
        let mut factors = StepFactors {
            patterns: Vec::new(),
            steps: Vec::with_capacity(steps),
            values: Vec::new(),
        };
        let unsolved = |step: usize, error: rspice_matrix::SolverError| {
            HbError::LinearSolveFailed(format!("period step {step} has no factorization: {error}"))
        };
        let mut solver = rspice_matrix::KluSolver::new();
        solver
            .analyze(n, &column_starts, &rows)
            .map_err(|error| unsolved(0, error))?;
        let mut values = Vec::with_capacity(pattern.len());
        for step in 0..steps {
            if abort.is_aborted() {
                return Err(HbError::Aborted);
            }
            values.clear();
            values.extend_from_slice(&fixed_values);
            let first = charges.len();
            charges.extend_from_slice(&fixed_charges);
            for ((_, _, samples), &slot) in conductances.iter().zip(&conductance_slots) {
                values[slot] += samples[step];
            }
            for ((_, _, samples), &(slot, charge_slot)) in
                capacitances.iter().zip(&capacitance_slots)
            {
                let charge = samples[step] * rate;
                values[slot] += LEAD * charge;
                charges[first + charge_slot] += charge;
            }
            let replayed = step > 0 && solver.refactor(&values).is_ok();
            if !replayed {
                solver
                    .factor(&values)
                    .map_err(|error| unsolved(step, error))?;
            }
            factors.push(&solver, !replayed, steps - step)?;
        }

        let charge_entries = charge_pattern.into_keys().collect::<Vec<_>>();
        let state = Self::state_of(n, &charge_entries, &charges, transpose);
        let mut period = Self {
            unknowns: n,
            steps,
            transpose,
            factors,
            charge_entries,
            charges,
            differentiated: entries.differentiated,
            state,
            map: PeriodMap::Whole(Vec::new()),
            to_time,
            to_harmonics,
        };
        period.map = period.period_map(abort)?;
        Ok(Some(period))
    }

    /// Time points for a window of `sidebands`.
    fn steps_for(sidebands: usize) -> usize {
        (2 * sidebands).next_power_of_two()
    }

    pub(super) fn serves(&self, unknowns: usize, sidebands: usize, transpose: bool) -> bool {
        self.unknowns == unknowns
            && self.transpose == transpose
            && self.steps >= Self::steps_for(sidebands)
    }

    pub(super) fn is_transpose(&self, transpose: bool) -> bool {
        self.transpose == transpose
    }

    /// The unknowns (of the transpose: the equations) that hold charge or
    /// flux, each with the root of the largest it has at itself.
    fn state_of(
        n: usize,
        entries: &[(usize, usize)],
        charges: &[Value],
        transpose: bool,
    ) -> Vec<(usize, Value)> {
        let mut own = vec![0.0_f64; n];
        let mut any = vec![0.0_f64; n];
        for charges in charges.chunks_exact(entries.len().max(1)) {
            for (&(row, column), &charge) in entries.iter().zip(charges) {
                let unknown = if transpose { row } else { column };
                any[unknown] = any[unknown].max(charge.abs());
                if row == column {
                    own[unknown] = own[unknown].max(charge.abs());
                }
            }
        }
        (0..n)
            .filter(|&unknown| any[unknown] > 0.0)
            .map(|unknown| {
                let stored = if own[unknown] > 0.0 {
                    own[unknown]
                } else {
                    any[unknown]
                };
                (unknown, stored.sqrt())
            })
            .collect()
    }

    fn charges_at(&self, step: usize) -> &[Value] {
        let count = self.charge_entries.len();
        &self.charges[step * count..(step + 1) * count]
    }

    /// Solve every step in turn, backwards for the transpose. `near` and
    /// `far` are the solutions one and two steps before the first and end as
    /// those of the last two steps.
    fn march(
        &self,
        transpose: bool,
        near: &mut Vec<Complex64>,
        far: &mut Vec<Complex64>,
        mut drive: impl FnMut(usize, &mut [Complex64]),
        mut record: impl FnMut(usize, &[Complex64]),
    ) {
        let mut x = vec![Complex64::ZERO; self.unknowns];
        let mut work = vec![Complex64::ZERO; self.unknowns];
        for index in 0..self.steps {
            let step = if transpose {
                self.steps - 1 - index
            } else {
                index
            };
            x.fill(Complex64::ZERO);
            drive(step, &mut x);
            if transpose {
                for (&(row, column), &charge) in
                    self.charge_entries.iter().zip(self.charges_at(step))
                {
                    x[column] += (near[row] * LAST + far[row] * BEFORE_LAST) * charge;
                }
            } else {
                let last = self.charges_at((step + self.steps - 1) % self.steps);
                let before = self.charges_at((step + self.steps - 2) % self.steps);
                for ((&(row, column), &last), &before) in
                    self.charge_entries.iter().zip(last).zip(before)
                {
                    x[row] += near[column] * (LAST * last) + far[column] * (BEFORE_LAST * before);
                }
            }
            self.factors.solve(step, transpose, &mut x, &mut work);
            record(step, &x);
            std::mem::swap(near, far);
            std::mem::swap(near, &mut x);
        }
    }

    fn no_state(&self) -> Vec<Complex64> {
        vec![Complex64::ZERO; self.unknowns]
    }

    /// Set `near` and `far` to a state vector's two halves.
    fn unpack(&self, state: &[Complex64], near: &mut [Complex64], far: &mut [Complex64]) {
        let (first, second) = state.split_at(self.state.len());
        for (index, &(unknown, scale)) in self.state.iter().enumerate() {
            near[unknown] = first[index] / scale;
            far[unknown] = second[index] / scale;
        }
    }

    fn pack(&self, near: &[Complex64], far: &[Complex64]) -> Vec<Complex64> {
        let half = |values: &[Complex64]| {
            self.state
                .iter()
                .map(|&(unknown, scale)| values[unknown] * scale)
                .collect::<Vec<_>>()
        };
        let mut state = half(near);
        state.extend(half(far));
        state
    }

    /// The state one period after `state` with nothing driving it.
    fn carry(
        &self,
        state: &[Complex64],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Complex64>, HbError> {
        if abort.is_aborted() {
            return Err(HbError::Aborted);
        }
        let (mut near, mut far) = (self.no_state(), self.no_state());
        self.unpack(state, &mut near, &mut far);
        self.march(self.transpose, &mut near, &mut far, |_, _| {}, |_, _| {});
        Ok(self.pack(&near, &far))
    }

    /// The transpose of [`Self::carry`]: what each state before the period
    /// adds to `weights` times the state after it. The steps' transpose
    /// carries the weights back through the same factors.
    fn carry_transposed(
        &self,
        weights: &[Complex64],
        abort: &dyn AbortSignal,
    ) -> Result<Vec<Complex64>, HbError> {
        if abort.is_aborted() {
            return Err(HbError::Aborted);
        }
        let last = self.steps - 1;
        let half = self.state.len();
        let (mut near, mut far) = (self.no_state(), self.no_state());
        // The last two steps, in the order this map's own march takes them.
        let [end, before_end] = if self.transpose {
            [0, 1]
        } else {
            [last, last - 1]
        };
        self.march(
            !self.transpose,
            &mut near,
            &mut far,
            |step, x| {
                let weights = if step == end {
                    &weights[..half]
                } else if step == before_end {
                    &weights[half..]
                } else {
                    return;
                };
                for (&(unknown, scale), &weight) in self.state.iter().zip(weights) {
                    x[unknown] += weight * scale;
                }
            },
            |_, _| {},
        );
        // `near` and `far` now hold the first and the second step that the
        // earlier state enters.
        let last_charges = self.charges_at(last);
        let before_charges = self.charges_at(last - 1);
        let (mut first, mut second) = (self.no_state(), self.no_state());
        for (index, &(row, column)) in self.charge_entries.iter().enumerate() {
            let (last, before) = (last_charges[index], before_charges[index]);
            if self.transpose {
                first[row] += near[column] * (LAST * last) + far[column] * (BEFORE_LAST * before);
                second[row] += near[column] * (BEFORE_LAST * last);
            } else {
                first[column] += (near[row] * LAST + far[row] * BEFORE_LAST) * last;
                second[column] += near[row] * (BEFORE_LAST * before);
            }
        }
        let mut state = Vec::with_capacity(2 * half);
        for values in [&first, &second] {
            state.extend(
                self.state
                    .iter()
                    .map(|&(unknown, scale)| values[unknown] / scale),
            );
        }
        Ok(state)
    }

    fn period_map(&self, abort: &dyn AbortSignal) -> Result<PeriodMap, HbError> {
        let size = 2 * self.state.len();
        if size > WHOLE_MAP_STATES
            && let Some(map) = self.surviving_map(size, abort)?
        {
            return Ok(map);
        }
        // The map is real, so one march carries two of its columns.
        let mut whole = vec![0.0; size * size];
        for first in (0..size).step_by(2) {
            let mut state = vec![Complex64::ZERO; size];
            state[first].re = 1.0;
            state[first + 1].im = 1.0;
            for (row, value) in self.carry(&state, abort)?.into_iter().enumerate() {
                whole[row * size + first] = value.re;
                whole[row * size + first + 1] = value.im;
            }
        }
        Ok(PeriodMap::Whole(whole))
    }

    /// The directions that survive a period, found by carrying random states
    /// over it until they show nothing new (Halko, Martinsson and Tropp, SIAM
    /// Review 53, 2011, algorithm 4.2). `None` when half of them survive.
    fn surviving_map(
        &self,
        size: usize,
        abort: &dyn AbortSignal,
    ) -> Result<Option<PeriodMap>, HbError> {
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            // Uniform, of unit variance.
            (seed >> 11) as Value / (1_u64 << 53) as Value * 12.0_f64.sqrt() - 3.0_f64.sqrt()
        };
        let mut range = Vec::<Vec<Value>>::new();
        loop {
            let mut largest = 0.0_f64;
            for _ in 0..4 {
                let state = (0..size)
                    .map(|_| Complex64::new(random(), random()))
                    .collect::<Vec<_>>();
                let carried = self.carry(&state, abort)?;
                for mut direction in [
                    carried.iter().map(|value| value.re).collect::<Vec<_>>(),
                    carried.iter().map(|value| value.im).collect::<Vec<_>>(),
                ] {
                    for _ in 0..2 {
                        for known in &range {
                            let shared = dot(known, &direction);
                            for (value, known) in direction.iter_mut().zip(known) {
                                *value -= shared * known;
                            }
                        }
                    }
                    let left = dot(&direction, &direction).sqrt();
                    if !left.is_finite() {
                        return Ok(None);
                    }
                    largest = largest.max(left);
                    if left > MAP_TOLERANCE {
                        direction.iter_mut().for_each(|value| *value /= left);
                        range.push(direction);
                    }
                }
            }
            if largest <= MAP_TOLERANCE {
                break;
            }
            if 2 * range.len() >= size {
                return Ok(None);
            }
        }
        let mut weights = Vec::with_capacity(range.len());
        for pair in range.chunks(2) {
            let state = (0..size)
                .map(|index| {
                    Complex64::new(
                        pair[0][index],
                        pair.get(1).map_or(0.0, |second| second[index]),
                    )
                })
                .collect::<Vec<_>>();
            let carried = self.carry_transposed(&state, abort)?;
            weights.push(carried.iter().map(|value| value.re).collect());
            if pair.len() == 2 {
                weights.push(carried.iter().map(|value| value.im).collect());
            }
        }
        Ok(Some(PeriodMap::Surviving { range, weights }))
    }
}

fn dot(left: &[Value], right: &[Value]) -> Value {
    left.iter().zip(right).map(|(a, b)| a * b).sum()
}

#[derive(Default)]
struct Workspace {
    signals: Vec<Complex64>,
    points: Vec<Complex64>,
    scratch: Vec<Complex64>,
}

/// The period's steps closed at one offset frequency.
pub(super) struct SteppedPeriod {
    period: Arc<PeriodSteps>,
    /// `j*omega` of every sideband, for the differentiated equations.
    derivative: Vec<Complex64>,
    /// The phase the lowest sideband has gained at every step.
    turn: Vec<Complex64>,
    /// The phase of one period backwards.
    wrap: Complex64,
    closure: LuFactors,
    workspace: RefCell<Workspace>,
}

impl SteppedPeriod {
    pub(super) fn new(period: Arc<PeriodSteps>, operator: &PeriodicConversionOperator<'_>) -> Self {
        let steps = period.steps;
        let offset = 2.0 * PI * operator.offset_hz / operator.fundamental_hz;
        let lowest = i64::from(operator.sideband_min).rem_euclid(steps as i64);
        let turn = (0..steps)
            .map(|step| {
                let whole = lowest * step as i64 % steps as i64;
                let whole = whole as Value / steps as Value * 2.0 * PI;
                Complex64::cis(whole + offset * (step as Value / steps as Value))
            })
            .collect();
        let wrap = Complex64::cis(-offset);
        let one_less = |size: usize, entry: &dyn Fn(usize, usize) -> Value| {
            let mut matrix = Vec::with_capacity(size * size);
            for row in 0..size {
                for column in 0..size {
                    let own = if row == column { 1.0 } else { 0.0 };
                    matrix.push(own - wrap * entry(row, column));
                }
            }
            LuFactors::factor(matrix, size)
        };
        let closure = match &period.map {
            PeriodMap::Whole(map) => {
                let size = 2 * period.state.len();
                one_less(size, &|row, column| map[row * size + column])
            }
            PeriodMap::Surviving { range, weights } => one_less(range.len(), &|row, column| {
                dot(&weights[row], &range[column])
            }),
        };
        Self {
            derivative: (0..operator.num_sidebands)
                .map(|band| Complex64::new(0.0, operator.omega(band)))
                .collect(),
            turn,
            wrap,
            closure,
            period,
            workspace: RefCell::default(),
        }
    }

    /// The state before the period that the driven state after it closes on:
    /// `z = wrap*(driven + map*z)`.
    fn close(&self, driven: &[Complex64]) -> Vec<Complex64> {
        let mut state = driven
            .iter()
            .map(|&value| value * self.wrap)
            .collect::<Vec<_>>();
        match &self.period.map {
            PeriodMap::Whole(_) => self.closure.solve_in_place(&mut state),
            PeriodMap::Surviving { range, weights } => {
                let mut shares = weights
                    .iter()
                    .map(|weights| {
                        weights
                            .iter()
                            .zip(&state)
                            .map(|(&weight, &value)| value * weight)
                            .sum::<Complex64>()
                    })
                    .collect::<Vec<_>>();
                self.closure.solve_in_place(&mut shares);
                for (direction, &share) in range.iter().zip(&shares) {
                    let share = share * self.wrap;
                    for (value, &part) in state.iter_mut().zip(direction) {
                        *value += share * part;
                    }
                }
            }
        }
        state
    }
}

impl KrylovPreconditioner for SteppedPeriod {
    fn apply(&self, residual: &[Complex64]) -> Vec<Complex64> {
        let period = &*self.period;
        let (n, s, steps) = (period.unknowns, self.derivative.len(), period.steps);
        let transpose = period.transpose;
        let scale = 1.0 / steps as Value;
        let mut workspace = self.workspace.borrow_mut();
        let Workspace {
            signals,
            points,
            scratch,
        } = &mut *workspace;
        signals.clear();
        signals.resize(n * steps, Complex64::ZERO);
        points.clear();
        points.resize(steps, Complex64::ZERO);
        for unknown in 0..n {
            let values = &residual[unknown * s..(unknown + 1) * s];
            if values.iter().all(|&value| value == Complex64::ZERO) {
                continue;
            }
            points.fill(Complex64::ZERO);
            points[..s].copy_from_slice(values);
            if transpose {
                run_transform(period.to_harmonics.as_ref(), points, scratch);
                for (step, (&value, &turn)) in points.iter().zip(&self.turn).enumerate() {
                    signals[step * n + unknown] = value * turn.conj() * scale;
                }
            } else {
                if period.differentiated[unknown] {
                    for (value, &derivative) in points.iter_mut().zip(&self.derivative) {
                        *value *= derivative;
                    }
                }
                run_transform(period.to_time.as_ref(), points, scratch);
                for (step, (&value, &turn)) in points.iter().zip(&self.turn).enumerate() {
                    signals[step * n + unknown] = value * turn;
                }
            }
        }
        let (mut near, mut far) = (period.no_state(), period.no_state());
        if !period.state.is_empty() {
            period.march(
                transpose,
                &mut near,
                &mut far,
                |step, x| x.copy_from_slice(&signals[step * n..(step + 1) * n]),
                |_, _| {},
            );
            let state = self.close(&period.pack(&near, &far));
            near.fill(Complex64::ZERO);
            far.fill(Complex64::ZERO);
            period.unpack(&state, &mut near, &mut far);
        }
        let mut solved = vec![Complex64::ZERO; n * steps];
        period.march(
            transpose,
            &mut near,
            &mut far,
            |step, x| x.copy_from_slice(&signals[step * n..(step + 1) * n]),
            |step, x| solved[step * n..(step + 1) * n].copy_from_slice(x),
        );
        let mut output = vec![Complex64::ZERO; n * s];
        for unknown in 0..n {
            for (step, (point, &turn)) in points.iter_mut().zip(&self.turn).enumerate() {
                let value = solved[step * n + unknown];
                *point = if transpose {
                    value * turn
                } else {
                    value * turn.conj() * scale
                };
            }
            let back = if transpose {
                &period.to_time
            } else {
                &period.to_harmonics
            };
            run_transform(back.as_ref(), points, scratch);
            let values = &mut output[unknown * s..(unknown + 1) * s];
            values.copy_from_slice(&points[..s]);
            if transpose && period.differentiated[unknown] {
                for (value, &derivative) in values.iter_mut().zip(&self.derivative) {
                    *value *= derivative;
                }
            }
        }
        output
    }
}
