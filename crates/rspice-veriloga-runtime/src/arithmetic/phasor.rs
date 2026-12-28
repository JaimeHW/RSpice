//! Complex AC intermediates. Each component keeps its own exponent until
//! the final matrix or RHS entry. Even a real gain outside the normal range
//! may feed a later integral, derivative or copy count that brings it back.

use super::{ArithmeticError, ScaledValue as Scalar, sum_products};
use num_complex::Complex64;

/// An AC intermediate with separately scaled real and imaginary components.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct Phasor {
    pub re: Scalar,
    pub im: Scalar,
}

impl Phasor {
    #[inline]
    pub fn new(re: f64, im: f64) -> Self {
        Self {
            re: Scalar::new(re),
            im: Scalar::new(im),
        }
    }

    #[inline]
    pub fn angular(frequency: f64, integral: bool) -> Self {
        let omega = Scalar::new(std::f64::consts::TAU).multiply(Scalar::new(frequency));
        Self {
            re: Scalar::new(0.),
            im: if integral {
                Scalar::new(-1.).divide(omega)
            } else {
                omega
            },
        }
    }

    #[inline]
    pub fn is_zero(self) -> bool {
        self.re.is_zero() && self.im.is_zero()
    }

    #[inline]
    pub fn is_regular(self) -> bool {
        self.re.is_regular() && self.im.is_regular()
    }

    #[inline]
    pub fn finish(self, scale: f64) -> Complex64 {
        Complex64::new(
            self.re.multiply_binary64(scale),
            self.im.multiply_binary64(scale),
        )
    }

    #[inline]
    pub fn scaled(self, scale: Scalar) -> Self {
        Self {
            re: self.re.multiply(scale),
            im: self.im.multiply(scale),
        }
    }

    #[inline]
    pub fn multiply(self, other: Self) -> Self {
        if self.re.is_zero() {
            return Self {
                re: self.im.multiply(other.im).negated(),
                im: self.im.multiply(other.re),
            };
        }
        if self.im.is_zero() {
            return other.scaled(self.re);
        }
        if other.im.is_zero() {
            return self.scaled(other.re);
        }
        Self {
            re: Scalar::product_sum(self.re, other.re, self.im.negated(), other.im),
            im: Scalar::product_sum(self.im, other.re, self.re, other.im),
        }
    }

    /// A feed or output of a transfer. A single feed needs only a scale and
    /// offset. With several, preserve small terms across later cancellation.
    #[inline]
    pub fn sum(
        input: f64,
        terms: impl ExactSizeIterator<Item = (usize, f64)> + Clone,
        values: &[Self],
    ) -> Result<Self, ArithmeticError> {
        Self::sum_scaled(Scalar::new(input), terms, values)
    }

    /// Sum a direct input measured with a non-unit solver seed and the
    /// incoming feeds, keeping the direct exponent through cancellation.
    #[inline]
    pub fn sum_scaled(
        input: Scalar,
        terms: impl ExactSizeIterator<Item = (usize, f64)> + Clone,
        values: &[Self],
    ) -> Result<Self, ArithmeticError> {
        if terms.len() <= 1 {
            let Some((index, weight)) = terms.into_iter().next() else {
                return Ok(Self {
                    re: input,
                    im: Scalar::new(0.),
                });
            };
            let value = values[index];
            if weight == 1. || weight == -1. {
                let mut v = if weight == 1. {
                    value
                } else {
                    Self {
                        re: value.re.negated(),
                        im: value.im.negated(),
                    }
                };
                if !input.is_zero() {
                    v.re = v.re.plus(input);
                }
                return Ok(v);
            }
            let mut v = value.scaled(Scalar::new(weight));
            if !input.is_zero() {
                v.re = Scalar::product_sum(value.re, Scalar::new(weight), input, Scalar::new(1.));
            }
            return Ok(v);
        }
        let axis = |offset: Scalar, part: fn(Self) -> Scalar| {
            let factors = std::iter::once((offset, 1.))
                .chain(terms.clone().map(|(i, weight)| (part(values[i]), weight)));
            if factors.clone().all(|(v, _)| v.is_regular())
                && let Ok(value) = sum_products(factors.clone().map(|(v, w)| (v.binary64(), w)))
                && value.is_normal()
            {
                return Ok(Scalar::new(value));
            }
            if factors.clone().all(|(v, w)| v.is_zero() || w == 0.) {
                return Ok(Scalar::new(0.));
            }
            let one = Scalar::new(1.);
            Scalar::sum_triple_products_ratio(
                factors.map(|(v, w)| [v, Scalar::new(w), one]),
                [[one; 3]].into_iter(),
            )
        };
        Ok(Self {
            re: axis(input, |v| v.re)?,
            im: axis(Scalar::new(0.), |v| v.im)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_and_imaginary_parts_can_have_opposite_extreme_exponents() {
        for scale in [1e-250, 1e250] {
            let x = Phasor::new(1e250, -1e-250).scaled(Scalar::new(scale));
            let y = x.multiply(Phasor::new(0., 1.)).finish(1. / scale);
            assert!((y.re / 1e-250 - 1.).abs() < 1e-14);
            assert!((y.im / 1e250 - 1.).abs() < 1e-14);
        }
    }

    #[test]
    fn nested_terms_cancel_before_components_are_narrowed() {
        let a = Phasor::new(1e250, -1e-250).scaled(Scalar::new(1e250));
        let b = Phasor::new(1e-100, 1e-100);
        let z = Phasor::sum(0., [(0, 1.), (1, 1.), (0, -1.)].into_iter(), &[a, b]).unwrap();
        assert_eq!(z.finish(1.), b.finish(1.));
    }
}
