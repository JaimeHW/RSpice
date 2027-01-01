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

/// The name of a distortion curve without the product it ends in: `V(out)`
/// for `V(out) F1`, `V(out) 2f1` and `V(out) 2f1/F1`. Any other name is
/// whole.
#[must_use]
pub fn without_product(name: &str) -> &str {
    name.rsplit_once(' ')
        .filter(|(_, product)| {
            let product = product.strip_suffix("/F1").unwrap_or(product);
            product == "F1" || super::distortion_product(product).is_some()
        })
        .map_or(name, |(quantity, _)| quantity)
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
