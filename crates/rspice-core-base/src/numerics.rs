//! Numerical methods shared by every analysis.
//!
//! What the analyses have in common below the level of any one of them: how a
//! derivative is discretized, how large a step may be, and where a step is not
//! allowed to land. These sit beneath the circuit store and the device models,
//! because those stamp into structures this module defines.
//!
//! `crate::solver` — sparse LU, the Newton loop, damping and continuation —
//! is the other half of this and sits one layer up, because it solves against
//! an assembled matrix rather than defining one.

#[doc(hidden)]
pub mod eigenspectrum;
#[doc(hidden)]
pub mod exact_constraints;
#[doc(hidden)]
pub mod krylov;
mod power_law;
#[doc(hidden)]
pub mod scaled_noise;
#[doc(hidden)]
pub mod scaled_product;
mod split_mix;
#[doc(hidden)]
pub use power_law::{power_product_binary_normalization, scaled_power_law};
#[doc(hidden)]
pub use split_mix::{SPLIT_MIX_GAMMA, fnv1a, split_mix64_at, split_mix64_output};
pub mod integration;
pub mod rustfft_qualification;
pub mod vector_fitting;

use crate::Value;

/// Rectangular delay response. Reducing around the nearest quarter
/// turn keeps exact zeros at resonance and resolves offsets on either side.
#[doc(hidden)]
pub fn delay_phasor(frequency: Value, delay: Value) -> crate::Complex64 {
    let (re, im) = rspice_veriloga_runtime::polynomial::delay_response(frequency, delay)
        .unwrap_or((Value::NAN, Value::NAN));
    crate::Complex64::new(re, im)
}

/// Argument of exp(-jωτ). Reduce the high and low halves of the cycle
/// count separately before converting to radians.
#[doc(hidden)]
pub fn delay_phase(frequency: Value, delay: Value) -> Value {
    let cycles = frequency * delay;
    // Even an exact product of two f64s has at most 106 significant bits.
    // An overflowing product of finite operands is therefore integral.
    if delay == 0.0 || (cycles.is_infinite() && frequency.is_finite() && delay.is_finite()) {
        return 0.0;
    }
    let tail = frequency.mul_add(delay, -cycles);
    -std::f64::consts::TAU * ((cycles - cycles.round()) + (tail - tail.round()))
}

/// Logarithmic complex magnitude without overflowing or rounding a subnormal
/// norm before taking its logarithm. Zero has negative-infinite log magnitude.
#[doc(hidden)]
pub fn complex_log10_magnitude(value: crate::Complex64) -> Value {
    if !value.re.is_finite() || !value.im.is_finite() {
        return Value::NAN;
    }
    let scale = value.re.abs().max(value.im.abs());
    if scale == 0.0 {
        Value::NEG_INFINITY
    } else {
        scale.log10() + (value.re / scale).hypot(value.im / scale).log10()
    }
}

/// Scalar operations for the small, stack-allocated device reductions.
#[doc(hidden)]
pub trait DenseScalar: Copy + Default + std::ops::SubAssign + std::ops::Mul<Output = Self> {
    fn magnitude(self) -> Value;
    fn finite(self) -> bool;
    fn scale_down(self, scale: Value) -> Self;
    fn scale_binary(self, exponent: i32) -> Self;
    fn quotient(self, divisor: Self) -> Self;
}

impl DenseScalar for Value {
    fn magnitude(self) -> Value {
        self.abs()
    }
    fn finite(self) -> bool {
        self.is_finite()
    }
    fn scale_down(self, scale: Value) -> Self {
        self / scale
    }
    fn scale_binary(self, exponent: i32) -> Self {
        libm::scalbn(self, exponent)
    }
    fn quotient(self, divisor: Self) -> Self {
        self / divisor
    }
}

impl DenseScalar for crate::Complex64 {
    fn magnitude(self) -> Value {
        self.re.abs().max(self.im.abs())
    }
    fn finite(self) -> bool {
        self.re.is_finite() && self.im.is_finite()
    }
    fn scale_down(self, scale: Value) -> Self {
        self / scale
    }
    fn scale_binary(self, exponent: i32) -> Self {
        Self::new(
            libm::scalbn(self.re, exponent),
            libm::scalbn(self.im, exponent),
        )
    }
    fn quotient(self, divisor: Self) -> Self {
        // Complex's generic division squares its denominator and can lose
        // a tiny numerator product even when that square is normal. Scale
        // before either product, without forming a reciprocal first.
        let scale = divisor.magnitude();
        let b = divisor / scale;
        let denominator = b.norm_sqr();
        let a = self / scale;
        let a = if a.finite() {
            a / denominator
        } else {
            // The normalized denominator lies in [1, 2]. Apply it first
            // when self/scale would overflow but the quotient may fit.
            (self / denominator) / scale
        };
        Self::new(a.re * b.re + a.im * b.im, a.im * b.re - a.re * b.im)
    }
}

/// Row-equilibrated partial-pivot solve for small private device systems.
/// No physical-unit pivot floor: a nonzero pivot is usable only when the
/// resulting finite solution passes a scale-independent backward-error check.
/// Inactive rows/columns beyond `dim` are ignored, and inactive outputs are zero.
#[doc(hidden)]
pub fn solve_small_dense<T: DenseScalar, const N: usize>(
    matrix: &[[T; N]; N],
    rhs: &[T; N],
    dim: usize,
) -> Option<[T; N]> {
    solve_small_dense_many(matrix, &rhs.map(|value| [value]), dim)
        .map(|solution| solution.map(|row| row[0]))
}

/// Solve multiple RHS columns with one elimination; validate every solution.
#[doc(hidden)]
pub fn solve_small_dense_many<T: DenseScalar, const N: usize, const R: usize>(
    matrix: &[[T; N]; N],
    rhs: &[[T; R]; N],
    dim: usize,
) -> Option<[[T; R]; N]> {
    if dim > N {
        return None;
    }
    let mut a = *matrix;
    let mut b = *rhs;
    for row in 0..dim {
        if b[row].iter().any(|v| !v.finite()) || a[row][..dim].iter().any(|v| !v.finite()) {
            return None;
        }
        let scale = a[row][..dim]
            .iter()
            .fold(0.0_f64, |s, v| s.max(v.magnitude()));
        if scale == 0.0 {
            return None;
        }
        for entry in &mut a[row][..dim] {
            *entry = entry.scale_down(scale);
        }
        for entry in &mut b[row] {
            *entry = entry.scale_down(scale);
            if !entry.finite() {
                return None;
            }
        }
    }
    for pivot in 0..dim {
        let mut best = pivot;
        for row in (pivot + 1)..dim {
            if a[row][pivot].magnitude() > a[best][pivot].magnitude() {
                best = row;
            }
        }
        if a[best][pivot].magnitude() == 0.0 || !a[best][pivot].finite() {
            return None;
        }
        a.swap(pivot, best);
        b.swap(pivot, best);
        let pivot_value = a[pivot][pivot];
        for row in (pivot + 1)..dim {
            let factor = a[row][pivot].quotient(pivot_value);
            if !factor.finite() {
                return None;
            }
            let (above, below) = a.split_at_mut(row);
            let pivot_row = &above[pivot];
            let target = &mut below[0];
            target[pivot] = T::default();
            for col in (pivot + 1)..dim {
                target[col] -= factor * pivot_row[col];
            }
            let (prior_rhs, later_rhs) = b.split_at_mut(row);
            for (entry, &pivot_entry) in later_rhs[0].iter_mut().zip(&prior_rhs[pivot]) {
                *entry -= factor * pivot_entry;
            }
        }
    }
    let mut solution = [[T::default(); R]; N];
    for row in (0..dim).rev() {
        for column in 0..R {
            let mut residual = b[row][column];
            for col in (row + 1)..dim {
                residual -= a[row][col] * solution[col][column];
            }
            solution[row][column] = residual.quotient(a[row][row]);
            if !solution[row][column].finite() {
                return None;
            }
        }
    }
    // Certify original equations using binary-scaled products. A common
    // floating row/x normalization can erase a small coefficient whose large
    // solution still makes a significant contribution to the residual.
    let tolerance = 64.0 * Value::EPSILON * dim.max(1) as Value;
    for column in 0..R {
        for row in 0..dim {
            let rhs_magnitude = rhs[row][column].magnitude();
            let mut exponent = if rhs_magnitude > 0.0 {
                libm::ilogb(rhs_magnitude)
            } else {
                i32::MIN
            };
            for col in 0..dim {
                let a = matrix[row][col].magnitude();
                let x = solution[col][column].magnitude();
                if a > 0.0 && x > 0.0 {
                    exponent = exponent.max(libm::ilogb(a) + libm::ilogb(x));
                }
            }
            if exponent == i32::MIN {
                continue;
            }
            let mut residual = rhs[row][column].scale_binary(-exponent);
            let mut bound = residual.magnitude();
            for col in 0..dim {
                let a = matrix[row][col];
                let x = solution[col][column];
                if a.magnitude() == 0.0 || x.magnitude() == 0.0 {
                    continue;
                }
                let a_exp = libm::ilogb(a.magnitude());
                let x_exp = libm::ilogb(x.magnitude());
                let a = a.scale_binary(-a_exp);
                let x = x.scale_binary(-x_exp);
                let shift = a_exp + x_exp - exponent;
                residual -= (a * x).scale_binary(shift);
                // Component-max complex magnitudes need the factor of two.
                bound += libm::scalbn(2.0 * a.magnitude() * x.magnitude(), shift);
            }
            if !residual.finite() || residual.magnitude() > tolerance * bound {
                return None;
            }
        }
    }
    Some(solution)
}

/// Evaluate a product/quotient times exp(exponent), retaining the ordinary
/// arithmetic path unless an intermediate loses range or subnormal precision.
#[inline]
#[doc(hidden)]
pub fn scaled_exp_product(
    factors: &[crate::Value],
    divisors: &[crate::Value],
    exponent: crate::Value,
) -> crate::Value {
    if factors.contains(&0.0) {
        return 0.0;
    }
    let exponential = exponent.exp();
    let mut product = exponential;
    let mut ordinary = exponential.is_normal();
    for &factor in factors {
        product *= factor;
        ordinary &= product.is_normal();
    }
    for &divisor in divisors {
        product /= divisor;
        ordinary &= product.is_normal();
    }
    if ordinary {
        product
    } else {
        scaled_exp_product_fallback(factors, divisors, exponent, exponential, 0)
    }
}

/// Retain a product's binary scale when its value cannot be stored in f64.
/// Inputs must be finite and nonzero. A normal product keeps its ordinary
/// evaluation exactly; the normalized form also preserves subnormal precision.
#[doc(hidden)]
pub fn product_binary_normalization(factors: &[Value], divisors: &[Value]) -> (Value, i32) {
    let product = scaled_exp_product(factors, divisors, 0.0);
    if product.is_normal() {
        return (product, 0);
    }
    debug_assert!(
        factors
            .iter()
            .chain(divisors)
            .all(|v| v.is_finite() && *v != 0.0)
    );
    let (mantissa, power) = product_binary_parts(factors, divisors);
    (
        mantissa,
        power.try_into().expect("bounded device normalization"),
    )
}

fn product_binary_parts(factors: &[Value], divisors: &[Value]) -> (Value, i64) {
    let mut mantissa = 1.0;
    let mut power = 0_i64;
    for &factor in factors {
        let e = libm::ilogb(factor);
        mantissa *= libm::scalbn(factor, -e);
        power += i64::from(e);
    }
    for &divisor in divisors {
        let e = libm::ilogb(divisor);
        mantissa /= libm::scalbn(divisor, -e);
        power -= i64::from(e);
    }
    (mantissa, power)
}

/// Combine a separately retained binary scale before rounding the final value.
#[doc(hidden)]
pub fn scaled_exp_product_with_binary_scale(
    factors: &[Value],
    divisors: &[Value],
    exponent: Value,
    binary_scale: i32,
) -> Value {
    if binary_scale == 0 {
        return scaled_exp_product(factors, divisors, exponent);
    }
    if factors.contains(&0.0) {
        return 0.0;
    }
    scaled_exp_product_fallback(factors, divisors, exponent, exponent.exp(), binary_scale)
}

#[cold]
fn scaled_exp_product_fallback(
    factors: &[crate::Value],
    divisors: &[crate::Value],
    exponent: crate::Value,
    exponential: crate::Value,
    binary_scale: i32,
) -> crate::Value {
    if exponent.is_nan()
        || factors.iter().any(|value| !value.is_finite())
        || divisors
            .iter()
            .any(|value| !value.is_finite() || *value == 0.0)
    {
        return crate::Value::NAN;
    }
    let (mut mantissa, mut power) = product_binary_parts(factors, divisors);
    power += i64::from(binary_scale);
    if exponential.is_normal() {
        let e = libm::ilogb(exponential);
        mantissa *= libm::scalbn(exponential, -e);
        power += i64::from(e);
    } else {
        // No finite input factor can compensate an exponent beyond this
        // bound. It also keeps conversion/reduction within the integer range.
        let bound = ((factors.len() + divisors.len() + 2) as crate::Value * 1075.0
            + Value::from(binary_scale).abs())
            * std::f64::consts::LN_2;
        if exponent > bound {
            return crate::Value::INFINITY.copysign(mantissa);
        }
        if exponent < -bound {
            return 0.0_f64.copysign(mantissa);
        }
        let e = (exponent * std::f64::consts::LOG2_E).round() as i64;
        // Residual of ln(2) after rounding its high part to f64. FMA and the
        // low part prevent range reduction from discarding significant bits.
        const LN_2_LOW: crate::Value = 2.319_046_813_846_299_6e-17;
        let reduced = (-(e as crate::Value)).mul_add(std::f64::consts::LN_2, exponent)
            - e as crate::Value * LN_2_LOW;
        mantissa *= reduced.exp();
        power += e;
    }
    libm::scalbn(
        mantissa,
        power.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
    )
}

/// Infinity norm for residual and state vectors. Nonfinite entries yield
/// infinity, so an invalid equation cannot disappear from a maximum reduction.
#[doc(hidden)]
pub fn infinity_norm(values: &[Value]) -> Value {
    let mut norm = 0.0_f64;
    for value in values {
        if !value.is_finite() {
            return Value::INFINITY;
        }
        norm = norm.max(value.abs());
    }
    norm
}

/// Scaled sum of squares, retaining ratios even when a norm exceeds f64 range.
#[derive(Debug, Clone, Copy, Default)]
#[doc(hidden)]
pub struct ScaledL2Norm {
    scale: Value,
    squared_sum: Value,
}

impl ScaledL2Norm {
    #[doc(hidden)]
    pub fn between(old: &[Value], new: &[Value]) -> Self {
        let mut norm = Self::default();
        for (&a, &b) in old.iter().zip(new) {
            let delta = b - a;
            // Opposite finite endpoints may have an unrepresentable delta.
            // Its half remains finite; a weight of four retains its square.
            let (magnitude, weight) = if delta.is_infinite() && a.is_finite() && b.is_finite() {
                ((0.5 * b - 0.5 * a).abs(), 4.0)
            } else {
                (delta.abs(), 1.0)
            };
            norm.accumulate(magnitude, weight);
        }
        norm
    }

    #[inline]
    fn accumulate(&mut self, magnitude: Value, weight: Value) {
        if !magnitude.is_finite() {
            self.scale = Value::INFINITY;
            self.squared_sum = 1.0;
        } else if magnitude > self.scale {
            self.squared_sum = weight + self.squared_sum * (self.scale / magnitude).powi(2);
            self.scale = magnitude;
        } else if magnitude != 0.0 {
            self.squared_sum += weight * (magnitude / self.scale).powi(2);
        }
    }

    #[doc(hidden)]
    pub fn ratio(self, previous: Self) -> Value {
        if self.scale == 0.0 {
            0.0
        } else if previous.scale == 0.0 {
            Value::INFINITY
        } else {
            (self.scale / previous.scale) * (self.squared_sum / previous.squared_sum).sqrt()
        }
    }
}

/// Authenticate an authored frequency ratio without accepting a fraction of
/// a cycle as floating-point tolerance. Zero is a separate constant case.
#[doc(hidden)]
pub fn is_integral_cycle_count(cycles: Value) -> bool {
    cycles.is_finite()
        && cycles > 0.0
        && (cycles - cycles.round()).abs() <= (32.0 * Value::EPSILON * cycles.max(1.0)).min(1e-10)
        && cycles.round() >= 1.0
}

/// Periods since a source's origin, including the fractional part.
/// A negative delay can overflow the subtraction even when the sample
/// is only a few periods after the origin.
#[doc(hidden)]
#[inline]
pub fn source_cycle_position(time: Value, origin: Value, period: Value) -> Value {
    let age = time - origin;
    if age.is_infinite() && time.is_finite() && origin.is_finite() {
        (time * 0.5 - origin * 0.5) / (period * 0.5)
    } else {
        age / period
    }
}

/// Project a table clock with the scheduler's separately rounded product
/// and sum. Fuse only if the product overflowed before an opposing offset.
#[doc(hidden)]
#[inline]
pub fn scaled_table_time(time: Value, scale: Value, offset: Value) -> Value {
    let scaled = time * scale;
    if scaled.is_finite() {
        scaled + offset
    } else {
        time.mul_add(scale, offset)
    }
}

/// Prepare one linear interpolation or extrapolation for all columns of a
/// table. Work from the nearer knot so a small residual near the right end
/// is not lost by rounding a weight close to one.
#[doc(hidden)]
#[inline]
pub fn segment_interpolator(
    x0: Value,
    x1: Value,
    x: Value,
) -> impl Fn(Value, Value) -> Value + Copy {
    let from_left = (x - x0).abs() <= (x - x1).abs();
    let near = if from_left { x0 } else { x1 };
    let fraction = (x - near) / (x1 - x0);
    move |y0, y1| {
        if x == x0 || x0 == x1 {
            return y0;
        }
        if x == x1 || y0 == y1 {
            return y1;
        }
        let base = if from_left { y0 } else { y1 };
        let value = base + fraction * (y1 - y0);
        if fraction.is_normal()
            && value.is_finite()
            && value.abs() > base.abs() * Value::EPSILON.sqrt()
        {
            return value;
        }
        exact_segment((x0, y0), (x1, y1), x)
    }
}

#[cold]
fn exact_segment((x0, y0): (Value, Value), (x1, y1): (Value, Value), x: Value) -> Value {
    // Overflow, underflow or strong cancellation can lose even a finite
    // answer. Expand both terms of (x1 - x) y0 + (x - x0) y1 before rounding.
    use rspice_veriloga_runtime::arithmetic::{ArithmeticError, sum_products_ratio};
    match sum_products_ratio(
        [(x1, y0), (-x, y0), (x, y1), (-x0, y1)].into_iter(),
        [(x1, 1.0), (-x0, 1.0)].into_iter(),
    ) {
        Ok(value) => value,
        Err(ArithmeticError::Overflow { negative }) => {
            if negative {
                Value::NEG_INFINITY
            } else {
                Value::INFINITY
            }
        }
        Err(_) => Value::NAN,
    }
}

/// Whether rounding an inverse clock may dominate a segment's short side.
#[doc(hidden)]
#[inline]
pub fn near_segment_knot(left: Value, right: Value, time: Value) -> bool {
    // A short segment far from zero can lose significant bits even
    // between its knots when subtracting two nearly equal local clocks.
    let margin = (right - left).max(left.abs()) * Value::EPSILON.sqrt();
    time - left <= margin || right - time <= margin
}

/// Evaluate a ramp when the inverse clock is a sum of products divided
/// by a scale. Keep each term separate through the final value ratio.
#[doc(hidden)]
#[cold]
pub fn interpolate_projected_segment<const N: usize>(
    (x0, y0): (Value, Value),
    (x1, y1): (Value, Value),
    scale: Value,
    clock: [(Value, Value); N],
) -> Value {
    let numerator = [[x1, scale, y0], [-x0, scale, y1]].into_iter().chain(
        clock
            .into_iter()
            .flat_map(|(a, b)| [[a, b, y1], [-a, b, y0]]),
    );
    // The scheduled endpoint clocks already selected this ramp. When
    // their rounding differs from a repeat seam's, the inverse clock
    // can fall outside that interval. Do not extrapolate a new peak.
    let (low, high) = if y0 <= y1 { (y0, y1) } else { (y1, y0) };
    match rspice_veriloga_runtime::arithmetic::sum_triple_products_ratio(
        numerator,
        [[x1, scale, 1.0], [-x0, scale, 1.0]],
    ) {
        Ok(value) if low <= high => value.clamp(low, high),
        Err(rspice_veriloga_runtime::arithmetic::ArithmeticError::Overflow { negative }) => {
            if negative {
                low
            } else {
                high
            }
        }
        _ => Value::NAN,
    }
}

/// Interpolate or extrapolate a single finite segment.
#[doc(hidden)]
#[inline]
pub fn interpolate_segment((x0, y0): (Value, Value), (x1, y1): (Value, Value), x: Value) -> Value {
    segment_interpolator(x0, x1, x)(y0, y1)
}

/// Smallest PWL feature interval, discarding interior knots in constant runs.
/// Keep both sides of ideal jumps and the complete width of a flat pulse;
/// redundant flat knots must not force an arbitrarily fine integration grid.
#[doc(hidden)]
pub fn minimum_pwl_interval(points: impl IntoIterator<Item = (Value, Value)>) -> Option<Value> {
    let mut points = pwl_event_points(points, false);
    let mut previous = points.next()?;
    let mut minimum: Option<Value> = None;
    let mut changes = false;
    for point in points {
        changes |= point.1 != previous.1;
        let interval = (point.0 - previous.0).abs();
        if interval > 0.0 && interval.is_finite() {
            minimum = Some(minimum.map_or(interval, |value| value.min(interval)));
        }
        previous = point;
    }
    if changes { minimum } else { None }
}

/// PWL event knots, optionally retaining every authored point. Interior knots
/// of a constant run do not change the value or slope; retaining them as
/// physical events can demand a meaningless tiny integration step.
#[doc(hidden)]
pub fn pwl_event_points(
    points: impl IntoIterator<Item = (Value, Value)>,
    retain_flat_knots: bool,
) -> impl Iterator<Item = (Value, Value)> {
    let mut points = points.into_iter().peekable();
    let mut previous: Option<(Value, Value)> = None;
    std::iter::from_fn(move || {
        loop {
            let point = points.next()?;
            let flat = !retain_flat_knots
                && previous.is_some_and(|previous| previous.1 == point.1)
                && points.peek().is_some_and(|next| next.1 == point.1);
            previous = Some(point);
            if !flat {
                return Some(point);
            }
        }
    })
}

/// Map a PWL clock into its repeated tail. The authored endpoint is retained
/// at exact repeat boundaries; the next representable instant belongs to the
/// next cycle. A tolerance in seconds would flatten small waveforms and hold
/// discontinuous endpoints past their seam.
#[doc(hidden)]
pub fn pwl_repeated_time(
    time: Value,
    first: Value,
    last: Value,
    repeat_from: Option<Value>,
) -> Value {
    pwl_repeated_time_with_delay(time, first, last, repeat_from, 0.0)
}

#[doc(hidden)]
pub fn pwl_repeated_time_with_delay(
    time: Value,
    first: Value,
    last: Value,
    repeat_from: Option<Value>,
    delay: Value,
) -> Value {
    pwl_repeated_time_and_offset(time, first, last, repeat_from, delay).0
}

/// Invert a selected repeat interval without rounding its origin onto
/// the event grid. The scheduler chooses the cycle, while samples inside
/// a ramp still see the authored delay, time offset and period.
#[inline]
#[doc(hidden)]
pub fn pwl_cycle_time(
    time: Value,
    delay: Value,
    offset: Value,
    period: Value,
    cycle: Value,
    scale: Value,
) -> Value {
    let mut shifted = time;
    let mut correction = 0.0;
    if delay != 0.0 {
        compensated_add(&mut shifted, &mut correction, -delay);
    }
    if offset != 0.0 {
        compensated_add(&mut shifted, &mut correction, -offset);
    }
    let residual = (-period).mul_add(cycle, shifted);
    let local = residual + correction;
    if local.is_normal() && local.abs() > correction.abs() * Value::EPSILON.sqrt() {
        return local / scale;
    }
    // Cancellation and subnormal raw times can require applying the
    // scale before the first rounding.
    rspice_veriloga_runtime::arithmetic::sum_products_ratio(
        [(time, 1.0), (-delay, 1.0), (-offset, 1.0), (-period, cycle)].into_iter(),
        [(scale, 1.0)].into_iter(),
    )
    .unwrap_or(local / scale)
}

/// The local table time and the scheduled cycle offset. Keep the selected
/// cycle instead of reconstructing it from an already rounded local time.
#[doc(hidden)]
pub fn pwl_repeated_time_and_offset(
    time: Value,
    first: Value,
    last: Value,
    repeat_from: Option<Value>,
    delay: Value,
) -> (Value, Value) {
    let Some((start, period)) = pwl_repeat_geometry(first, last, repeat_from) else {
        return (time - delay, 0.0);
    };
    let Some((phase, cycle)) = pwl_repeat_phase_and_cycle(time, last + delay, period) else {
        return (time - delay, 0.0);
    };
    let cycle = if phase > 0.0 { cycle + 1.0 } else { cycle };
    let local = if phase == 0.0 {
        last
    } else if cycle >= 1.0 / Value::EPSILON {
        // Past consecutive representable cycles only the reduced phase
        // distinguishes points in the repeated tail.
        if phase > 0.0 {
            start + phase
        } else {
            last + phase
        }
    } else {
        pwl_cycle_time(time, delay, 0.0, period, cycle, 1.0).clamp(start, last)
    };
    (local, period * cycle)
}

/// Distance in seconds from the nearest represented repeat seam, positive
/// toward the next raw cycle even when time scaling reverses the waveform.
/// Subtract the same absolute clock the scheduler emits. Removing a large
/// offset before reducing the time can round an entire ramp onto its seam.
#[doc(hidden)]
pub fn pwl_repeat_displacement(time: Value, end: Value, period: Value) -> Option<Value> {
    pwl_repeat_phase_and_cycle(time, end, period).map(|(phase, _)| phase)
}

#[doc(hidden)]
pub fn pwl_repeat_phase_and_cycle(
    time: Value,
    end: Value,
    period: Value,
) -> Option<(Value, Value)> {
    if !time.is_finite()
        || !end.is_finite()
        || !period.is_finite()
        || period == 0.0
        || (if period > 0.0 { time < end } else { time > end })
    {
        return None;
    }
    let elapsed = time - end;
    let mut cycle = (elapsed / period).round();
    let mut distance = time - (end + period * cycle);
    // At large indices the rounded quotient can select the seam next to
    // the one the scheduler emitted. Resolve it without a time tolerance.
    if cycle >= 0.125 / Value::EPSILON && distance != 0.0 {
        let next = cycle
            + if (distance > 0.0) == (period > 0.0) {
                1.0
            } else {
                -1.0
            };
        let adjacent = time - scaled_table_time(next, period, end);
        if adjacent.abs() < distance.abs() {
            distance = adjacent;
            cycle = next;
        }
    }
    if distance.abs() < period.abs() {
        Some((if period > 0.0 { distance } else { -distance }, cycle))
    } else {
        pwl_distant_phase(time, end, period)
    }
}

// The elapsed time or the cycle product can overflow before an opposing
// offset brings the selected seam back into range.
#[cold]
fn pwl_distant_phase(time: Value, end: Value, period: Value) -> Option<(Value, Value)> {
    let position = source_cycle_position(time, end, period);
    if position < 1.0 / Value::EPSILON {
        let cycle = position.round();
        let distance = time - scaled_table_time(cycle, period, end);
        let direction = period.signum();
        if distance.abs() < period.abs() {
            return Some((direction * distance, cycle));
        }
        // The nearest seam can be outside the represented range even when
        // the quotient rounds to that integer. Count from its predecessor.
        if !distance.is_finite() && cycle > 0.0 {
            let previous = cycle - 1.0;
            let phase = direction * (time - scaled_table_time(previous, period, end));
            if phase.is_finite() {
                return Some((phase, previous));
            }
        }
    }
    // A direct lookup can reach a quotient beyond the represented event train.
    let elapsed = time - end;
    let phase = if elapsed.is_finite() {
        (elapsed % period).abs()
    } else {
        // Opposing clocks can overflow even after signed remainder.
        let a = (time % period).abs();
        let b = (end % period).abs();
        let wrap = period.abs() - b;
        if a >= wrap { a - wrap } else { a + b }
    };
    phase.is_finite().then_some((phase, position.floor()))
}

/// Resolve a repeat span before applying any offset to its source clock.
#[doc(hidden)]
pub fn pwl_repeat_geometry(
    first: Value,
    last: Value,
    repeat_from: Option<Value>,
) -> Option<(Value, Value)> {
    let start = repeat_from.filter(|start| start.is_finite())?.max(first);
    let period = last - start;
    (period.is_finite() && period > 0.0).then_some((start, period))
}

/// One represented clock for a repeated seam, shared by source-side evaluation
/// and scheduling. Adding a period independently to both endpoint clocks can
/// otherwise split one seam into adjacent floating-point timestamps.
#[doc(hidden)]
pub fn pwl_event_clock(
    point: Value,
    start: Value,
    end: Value,
    period: Value,
    cycle: Value,
) -> Value {
    if point == start && cycle > 0.0 {
        scaled_table_time(cycle - 1.0, period, end)
    } else {
        scaled_table_time(cycle, period, point)
    }
}

/// Neumaier compensated accumulation. Callers scale their operands when an
/// unscaled sum could overflow; compensation recovers low-order terms lost
/// when finite contributions of opposite sign nearly cancel.
#[inline]
#[doc(hidden)]
pub fn compensated_add(sum: &mut Value, correction: &mut Value, value: Value) {
    let next = *sum + value;
    *correction += if sum.abs() >= value.abs() {
        (*sum - next) + value
    } else {
        (value - next) + *sum
    };
    *sum = next;
}

/// The smallest timestep Xyce will take at `current_time`, and the scale its
/// breakpoint comparisons are measured against.
///
/// Xyce derives this from the floating-point resolution of the clock itself:
/// once a step is small enough that adding it to the current time changes only
/// the last few bits, advancing it means nothing. Twice this value is the
/// tolerance for deciding whether a transient has landed *on* a waveform
/// breakpoint, which is why a source waveform needs it as much as the step
/// controller does.
///
/// Multiplying before taking the magnitude would overflow near `Value::MAX`, so
/// the magnitude comes first; a non-finite clock has no resolution to speak of
/// and yields zero.
#[must_use]
pub fn xyce_hard_min_timestep(current_time: Value) -> Value {
    if current_time.is_finite() {
        current_time.abs() * (10.0 * Value::EPSILON)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_dense_solves_preserve_row_scales_and_tiny_complex_pivots() {
        use crate::Complex64;
        for (first, second) in [
            (1.0, 1.0),
            (1e-300, 1e300),
            (1e300, 1e-300),
            (Value::from_bits(4), 1.0),
        ] {
            let matrix = [
                [2.0 * first, first, Value::NAN],
                [second, -3.0 * second, Value::NAN],
                [Value::NAN; 3],
            ];
            let rhs = [first, 11.0 * second, Value::NAN];
            let real = solve_small_dense(&matrix, &rhs, 2).unwrap();
            let complex_matrix = matrix.map(|row| row.map(|v| Complex64::new(v, v)));
            let complex_rhs = rhs.map(|v| Complex64::new(v, v));
            let complex = solve_small_dense(&complex_matrix, &complex_rhs, 2).unwrap();
            for ((a, b), expected) in real.into_iter().zip(complex).zip([2.0, -3.0, 0.0]) {
                assert!((a - expected).abs() < 1e-13);
                assert!((b - Complex64::new(expected, 0.0)).norm() < 1e-13);
            }
        }
        for (pivot, drive) in [(1e-200, 1.0), (1e-300, 1.0), (1e-150, 1e-200)] {
            let matrix = [
                [Complex64::new(1.0, 0.0), Complex64::default()],
                [Complex64::new(1.0, 0.0), Complex64::new(0.0, pivot)],
            ];
            let rhs = [Complex64::default(), Complex64::new(drive, 0.0)];
            let solution = solve_small_dense(&matrix, &rhs, 2).unwrap();
            assert_eq!(solution[0], rhs[0]);
            assert!((solution[1].im / (drive / pivot) + 1.0).abs() < 1e-14);
            assert_eq!(solution[1].re, 0.0);
        }
    }

    #[test]
    fn small_dense_multiple_rhs_preserve_independent_solution_scales() {
        let matrix = [[2e-200, 1e-200], [1e200, -3e200]];
        let rhs = [
            [1e-200, 0.0, -6e-200, 1e-300],
            [11e200, 0.0, 18e200, 11e100],
        ];
        let expected = [[2.0, 0.0, 0.0, 2e-100], [-3.0, 0.0, -6.0, -3e-100]];
        let actual = solve_small_dense_many(&matrix, &rhs, 2).unwrap();
        for (row, reference) in actual.iter().zip(expected) {
            for (&value, expected) in row.iter().zip(reference) {
                if expected == 0.0 {
                    assert!(value.abs() < 1e-13);
                } else {
                    assert!((value / expected - 1.0).abs() < 1e-13);
                }
            }
        }
        let independent = solve_small_dense_many(&[[1.0]], &[[1e300, 1e-300]], 1).unwrap();
        assert_eq!(independent, [[1e300, 1e-300]]);
        let mixed_rows =
            solve_small_dense_many(&[[1.0, 0.0], [0.0, 1.0]], &[[1e300], [1e-300]], 2).unwrap();
        assert_eq!(mixed_rows, [[1e300], [1e-300]]);
        // Row equilibration loses the 1e-300 coupling. Its actual product
        // with x[1]=1e300 is significant, so the original residual must fail.
        assert!(solve_small_dense(&[[1e300, 1e-300], [0.0, 1.0]], &[1.0, 1e300], 2).is_none());
        for column in 0..4 {
            let mut invalid = rhs;
            invalid[0][column] = Value::NAN;
            assert!(solve_small_dense_many(&matrix, &invalid, 2).is_none());
        }
    }

    #[test]
    fn small_dense_solves_reject_invalid_or_singular_systems() {
        use crate::Complex64;
        assert_eq!(
            solve_small_dense(&[[Value::NAN; 2]; 2], &[Value::NAN; 2], 0),
            Some([0.0; 2])
        );
        assert!(solve_small_dense(&[[1.0; 2]; 2], &[1.0; 2], 3).is_none());
        for rhs in [[0.0, 0.0], [1.0, 2.0]] {
            assert!(solve_small_dense(&[[1.0; 2]; 2], &rhs, 2).is_none());
            assert!(
                solve_small_dense(
                    &[[Complex64::new(1.0, 1.0); 2]; 2],
                    &rhs.map(|x| Complex64::new(x, 0.0)),
                    2
                )
                .is_none()
            );
        }
        for invalid in [Value::NAN, Value::INFINITY, Value::NEG_INFINITY] {
            for lane in 0..2 {
                let mut rhs = [1.0, 2.0];
                rhs[lane] = invalid;
                assert!(solve_small_dense(&[[1.0, 0.0], [0.0, 1.0]], &rhs, 2).is_none());
                for col in 0..2 {
                    let mut matrix = [[1.0, 0.0], [0.0, 1.0]];
                    matrix[lane][col] = invalid;
                    assert!(solve_small_dense(&matrix, &[1.0, 2.0], 2).is_none());
                    assert!(
                        solve_small_dense(
                            &matrix.map(|r| r.map(|x| Complex64::new(0.0, x))),
                            &[Complex64::new(1.0, 0.0); 2],
                            2
                        )
                        .is_none()
                    );
                }
            }
        }
        assert!(solve_small_dense(&[[Value::MIN_POSITIVE]], &[Value::MAX], 1).is_none());
    }

    #[test]
    fn residual_norms_preserve_finite_scale_and_reject_every_nonfinite_entry() {
        for scale in [Value::from_bits(1), 1e-300, 1e-200, 1.0, 1e200, 1e307] {
            let values = [3.0 * scale, -4.0 * scale];
            assert_eq!(infinity_norm(&values), 4.0 * scale);
        }
        assert_eq!(infinity_norm(&[]), 0.0);
        for lane in 0..10 {
            for invalid in [Value::NAN, Value::INFINITY, Value::NEG_INFINITY] {
                let mut values = [1.0; 10];
                values[lane] = invalid;
                assert_eq!(infinity_norm(&values), Value::INFINITY);
            }
        }
    }

    #[test]
    fn segment_values_keep_small_residuals_and_extreme_finite_ranges() {
        let near = 1.0_f64.next_down();
        assert_eq!(
            interpolate_segment((0., 1e30), (1., 1.), near),
            1.0 + (1.0 - near) * 1e30
        );
        assert_eq!(interpolate_segment((0., 1e30), (1., 1.), 1.), 1.0);
        assert_eq!(
            interpolate_segment((0., 1e30), (1., 1.), 1.0_f64.next_up()),
            1.0 - Value::EPSILON * 1e30
        );
        assert_eq!(interpolate_segment((0., -1e308), (1., 1e308), 0.5), 0.0);
        assert_eq!(interpolate_segment((-1e308, 0.), (1e308, 1.), 0.), 0.5);
        for (a, b, x) in [
            (-1e308, 1e308, 1.0),
            (-1.0, 1.0, 1e-18),
            (0.0, 1e308, 1e-300),
            (0.0, Value::from_bits(1), -1.0),
        ] {
            assert_eq!(interpolate_segment((a, a), (b, b), x), x);
            assert_eq!(interpolate_segment((b, b), (a, a), x), x);
        }
    }

    #[test]
    fn pwl_feature_width_ignores_redundant_holds_and_retains_ideal_pulses() {
        assert_eq!(
            minimum_pwl_interval([
                (0.0, 0.0),
                (1e-300, 0.0),
                (0.25, 0.0),
                (0.5, 1.0),
                (1.0, 0.0)
            ]),
            Some(0.25)
        );
        assert_eq!(
            minimum_pwl_interval([
                (0.0, 0.0),
                (0.5, 0.0),
                (0.5, 1.0),
                (0.6, 1.0),
                (0.6, 0.0),
                (1.0, 0.0)
            ]),
            Some(0.6 - 0.5)
        );
        assert_eq!(
            minimum_pwl_interval([(0.0, 1.0), (1e-300, 1.0), (1.0, 1.0)]),
            None
        );
    }

    #[test]
    fn pwl_phase_survives_an_unrepresentable_nearest_seam() {
        for scale in [Value::MAX, -Value::MAX] {
            // Even the sum of the two signed remainders would overflow.
            let (phase, cycle) =
                pwl_repeat_phase_and_cycle(0.86 * scale, -0.7 * scale, 0.9 * scale).unwrap();
            assert_eq!(cycle, 1.0);
            assert!((phase / scale.abs() - 0.66).abs() <= Value::EPSILON);
            // The quotient rounds to three, but the third seam lies beyond MAX.
            let (phase, cycle) =
                pwl_repeat_phase_and_cycle(scale, -0.35 * scale, 0.45 * scale).unwrap();
            assert_eq!(cycle, 2.0);
            assert!((phase / scale.abs() - 0.45).abs() <= Value::EPSILON);
            // Beyond consecutive cycles only the reduced phase is meaningful.
            let period = scale.signum() * 11.0;
            assert_eq!(pwl_repeat_displacement(scale, -scale, period), Some(6.0));
        }
    }

    #[test]
    fn xyce_hard_minimum_tracks_current_time_machine_precision() {
        let transition_time = 5.380_978_556_560e-4;
        assert_eq!(xyce_hard_min_timestep(0.0).to_bits(), 0.0f64.to_bits());
        assert_eq!(
            xyce_hard_min_timestep(transition_time).to_bits(),
            (transition_time * 10.0 * Value::EPSILON).to_bits()
        );
        assert_eq!(
            xyce_hard_min_timestep(-transition_time).to_bits(),
            (transition_time * 10.0 * Value::EPSILON).to_bits()
        );
        assert_eq!(xyce_hard_min_timestep(Value::NAN), 0.0);
        assert_eq!(xyce_hard_min_timestep(Value::INFINITY), 0.0);
        assert_eq!(xyce_hard_min_timestep(Value::NEG_INFINITY), 0.0);
    }

    #[test]
    fn xyce_hard_min_timestep_avoids_intermediate_overflow() {
        let minimum = xyce_hard_min_timestep(Value::MAX);

        assert!(minimum.is_finite());
        assert!(minimum > 0.0);
        assert_eq!(minimum, Value::MAX * (10.0 * Value::EPSILON));
    }
}
