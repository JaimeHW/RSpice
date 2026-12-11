//! FFT/IFFT Wrappers for Harmonic Balance
//!
//! Provides efficient FFT operations using rustfft for converting between
//! time-domain waveforms and frequency-domain spectral coefficients.

use num_complex::Complex64;
use rustfft::{Fft, FftDirection, FftPlanner};
use std::sync::Arc;

use super::HbError;
use super::config::HbConfigError;
use crate::Value;

/// FFT/IFFT processor for Harmonic Balance
///
/// Encapsulates rustfft planner and provides convenient methods for
/// converting between time and frequency domains with proper normalization.
pub struct HbFft {
    /// FFT/collocation-grid size
    fft_size: usize,

    /// Number of harmonics (not including DC)
    num_harmonics: usize,

    /// Forward FFT (time to frequency)
    fft: Arc<dyn Fft<f64>>,

    /// Inverse FFT (frequency to time)
    ifft: Arc<dyn Fft<f64>>,

    /// Scratch buffer for FFT operations
    scratch: Vec<Complex64>,
}

impl std::fmt::Debug for HbFft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HbFft")
            .field("fft_size", &self.fft_size)
            .field("num_harmonics", &self.num_harmonics)
            .finish_non_exhaustive()
    }
}

/// Reserve room for `values` grid samples in `buffer`, refusing a grid the
/// allocator cannot back as a typed failure.
fn reserve_grid_values(buffer: &mut Vec<Complex64>, values: usize) -> Result<(), HbError> {
    let additional = values.saturating_sub(buffer.len());
    buffer
        .try_reserve_exact(additional)
        .map_err(|source| HbError::Allocation {
            object: "harmonic-balance collocation grid",
            bytes: values.saturating_mul(std::mem::size_of::<Complex64>()),
            source,
        })
}

impl HbFft {
    /// Create an FFT processor after checked grid arithmetic.
    ///
    /// # Arguments
    /// * `num_harmonics` - Number of harmonics (not including DC)
    /// * `oversample` - Oversampling factor (typically 2 or 4), at least two;
    ///   below that the top harmonics collide with the conjugate half of the
    ///   spectrum.
    pub fn try_new(num_harmonics: usize, oversample: usize) -> Result<Self, HbError> {
        if oversample < 2 {
            return Err(HbConfigError::new("oversample_factor", "must be at least two").into());
        }
        let min_size = num_harmonics
            .checked_add(1)
            .and_then(|components| components.checked_mul(oversample))
            .ok_or_else(|| {
                HbConfigError::new(
                    "oversample_factor",
                    "overflows the addressable collocation grid",
                )
            })?;
        let fft_size = min_size.checked_next_power_of_two().ok_or_else(|| {
            HbConfigError::new(
                "oversample_factor",
                "requires a collocation grid too large for this platform",
            )
        })?;

        Self::try_with_size(num_harmonics, fft_size)
    }

    /// Create a processor with an exact, checked collocation-grid size.
    ///
    /// The grid's size is the configuration's; nothing caps it. Its working
    /// buffer is reserved before the transform is planned, so a grid this
    /// machine cannot hold is a typed [`HbError::Allocation`] rather than an
    /// abort inside the planner.
    pub fn try_with_size(num_harmonics: usize, fft_size: usize) -> Result<Self, HbError> {
        if num_harmonics == 0 {
            return Err(HbConfigError::new("num_harmonics", "must be at least one").into());
        }
        let minimum_size = num_harmonics
            .checked_mul(2)
            .and_then(|value| value.checked_add(1))
            .ok_or_else(|| {
                HbConfigError::new(
                    "num_harmonics",
                    "overflows the addressable collocation grid",
                )
            })?;
        if fft_size < minimum_size {
            return Err(HbConfigError::new(
                "collocation_points",
                format!("collocation grid must contain at least {minimum_size} points"),
            )
            .into());
        }
        // Hold one grid of samples while the planner builds its tables, which
        // are the same order of size; every transform works in such a grid.
        let mut grid = Vec::new();
        reserve_grid_values(&mut grid, fft_size)?;
        let (fft, ifft) = Self::plan(fft_size);
        drop(grid);
        let scratch_len = fft
            .get_inplace_scratch_len()
            .max(ifft.get_inplace_scratch_len());
        let mut scratch = Vec::new();
        reserve_grid_values(&mut scratch, scratch_len)?;
        scratch.resize(scratch_len, Complex64::new(0.0, 0.0));
        Ok(Self {
            fft_size,
            num_harmonics,
            fft,
            ifft,
            scratch,
        })
    }

    fn plan(fft_size: usize) -> (Arc<dyn Fft<f64>>, Arc<dyn Fft<f64>>) {
        let mut planner = FftPlanner::new();
        (
            planner.plan_fft(fft_size, FftDirection::Forward),
            planner.plan_fft(fft_size, FftDirection::Inverse),
        )
    }

    pub(crate) fn minimal() -> Self {
        let (fft, ifft) = Self::plan(4);
        let scratch_len = fft
            .get_inplace_scratch_len()
            .max(ifft.get_inplace_scratch_len());
        Self {
            fft_size: 4,
            num_harmonics: 1,
            fft,
            ifft,
            scratch: vec![Complex64::new(0.0, 0.0); scratch_len],
        }
    }

    #[inline]
    fn positive_harmonic_limit(&self) -> usize {
        (self.fft_size - 1) / 2
    }

    /// Get FFT size
    pub fn size(&self) -> usize {
        self.fft_size
    }

    /// Get number of harmonics
    pub fn num_harmonics(&self) -> usize {
        self.num_harmonics
    }

    /// Convert spectral coefficients to time-domain waveform
    ///
    /// # Arguments
    /// * `spectrum` - Complex spectral coefficients [DC, H1, H2, ..., Hn]
    ///
    /// # Returns
    /// Time-domain waveform samples
    pub fn to_time_domain(&mut self, spectrum: &[Complex64]) -> Vec<Value> {
        let n = self.fft_size;

        // Build full spectrum with negative frequencies (conjugate symmetry for real signal)
        let mut full_spectrum = vec![Complex64::new(0.0, 0.0); n];

        // DC component
        if !spectrum.is_empty() {
            full_spectrum[0] = spectrum[0];
        }

        // Positive frequencies
        let positive_limit = self.positive_harmonic_limit();
        for (k, &coeff) in spectrum.iter().enumerate().skip(1).take(positive_limit) {
            full_spectrum[k] = coeff;
        }

        // Negative frequencies (conjugate symmetry for real output)
        for k in 1..=positive_limit {
            if k < spectrum.len() {
                full_spectrum[n - k] = spectrum[k].conj();
            }
        }

        // Perform IFFT
        self.ifft
            .process_with_scratch(&mut full_spectrum, &mut self.scratch);

        // Extract real part and normalize
        full_spectrum.iter().map(|c| c.re).collect()
    }

    /// Convert time-domain waveform to spectral coefficients, keeping
    /// `count + 1` entries (DC through harmonic `count`, capped at the
    /// alias-free half of the grid).
    ///
    /// The Newton Jacobian's conjugate (Hankel) coupling needs conductance
    /// harmonics up to 2H, beyond the solution representation's H.
    pub fn to_frequency_domain_n(&mut self, waveform: &[Value], count: usize) -> Vec<Complex64> {
        let n = self.fft_size;
        let mut buffer: Vec<Complex64> = waveform
            .iter()
            .take(n)
            .map(|&x| Complex64::new(x, 0.0))
            .collect();
        buffer.resize(n, Complex64::new(0.0, 0.0));
        self.fft
            .process_with_scratch(&mut buffer, &mut self.scratch);

        let norm = 1.0 / n as f64;
        let max_kept = self.positive_harmonic_limit();
        (0..=count.min(max_kept))
            .map(|k| {
                let mut coefficient = buffer[k] * norm;
                // Real samples have an exactly real DC sum. General-length
                // complex FFTs can leave an imaginary roundoff term, which
                // must not become a nonphysical HB DC equation. Preserve a
                // non-finite term so callers can still reject FFT overflow.
                if k == 0 && coefficient.im.is_finite() {
                    coefficient.im = 0.0;
                }
                coefficient
            })
            .collect()
    }

    /// Convert time-domain waveform to spectral coefficients
    ///
    /// # Arguments
    /// * `waveform` - Time-domain samples
    ///
    /// # Returns
    /// Complex spectral coefficients [DC, H1, H2, ..., Hn]
    pub fn to_frequency_domain(&mut self, waveform: &[Value]) -> Vec<Complex64> {
        let n = self.fft_size;

        // Prepare complex buffer
        let mut buffer: Vec<Complex64> = waveform
            .iter()
            .take(n)
            .map(|&x| Complex64::new(x, 0.0))
            .collect();

        // Zero-pad if necessary
        buffer.resize(n, Complex64::new(0.0, 0.0));

        // Perform FFT
        self.fft
            .process_with_scratch(&mut buffer, &mut self.scratch);

        // Extract harmonics and normalize
        let norm = 1.0 / n as f64;
        let mut spectrum = Vec::with_capacity(self.num_harmonics + 1);

        for (k, &entry) in buffer.iter().enumerate().take(self.num_harmonics + 1) {
            if k < n {
                let mut coefficient = entry * norm;
                // As in `to_frequency_domain_n`: the DC sum of real samples is
                // real, and the round-off a general-length FFT leaves in its
                // imaginary part (a 2001-point grid leaves about 1e-16) must
                // not reach the HB DC equations. A non-finite term is kept
                // so callers still see an FFT overflow.
                if k == 0 && coefficient.im.is_finite() {
                    coefficient.im = 0.0;
                }
                spectrum.push(coefficient);
            } else {
                spectrum.push(Complex64::new(0.0, 0.0));
            }
        }

        spectrum
    }

    /// Complete real interpolant for a sampled noise amplitude. An even
    /// grid's Nyquist coefficient is split equally between +/-N/2, retaining
    /// a real cosine without wrapping a stationary noise input into the basis.
    pub(crate) fn complete_noise_spectrum(&mut self, waveform: &[Value]) -> Vec<Complex64> {
        let n = self.fft_size;
        debug_assert_eq!(waveform.len(), n);
        let mut buffer: Vec<_> = waveform.iter().map(|&v| Complex64::new(v, 0.0)).collect();
        self.fft
            .process_with_scratch(&mut buffer, &mut self.scratch);
        buffer.truncate(n / 2 + 1);
        for (k, value) in buffer.iter_mut().enumerate() {
            *value /= n as Value;
            if k == 0 || (n.is_multiple_of(2) && k == n / 2) {
                value.im = 0.0;
            }
            if n.is_multiple_of(2) && k == n / 2 {
                *value *= 0.5;
            }
        }
        buffer
    }

    /// Generate time points for the FFT grid
    pub fn time_points(&self, period: Value) -> Vec<Value> {
        let n = self.fft_size;
        (0..n).map(|i| (i as f64) * period / (n as f64)).collect()
    }
}

impl Clone for HbFft {
    /// Plans are immutable and shared; only the scratch buffer is per copy.
    fn clone(&self) -> Self {
        Self {
            fft_size: self.fft_size,
            num_harmonics: self.num_harmonics,
            fft: Arc::clone(&self.fft),
            ifft: Arc::clone(&self.ifft),
            scratch: self.scratch.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn odd_minimal_grid_round_trips_the_highest_harmonic() {
        let mut fft = HbFft::try_with_size(5, 11).expect("fixture grid is valid");
        let mut spectrum = vec![Complex64::new(0.0, 0.0); 6];
        spectrum[0] = Complex64::new(0.75, 0.0);
        spectrum[5] = Complex64::new(-0.2, 0.35);

        let waveform = fft.to_time_domain(&spectrum);
        let round_trip = fft.to_frequency_domain(&waveform);
        assert_eq!(waveform.len(), 11);
        for (expected, actual) in spectrum.iter().zip(&round_trip) {
            assert!(
                (*expected - *actual).norm() < 1.0e-12,
                "expected {expected:?}, got {actual:?}"
            );
        }
    }

    /// The transient-assisted start transforms each sampled waveform with
    /// `to_frequency_domain`; on the 2001-point grid of `HARMS=1000` the
    /// FFT's DC term carried imaginary round-off, which HB then refused as a
    /// nonphysical DC equation.
    #[test]
    fn the_dc_term_of_real_samples_is_exactly_real_on_a_general_length_grid() {
        let mut fft = HbFft::try_with_size(1000, 2001).expect("fixture grid is valid");
        let waveform = (0..2001)
            .map(|sample| {
                let phase = std::f64::consts::TAU * sample as Value / 2001.0;
                // A switching node: a flat top, a ringing edge and a ramp.
                let edge = if sample < 900 { 11.97 } else { -0.43 };
                edge + 0.31 * (7.0 * phase).sin() + 1.0e-3 * sample as Value
            })
            .collect::<Vec<_>>();
        let spectrum = fft.to_frequency_domain(&waveform);
        assert_eq!(spectrum.len(), 1001);
        assert_eq!(spectrum[0].im, 0.0, "DC term {:?}", spectrum[0]);
        let mean = waveform.iter().sum::<Value>() / 2001.0;
        assert!((spectrum[0].re - mean).abs() < 1.0e-12);
        assert_eq!(spectrum, fft.to_frequency_domain_n(&waveform, 1000));
    }
}
