//! The ratios a distortion (`.disto`) analysis makes of the products it solves, and where one has
//! no value.

use num_complex::Complex64;

use crate::analysis_type::AnalysisType;

/// The quantity a distortion analysis shows by its curve `name` where a deck
/// names the quantity alone: `V(out)` for the level at a fundamental,
/// `|V(out) F1|`, and for a product over the fundamental, `|V(out) 2f1/F1|`.
/// Where that ratio has no value the analysis holds the product's own level,
/// `|V(out) 2f1|`, as `holds` says, and that one is shown for it. `None` for
/// a phase and a total distortion, and for the curves of other analyses.
#[must_use]
pub fn shown_quantity(
    analysis_type: AnalysisType,
    name: &str,
    holds: impl FnOnce(&str) -> bool,
) -> Option<&str> {
    if analysis_type != AnalysisType::Disto {
        return None;
    }
    let level = name.strip_prefix('|')?.strip_suffix('|')?;
    let quantity = quantity_of(level)?;
    let replaced = level
        .strip_suffix("/F1")
        .is_some_and(|product| holds(&format!("|{product}|")));
    (!replaced).then_some(quantity)
}

/// The quantity the distortion curve `name` is of, without its bars or the
/// phase call around it: `V(out)` for `V(out) F1`, `V(out) 2f1`,
/// `V(out) 2f1/F1` and `V(out) THD`. `None` for any other name.
#[must_use]
pub fn quantity_of(name: &str) -> Option<&str> {
    let (quantity, of) = name.rsplit_once(' ')?;
    let product = of.strip_suffix("/F1").unwrap_or(of);
    (matches!(of, "F1" | "F2" | "THD") || super::distortion_product(product).is_some())
        .then_some(quantity)
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quantity_is_shown_by_its_levels_and_its_distortion() {
        let held = ["|V(sq) 2f1|", "|V(sq) 2f1/F1|", "|V(out) 2f1/F1|"];
        let shown = |kind, name| shown_quantity(kind, name, |other| held.contains(&other));
        for (name, quantity) in [
            ("|V(out) F1|", Some("V(out)")),
            ("|V(out) F2|", Some("V(out)")),
            ("|V(out) 2f1/F1|", Some("V(out)")),
            ("|I(V1) 2f1-f2/F1|", Some("I(V1)")),
            ("|V(sq) 2f1|", Some("V(sq)")),
            ("|V(sq) 2f1/F1|", None),
            ("phase(V(out) 2f1/F1)", None),
            ("V(out) THD", None),
        ] {
            assert_eq!(shown(AnalysisType::Disto, name), quantity, "{name}");
        }
        assert_eq!(shown(AnalysisType::Ac, "|V(out) F1|"), None);
    }
}
