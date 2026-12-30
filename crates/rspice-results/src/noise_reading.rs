//! What the densities a noise analysis kept read over a band of its sweep,
//! and at one frequency of it.

use std::collections::HashMap;

use crate::noise::NoiseContributorRow;
use crate::noise_spectrum::{RetainedNoiseReference, retained_noise_reference};
use crate::phase_noise::{density_at, integrate_density};
use crate::waveform::{HeldColumn, RetainedWaveform, SharedWaveformValues};

/// The output noise and the noise referred to the input: powers over a band,
/// or densities at a frequency. `None` where the run kept no such density, or
/// it is not one there.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct NoiseFigures {
    pub output: Option<f64>,
    pub input: Option<f64>,
}

/// One source's share of the output noise.
#[derive(Debug, Clone, PartialEq)]
pub struct NoiseSourceReading {
    pub device: String,
    pub mechanism: String,
    /// Its power over the band, or its density at the frequency. `None` when
    /// its density was not kept or is not one there.
    pub figure: Option<f64>,
    /// Percent of the output noise; `None` without either figure.
    pub share_pct: Option<f64>,
}

/// A noise analysis read where the reader asked.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NoiseReading {
    /// Over the band, when one was asked for.
    pub band: Option<NoiseFigures>,
    /// At the frequency, when one was asked for.
    pub spot: Option<NoiseFigures>,
    /// The sources the run ranked, the greatest first: at the frequency when
    /// one was asked for, else over the band.
    pub sources: Vec<NoiseSourceReading>,
}

/// Read the densities in `waveforms` over `band` and at `spot`, and rank the
/// sources `ranked` by them. `read` hands over a column's samples; its error
/// ends the reading.
///
/// # Errors
/// What `read` gives.
pub fn read_noise<W: AsRef<RetainedWaveform>, E>(
    waveforms: &[W],
    ranked: &[NoiseContributorRow],
    band: Option<(f64, f64)>,
    spot: Option<f64>,
    mut read: impl FnMut(&SharedWaveformValues) -> Result<HeldColumn, E>,
) -> Result<NoiseReading, E> {
    // A run's densities share one frequency axis, which is read once.
    let mut axis: Option<(SharedWaveformValues, HeldColumn)> = None;
    let mut over = |waveform: &RetainedWaveform| -> Result<(Option<f64>, Option<f64>), E> {
        if axis.as_ref().is_none_or(|(held, _)| *held != waveform.x) {
            axis = Some((waveform.x.clone(), read(&waveform.x)?));
        }
        let density = read(&waveform.y)?;
        let frequency = &axis.as_ref().expect("the axis was read above").1;
        Ok((
            band.and_then(|band| integrate_density(frequency, &density, band)),
            spot.and_then(|spot| density_at(frequency, &density, spot)),
        ))
    };
    let mut total = |wanted| {
        waveforms
            .iter()
            .map(AsRef::as_ref)
            .find(|waveform| retained_noise_reference(&waveform.name) == Some(wanted))
            .map_or(Ok((None, None)), &mut over)
    };
    let output = total(RetainedNoiseReference::Output)?;
    let input = total(RetainedNoiseReference::Input)?;
    let named: HashMap<&str, &RetainedWaveform> = waveforms
        .iter()
        .map(|waveform| (waveform.as_ref().name.as_str(), waveform.as_ref()))
        .collect();
    let whole = if spot.is_some() { output.1 } else { output.0 };
    let mut sources = Vec::with_capacity(ranked.len());
    for source in ranked {
        let density = density_names(&source.device, &source.mechanism)
            .iter()
            .find_map(|name| named.get(name.as_str()));
        let (power, level) = density.map_or(Ok((None, None)), |density| over(density))?;
        let figure = if spot.is_some() { level } else { power };
        sources.push(NoiseSourceReading {
            device: source.device.clone(),
            mechanism: source.mechanism.clone(),
            figure,
            share_pct: figure
                .zip(whole)
                .filter(|(_, whole)| *whole > 0.0)
                .map(|(figure, whole)| 100.0 * figure / whole),
        });
    }
    sources.sort_by(|left, right| {
        let figure = |source: &NoiseSourceReading| source.figure.unwrap_or(f64::NEG_INFINITY);
        figure(right)
            .total_cmp(&figure(left))
            .then_with(|| left.device.cmp(&right.device))
            .then_with(|| left.mechanism.cmp(&right.mechanism))
    });
    let figures = |output, input| NoiseFigures { output, input };
    Ok(NoiseReading {
        band: band.map(|_| figures(output.0, input.0)),
        spot: spot.map(|_| figures(output.1, input.1)),
        sources,
    })
}

/// The names a source's density is kept under: a noise analysis parts device
/// and mechanism by a dot, a periodic one by a space, and a source without a
/// mechanism of its own goes by its device.
fn density_names(device: &str, mechanism: &str) -> [String; 3] {
    [
        format!("noise({device} \u{b7} {mechanism})"),
        format!("noise({device} {mechanism})"),
        format!("noise({device})"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A flicker source rules the low end and a resistor the high end: each
    /// leads where it is read, and its share is of the noise there.
    #[test]
    fn a_band_and_a_frequency_rank_the_sources_that_rule_there() {
        let frequency = vec![1.0, 10.0, 100.0, 1.0e3, 1.0e4, 1.0e5];
        let flicker: Vec<f64> = frequency.iter().map(|f| 1.0e-14 / f).collect();
        let thermal = vec![1.0e-16; frequency.len()];
        let total = flicker.iter().zip(&thermal).map(|(a, b)| a + b).collect();
        let density = |name: &str, values: Vec<f64>| {
            RetainedWaveform::new(name.to_owned(), frequency.clone(), values)
        };
        let waveforms = [
            density("onoise", total),
            density("noise(M1 \u{b7} flicker)", flicker),
            density("noise(R1 \u{b7} thermal)", thermal),
        ];
        let row = |device: &str, mechanism: &str| NoiseContributorRow {
            device: device.to_owned(),
            mechanism: mechanism.to_owned(),
            power: 0.0,
            share_pct: 0.0,
        };
        let ranked = [
            row("R1", "thermal"),
            row("M1", "flicker"),
            row("Q1", "shot"),
        ];
        let read = |band, spot| {
            read_noise(&waveforms, &ranked, band, spot, |column| {
                column.fetch_whole_waiting()
            })
            .expect("the densities are in memory")
        };
        let leads = |reading: &NoiseReading| reading.sources[0].device.clone();

        let low = read(Some((1.0, 100.0)), None);
        assert_eq!(leads(&low), "M1");
        // A 1/f density over two decades: 1e-14 ln(100).
        let expected = 1.0e-14 * 100.0f64.ln();
        assert!((low.sources[0].figure.unwrap() / expected - 1.0).abs() < 1.0e-12);
        assert_eq!(low.spot, None);
        assert_eq!(low.sources[2].figure, None, "Q1's density was not kept");

        let high = read(Some((1.0e3, 1.0e5)), None);
        assert_eq!(leads(&high), "R1");
        assert!((high.sources[0].figure.unwrap() / 9.9e-12 - 1.0).abs() < 1.0e-12);

        // Both at once: the band's totals, and the sources at the frequency.
        let both = read(Some((1.0e3, 1.0e5)), Some(10.0));
        assert_eq!(both.band, high.band);
        assert_eq!(leads(&both), "M1");
        let output = both.spot.and_then(|spot| spot.output).unwrap();
        assert!((output / 1.1e-15 - 1.0).abs() < 1.0e-12, "{output}");
        let share = both.sources[0].share_pct.unwrap();
        assert!((share - 1000.0 / 11.0).abs() < 1.0e-9, "{share}");
    }
}
