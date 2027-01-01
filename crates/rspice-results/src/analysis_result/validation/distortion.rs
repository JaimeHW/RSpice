//! Admit the gaps of a distortion analysis only where the curves kept beside them prove them.

use super::{AnalysisResult, AnalysisType, RetainedWaveform};
use crate::harmonic_spectrum::distortion::{product_ratio, total_harmonic_distortion};
use num_complex::Complex64;

/// Whether every missing sample of `curve` is one the analysis leaves: a
/// product's ratio where the quantity's F1 response and the product itself,
/// both kept beside it, make none, and a THD where a harmonic's kept ratio is
/// such a gap.
pub(super) fn verified_gaps<W: AsRef<RetainedWaveform>>(
    result: &AnalysisResult<W>,
    curve: &RetainedWaveform,
) -> bool {
    if result.analysis_type != AnalysisType::Disto {
        return false;
    }
    let held = |name: &str| {
        let wave = result.waveforms.iter().map(AsRef::as_ref).find(|wave| {
            wave.complex
                .as_ref()
                .is_some_and(|complex| complex.source_name == name)
        })?;
        let complex = wave.complex.as_ref()?;
        // Only a result held in memory is checked here; a stored one was
        // checked as its run ended.
        let (real, imag) = (complex.real.in_memory()?, complex.imag.in_memory()?);
        (wave.x.in_memory()? == curve.x.in_memory()? && real.len() == imag.len()).then(|| {
            real.iter()
                .zip(imag)
                .map(|(&real, &imag)| Complex64::new(real, imag))
                .collect::<Vec<_>>()
        })
    };
    let solved =
        |name: &str| held(name).filter(|samples| samples.iter().all(|sample| sample.is_finite()));
    let expected = || {
        if let Some(quantity) = curve.name.strip_suffix(" THD") {
            let second = held(&format!("{quantity} 2f1/F1"))?;
            let third = held(&format!("{quantity} 3f1/F1"))?;
            return Some(
                second
                    .into_iter()
                    .zip(third)
                    .map(|(second, third)| total_harmonic_distortion(second, third).is_nan())
                    .collect::<Vec<_>>(),
            );
        }
        // The ratio's magnitude, `|V(out) 2f1/F1|`, or its phase.
        let ratio = match &curve.complex {
            Some(complex) => complex.source_name.as_str(),
            None => curve.name.strip_prefix("phase(")?.strip_suffix(')')?,
        };
        let product = ratio.strip_suffix("/F1")?;
        let (quantity, _) = product.rsplit_once(' ')?;
        let fundamental = solved(&format!("{quantity} F1"))?;
        Some(
            solved(product)?
                .into_iter()
                .zip(fundamental)
                .map(|(product, fundamental)| product_ratio(product, fundamental).is_nan())
                .collect(),
        )
    };
    let (Some(samples), Some(expected)) = (curve.y.in_memory(), expected()) else {
        return false;
    };
    samples.len() == expected.len()
        && samples
            .iter()
            .zip(expected)
            .all(|(sample, gap)| !sample.is_nan() || gap)
}
