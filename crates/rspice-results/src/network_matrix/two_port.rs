//! A two-port's scattering and noise parameters, read from a retained
//! S-parameter analysis: what [`crate::two_port`] takes its figures and
//! circles from.

use num_complex::Complex64;

use crate::analysis_result::AnalysisResult;
use crate::analysis_type::AnalysisType;
pub use crate::two_port::{
    MaximumGain, SmithCircle, StabilityCircle, TwoPortNoiseParameters, TwoPortScattering,
};
use crate::waveform::{Fetched, HeldColumn, RetainedWaveform, WaveformValues};

/// A two-port S-parameter sweep resolved from one retained analysis.
#[derive(Debug, Clone, PartialEq)]
pub struct TwoPortSweep {
    pub frequencies: Vec<f64>,
    pub scattering: Vec<TwoPortScattering>,
    /// Port 1 and port 2 reference impedances, ohms.
    pub reference_impedances_ohm: [f64; 2],
    /// Retained two-port noise parameters on the same grid, when the run
    /// requested port noise.
    pub noise: Option<Vec<TwoPortNoiseParameters>>,
}

impl TwoPortSweep {
    /// Resolve the physical two-port of a successful S-parameter analysis.
    ///
    /// `Ready(None)` unless the run declared exactly two ports, retained all four
    /// single-ended coefficients on one finite, strictly increasing grid, and
    /// carries no sideband terms. Noise parameters are attached only when
    /// `Rn`, `Fmin` and the complex `Sopt` were retained on that same grid.
    ///
    /// The network is solved at every frequency of the sweep at once, so a stored sweep is asked
    /// of the reader service whole: on the thread that draws the window `Pending` while it is
    /// read; `Refused` when it cannot be (a sweep larger than the loaded-results budget).
    pub fn resolve<W: AsRef<RetainedWaveform>>(
        analysis: &AnalysisResult<W>,
    ) -> Fetched<Option<Self>> {
        match Self::read(analysis) {
            Ok(sweep) => Fetched::Ready(sweep),
            Err(Unread::Pending) => Fetched::Pending,
            Err(Unread::Refused(reason)) => Fetched::Refused(reason),
        }
    }

    fn read<W: AsRef<RetainedWaveform>>(
        analysis: &AnalysisResult<W>,
    ) -> Result<Option<Self>, Unread> {
        if analysis.analysis_type != AnalysisType::SParameter {
            return Ok(None);
        }
        let Some(layout) = super::resolve(analysis) else {
            return Ok(None);
        };
        let &[port1, port2] = layout.references() else {
            return Ok(None);
        };
        let Some(block) = layout
            .blocks()
            .iter()
            .find(|block| !block.is_mixed() && block.key.sidebands.is_none())
        else {
            return Ok(None);
        };
        let Some(cells) = block
            .cells()
            .iter()
            .map(|index| analysis.waveforms.get(*index).map(AsRef::as_ref))
            .collect::<Option<Vec<_>>>()
        else {
            return Ok(None);
        };
        let Some(axis) = cells.first().map(|cell| &cell.x) else {
            return Ok(None);
        };
        let grid = held(axis)?;
        if grid.is_empty()
            || grid.iter().any(|frequency| !frequency.is_finite())
            || !grid.windows(2).all(|pair| pair[0] < pair[1])
        {
            return Ok(None);
        }
        let mut columns = Vec::with_capacity(4);
        for waveform in &cells {
            let Some(complex) = waveform.complex.as_ref() else {
                return Ok(None);
            };
            if complex.real.len() != grid.len()
                || complex.imag.len() != grid.len()
                || !on_grid(&waveform.x, axis, &grid)?
            {
                return Ok(None);
            }
            columns.push((held(&complex.real)?, held(&complex.imag)?));
        }
        let scattering = (0..grid.len())
            .map(|index| {
                let at =
                    |cell: usize| Complex64::new(columns[cell].0[index], columns[cell].1[index]);
                TwoPortScattering {
                    s11: at(0),
                    s12: at(1),
                    s21: at(2),
                    s22: at(3),
                }
            })
            .collect::<Vec<_>>();
        if scattering.iter().any(|point| {
            [point.s11, point.s12, point.s21, point.s22]
                .iter()
                .any(|value| !value.re.is_finite() || !value.im.is_finite())
        }) {
            return Ok(None);
        }
        let noise = retained_noise(analysis, axis, &grid, port1)?;
        Ok(Some(Self {
            frequencies: grid.to_vec(),
            scattering,
            reference_impedances_ohm: [port1, port2],
            noise,
        }))
    }

    /// The retained sample nearest `frequency`.
    pub fn nearest_index(&self, frequency: f64) -> Option<usize> {
        (0..self.frequencies.len()).min_by(|left, right| {
            (self.frequencies[*left] - frequency)
                .abs()
                .total_cmp(&(self.frequencies[*right] - frequency).abs())
        })
    }
}

/// Why a column the two-port needs is not to hand yet.
enum Unread {
    /// The reader service is reading it.
    Pending,
    /// It cannot be read.
    Refused(String),
}

/// Every sample of `values`, as the reader service holds them.
fn held(values: &WaveformValues) -> Result<HeldColumn, Unread> {
    match values.fetch_whole_or_wait() {
        Fetched::Ready(samples) => Ok(samples),
        Fetched::Pending => Err(Unread::Pending),
        Fetched::Refused(reason) => Err(Unread::Refused(reason)),
    }
}

/// Whether `x` is the scattering grid, `axis` held as `grid`: the same column without a read,
/// else the same samples.
fn on_grid(x: &WaveformValues, axis: &WaveformValues, grid: &[f64]) -> Result<bool, Unread> {
    if WaveformValues::ptr_eq(x, axis) {
        return Ok(true);
    }
    if x.len() != grid.len() {
        return Ok(false);
    }
    Ok(held(x)?[..] == *grid)
}

/// `Rn`, `Fmin` and `Sopt` as the S-parameter runner retains them, on the
/// scattering grid. A complex column is found by the quantity it holds, so
/// `Sopt` is the column the converter names `|Sopt|`.
fn retained_noise<W: AsRef<RetainedWaveform>>(
    analysis: &AnalysisResult<W>,
    axis: &WaveformValues,
    grid: &[f64],
    reference_impedance_ohm: f64,
) -> Result<Option<Vec<TwoPortNoiseParameters>>, Unread> {
    let named = |name: &str| -> Result<Option<&RetainedWaveform>, Unread> {
        for waveform in analysis.waveforms.iter().map(AsRef::as_ref) {
            if super::coefficient_name(waveform) == name && on_grid(&waveform.x, axis, grid)? {
                return Ok(Some(waveform));
            }
        }
        Ok(None)
    };
    let (Some(resistance), Some(minimum), Some(optimum)) =
        (named("Rn")?, named("Fmin")?, named("Sopt")?)
    else {
        return Ok(None);
    };
    let Some(optimum) = optimum.complex.as_ref() else {
        return Ok(None);
    };
    if resistance.y.len() != grid.len()
        || minimum.y.len() != grid.len()
        || optimum.real.len() != grid.len()
        || optimum.imag.len() != grid.len()
    {
        return Ok(None);
    }
    let (resistance, minimum) = (held(&resistance.y)?, held(&minimum.y)?);
    let (optimum_real, optimum_imag) = (held(&optimum.real)?, held(&optimum.imag)?);
    let parameters = (0..grid.len())
        .map(|index| TwoPortNoiseParameters {
            minimum_noise_factor: minimum[index],
            noise_resistance_ohm: resistance[index],
            optimum_source_reflection: Complex64::new(optimum_real[index], optimum_imag[index]),
            reference_impedance_ohm,
        })
        .collect::<Vec<_>>();
    Ok(parameters
        .iter()
        .all(|point| {
            point.minimum_noise_factor.is_finite()
                && point.minimum_noise_factor >= 1.0
                && point.noise_resistance_ohm.is_finite()
                && point.noise_resistance_ohm >= 0.0
                && point.optimum_source_reflection.norm() < 1.0
        })
        .then_some(parameters))
}

#[cfg(test)]
mod tests;
