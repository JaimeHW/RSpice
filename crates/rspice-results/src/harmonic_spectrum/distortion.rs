//! The ratios a distortion (`.disto`) analysis makes of the products it solves, and where one has
//! no value.

use num_complex::Complex64;

/// `product` over the F1 response of the same quantity: zero where the
/// quantity has neither, and NaN where it has the product alone or the ratio
/// is beyond what a number holds.
#[must_use]
pub fn product_ratio(product: Complex64, fundamental: Complex64) -> Complex64 {
    let zero = Complex64::new(0.0, 0.0);
    if product == zero {
        return zero;
    }
    let ratio = product / fundamental;
    if fundamental == zero || !ratio.re.is_finite() || !ratio.im.is_finite() {
        Complex64::new(f64::NAN, f64::NAN)
    } else {
        ratio
    }
}

/// The total harmonic distortion, in percent, of the second and third
/// harmonics' ratios: NaN where one of them has no value.
#[must_use]
pub fn total_harmonic_distortion(second: Complex64, third: Complex64) -> f64 {
    let percent = second.norm().hypot(third.norm()) * 100.0;
    if second.is_nan() || third.is_nan() || !percent.is_finite() {
        f64::NAN
    } else {
        percent
    }
}
