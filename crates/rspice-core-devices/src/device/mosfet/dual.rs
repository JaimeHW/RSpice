//! Forward derivatives by the branch voltages of a MOS transistor, shared by
//! the native MOS equations.

use crate::Value;
use std::array::from_fn;
use std::ops::{Add, Div, Mul, Neg, Sub};

/// A value and its derivatives by the last `N` of the gate's, the drain's and
/// the bulk's voltages. It does not depend on the ones before.
#[derive(Debug, Clone, Copy)]
pub(super) struct Dual<const N: usize> {
    pub(super) value: Value,
    pub(super) derivative: [Value; N],
}

/// By all three voltages.
pub(super) type Dual3 = Dual<3>;

impl<const N: usize> Dual<N> {
    #[inline]
    pub(super) fn constant(value: Value) -> Self {
        Self {
            value,
            derivative: [0.0; N],
        }
    }

    #[inline]
    pub(super) fn variable(value: Value, index: usize) -> Self {
        let mut derivative = [0.0; N];
        derivative[index] = 1.0;
        Self { value, derivative }
    }

    /// The same by `M` voltages.
    #[inline]
    pub(super) fn widen<const M: usize>(self) -> Dual<M> {
        const { assert!(M >= N) };
        let mut derivative = [0.0; M];
        derivative[M - N..].copy_from_slice(&self.derivative);
        Dual {
            value: self.value,
            derivative,
        }
    }

    #[inline]
    pub(super) fn sqrt(self) -> Self {
        let value = self.value.sqrt();
        if value > 0.0 && value.is_finite() {
            self.map_unary(value, 0.5 / value)
        } else {
            Self::constant(value)
        }
    }

    #[inline]
    pub(super) fn powf(self, exponent: Value) -> Self {
        let value = self.value.powf(exponent);
        if self.value > 0.0 && value.is_finite() {
            // The power below is this one over its argument, unless rounding
            // to a subnormal number took digits off it.
            let below = if value.is_normal() {
                value / self.value
            } else {
                self.value.powf(exponent - 1.0)
            };
            self.map_unary(value, exponent * below)
        } else {
            Self::constant(value)
        }
    }

    #[inline]
    pub(super) fn exp(self) -> Self {
        let value = self.value.exp();
        if value.is_finite() {
            self.map_unary(value, value)
        } else {
            Self::constant(value)
        }
    }

    #[inline]
    pub(super) fn ln(self) -> Self {
        let value = self.value.ln();
        if value.is_finite() {
            self.map_unary(value, self.value.recip())
        } else {
            Self::constant(value)
        }
    }

    #[inline]
    pub(super) fn max_const(self, floor: Value) -> Self {
        if self.value > floor {
            self
        } else {
            Self::constant(floor)
        }
    }

    #[inline]
    pub(super) fn max(self, other: Self) -> Self {
        if self.value >= other.value {
            self
        } else {
            other
        }
    }

    #[inline]
    pub(super) fn map_unary(self, value: Value, scale: Value) -> Self {
        Self {
            value,
            derivative: self.derivative.map(|slope| slope * scale),
        }
    }

    #[inline]
    pub(super) fn sanitized_derivative(self, index: usize) -> Value {
        let value = self.derivative[index];
        if value.is_finite() { value } else { 0.0 }
    }
}

impl<const N: usize> Add for Dual<N> {
    type Output = Self;

    #[inline]
    fn add(self, rhs: Self) -> Self::Output {
        Self {
            value: self.value + rhs.value,
            derivative: from_fn(|i| self.derivative[i] + rhs.derivative[i]),
        }
    }
}

impl<const N: usize> Add<Value> for Dual<N> {
    type Output = Self;

    #[inline]
    fn add(self, rhs: Value) -> Self::Output {
        Self {
            value: self.value + rhs,
            derivative: self.derivative,
        }
    }
}

impl<const N: usize> Add<Dual<N>> for Value {
    type Output = Dual<N>;

    #[inline]
    fn add(self, rhs: Dual<N>) -> Self::Output {
        rhs + self
    }
}

impl<const N: usize> Sub for Dual<N> {
    type Output = Self;

    #[inline]
    fn sub(self, rhs: Self) -> Self::Output {
        Self {
            value: self.value - rhs.value,
            derivative: from_fn(|i| self.derivative[i] - rhs.derivative[i]),
        }
    }
}

impl<const N: usize> Sub<Value> for Dual<N> {
    type Output = Self;

    #[inline]
    fn sub(self, rhs: Value) -> Self::Output {
        Self {
            value: self.value - rhs,
            derivative: self.derivative,
        }
    }
}

impl<const N: usize> Sub<Dual<N>> for Value {
    type Output = Dual<N>;

    #[inline]
    fn sub(self, rhs: Dual<N>) -> Self::Output {
        Dual {
            value: self - rhs.value,
            derivative: rhs.derivative.map(|slope| -slope),
        }
    }
}

#[expect(
    clippy::suspicious_arithmetic_impl,
    reason = "The product rule adds the derivative contributions of both factors."
)]
impl<const N: usize> Mul for Dual<N> {
    type Output = Self;

    #[inline]
    fn mul(self, rhs: Self) -> Self::Output {
        Self {
            value: self.value * rhs.value,
            derivative: from_fn(|i| {
                self.derivative[i] * rhs.value + self.value * rhs.derivative[i]
            }),
        }
    }
}

impl<const N: usize> Mul<Value> for Dual<N> {
    type Output = Self;

    #[inline]
    fn mul(self, rhs: Value) -> Self::Output {
        self.map_unary(self.value * rhs, rhs)
    }
}

impl<const N: usize> Mul<Dual<N>> for Value {
    type Output = Dual<N>;

    #[inline]
    fn mul(self, rhs: Dual<N>) -> Self::Output {
        rhs * self
    }
}

impl<const N: usize> Div for Dual<N> {
    type Output = Self;

    #[inline]
    fn div(self, rhs: Self) -> Self::Output {
        let denominator = rhs.value * rhs.value;
        Self {
            value: self.value / rhs.value,
            derivative: from_fn(|i| {
                (self.derivative[i] * rhs.value - self.value * rhs.derivative[i]) / denominator
            }),
        }
    }
}

impl<const N: usize> Div<Value> for Dual<N> {
    type Output = Self;

    #[inline]
    fn div(self, rhs: Value) -> Self::Output {
        Self {
            value: self.value / rhs,
            derivative: self.derivative.map(|slope| slope / rhs),
        }
    }
}

impl<const N: usize> Div<Dual<N>> for Value {
    type Output = Dual<N>;

    #[inline]
    fn div(self, rhs: Dual<N>) -> Self::Output {
        Dual::constant(self) / rhs
    }
}

impl<const N: usize> Neg for Dual<N> {
    type Output = Self;

    #[inline]
    fn neg(self) -> Self::Output {
        Self {
            value: -self.value,
            derivative: self.derivative.map(|slope| -slope),
        }
    }
}
