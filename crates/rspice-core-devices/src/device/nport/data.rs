//! An N-port's network data: its file's scattering matrices, read between
//! and beyond the file's points as Spectre reads them.
//!
//! - **Between points**, magnitude and unwrapped phase are interpolated,
//!   linearly in frequency or by a natural cubic spline.
//! - **At DC**, a 0 Hz point in the file is used as given (its real part).
//!   Otherwise `dcextrap=constant` holds the lowest point's values below it
//!   and takes their real part at DC; `dcextrap=unwrap` carries the phase
//!   down its slope to the nearest multiple of π at DC, so the value turns
//!   continuously to a real one.
//! - **Above the band**, `hfextrap=constant` holds the highest point's
//!   values and `hfextrap=linear` carries magnitude and phase on along the
//!   last two points.
//!
//! Every entry is referred to its own port's reference resistance, as the
//! file gives them; the element's equations use the same references.

use num_complex::Complex64;
use rspice_core_base::numerics::vector_fitting::{clip_singular_values, largest_singular_value};

/// How values between the file's points are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interpolation {
    Linear,
    Spline,
}

/// How values below the file's lowest point are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DcExtrapolation {
    Constant,
    Unwrap,
}

/// How values above the file's highest point are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HfExtrapolation {
    Constant,
    Linear,
}

/// Where the file's data are not passive.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DataPassivity {
    /// How many of the file's points exceed the bound.
    pub points: usize,
    /// The largest singular value found, and where.
    pub worst: f64,
    pub worst_frequency_hz: f64,
}

/// The scattering data of an N-port, ready to be read at any frequency.
#[derive(Debug, Clone, PartialEq)]
pub struct NetworkData {
    ports: usize,
    /// The file's frequencies, ascending; the first is 0 Hz when the file
    /// gives DC.
    frequencies_hz: Vec<f64>,
    matrices: Vec<Vec<Complex64>>,
    unit_waves: Vec<u64>,
    /// Each entry's magnitude and unwrapped phase at every point, entries by
    /// rows. With `dcextrap=unwrap` and no 0 Hz point, a DC point is
    /// prepended to these (and to `knots`).
    magnitude: Vec<Vec<f64>>,
    phase: Vec<Vec<f64>>,
    knots: Vec<f64>,
    /// Each entry's spline second derivatives at the knots, for magnitude
    /// and phase, when `interp=spline`.
    spline: Option<(EntryTables, EntryTables)>,
    hf: HfExtrapolation,
    reference_ohms: Vec<f64>,
    dc: Vec<f64>,
    /// The largest imaginary part the file gives at 0 Hz.
    dc_imaginary: f64,
    /// Bound the evaluated power-wave matrix as well as the file samples.
    enforce: bool,
}

impl NetworkData {
    /// The data of a file with `ports` ports: ascending `frequencies_hz`,
    /// one scattering matrix (by rows) per frequency, referred to
    /// `reference_ohms`.
    pub fn new(
        ports: usize,
        frequencies_hz: Vec<f64>,
        matrices: Vec<Vec<Complex64>>,
        reference_ohms: Vec<f64>,
        interpolation: Interpolation,
        dc_rule: DcExtrapolation,
        hf: HfExtrapolation,
    ) -> Result<Self, String> {
        let entries = ports
            .checked_mul(ports)
            .ok_or("its matrix dimensions overflow")?;
        if ports == 0 || frequencies_hz.is_empty() {
            return Err("it holds no data".into());
        }
        if matrices.len() != frequencies_hz.len()
            || matrices.iter().any(|matrix| matrix.len() != entries)
            || reference_ohms.len() != ports
        {
            return Err("its matrices do not match its ports".into());
        }
        if matrices.iter().flatten().any(|s| !s.norm().is_finite()) {
            return Err("its scattering data must be finite".into());
        }
        if frequencies_hz.iter().any(|f| !f.is_finite())
            || frequencies_hz.windows(2).any(|pair| pair[1] <= pair[0])
            || frequencies_hz[0] < 0.0
        {
            return Err("its frequencies do not ascend".into());
        }
        if reference_ohms.iter().any(|r| !(r.is_finite() && *r > 0.0)) {
            return Err("a port's reference resistance is not a positive number".into());
        }
        let mut data = Self {
            ports,
            frequencies_hz,
            matrices,
            unit_waves: Vec::new(),
            magnitude: Vec::new(),
            phase: Vec::new(),
            knots: Vec::new(),
            spline: None,
            hf,
            reference_ohms,
            dc: Vec::new(),
            dc_imaginary: 0.0,
            enforce: false,
        };
        data.prepare(interpolation, dc_rule);
        Ok(data)
    }

    /// Rebuild the polar tables, the DC values and the splines from the
    /// file's matrices.
    fn prepare(&mut self, interpolation: Interpolation, dc_rule: DcExtrapolation) {
        let entries = self.ports * self.ports;
        let has_dc = self.frequencies_hz[0] == 0.0;
        let unwrap_to_dc = !has_dc && dc_rule == DcExtrapolation::Unwrap;
        self.knots = self.frequencies_hz.clone();
        if unwrap_to_dc {
            self.knots.insert(0, 0.0);
        }
        self.magnitude = Vec::with_capacity(entries);
        self.phase = Vec::with_capacity(entries);
        self.dc = Vec::with_capacity(entries);
        self.dc_imaginary = 0.0;
        for entry in 0..entries {
            let mut magnitude: Vec<f64> = self.matrices.iter().map(|m| m[entry].norm()).collect();
            let mut phase: Vec<f64> = Vec::with_capacity(magnitude.len() + 1);
            for matrix in &self.matrices {
                let raw = matrix[entry].arg();
                let value = match phase.last() {
                    Some(&previous) => {
                        let step = raw - previous;
                        previous + step
                            - (step / std::f64::consts::TAU).round() * std::f64::consts::TAU
                    }
                    None => raw,
                };
                phase.push(value);
            }
            let first = self.matrices[0][entry];
            let dc = if has_dc {
                self.dc_imaginary = self.dc_imaginary.max(first.im.abs());
                first.re
            } else if unwrap_to_dc {
                let slope = if phase.len() > 1 {
                    (phase[1] - phase[0]) / (self.frequencies_hz[1] - self.frequencies_hz[0])
                } else {
                    0.0
                };
                let at_zero = phase[0] - slope * self.frequencies_hz[0];
                let turns = (at_zero / std::f64::consts::PI).round();
                let dc_phase = turns * std::f64::consts::PI;
                phase.insert(0, dc_phase);
                magnitude.insert(0, magnitude[0]);
                magnitude[0] * dc_phase.cos()
            } else {
                first.re
            };
            self.dc.push(dc);
            self.magnitude.push(magnitude);
            self.phase.push(phase);
        }
        self.spline = (interpolation == Interpolation::Spline && self.knots.len() > 2).then(|| {
            (
                self.magnitude
                    .iter()
                    .map(|values| natural_spline(&self.knots, values))
                    .collect(),
                self.phase
                    .iter()
                    .map(|values| natural_spline(&self.knots, values))
                    .collect(),
            )
        });
    }

    pub fn ports(&self) -> usize {
        self.ports
    }

    /// Remember exact unit magnitudes from direct polar S data. Indices
    /// are in frequency order, then row, then column.
    pub fn set_unit_s_entries(
        &mut self,
        entries: impl IntoIterator<Item = usize>,
    ) -> Result<(), &'static str> {
        let width = self.ports * self.ports;
        let mut mask = Vec::new();
        for entry in entries {
            let sample = self
                .matrices
                .get(entry / width)
                .ok_or("unit S entry outside the data")?;
            if (sample[entry % width].norm_sqr() - 1.0).abs() > 8.0 * f64::EPSILON {
                return Err("unit S entry disagrees with the data");
            }
            if mask.is_empty() {
                mask.resize((width * self.frequencies_hz.len()).div_ceil(64), 0);
            }
            mask[entry / 64] |= 1 << (entry % 64);
        }
        self.unit_waves = mask;
        Ok(())
    }

    /// Interpolation, extrapolation and passivity projection can all change
    /// the power. Only the original, positive-frequency samples qualify.
    pub(super) fn unit_waves_at(&self, frequency_hz: f64) -> Option<impl Fn(usize) -> bool + '_> {
        if self.unit_waves.is_empty() || frequency_hz <= 0.0 || self.enforce {
            return None;
        }
        let sample = self
            .frequencies_hz
            .binary_search_by(|f| f.total_cmp(&frequency_hz))
            .ok()?;
        let start = sample * self.ports * self.ports;
        Some(move |entry: usize| {
            let index = start + entry;
            self.unit_waves[index / 64] & (1_u64 << (index % 64)) != 0
        })
    }

    pub fn reference_ohms(&self) -> &[f64] {
        &self.reference_ohms
    }

    /// The file's lowest and highest frequencies.
    pub fn band_hz(&self) -> (f64, f64) {
        (
            self.frequencies_hz[0],
            *self.frequencies_hz.last().unwrap_or(&0.0),
        )
    }

    /// The file's frequencies and matrices, as the fit reads them.
    pub fn points(&self) -> (&[f64], &[Vec<Complex64>]) {
        (&self.frequencies_hz, &self.matrices)
    }

    /// Whether the file gives a 0 Hz point.
    pub fn has_dc_point(&self) -> bool {
        self.frequencies_hz[0] == 0.0
    }

    /// The real scattering matrix at DC, by rows.
    pub fn dc(&self) -> &[f64] {
        &self.dc
    }

    /// The largest imaginary part the file gives at 0 Hz, which a real
    /// network does not have.
    pub fn dc_imaginary_part(&self) -> f64 {
        self.dc_imaginary
    }

    /// The scattering matrix at `frequency_hz`, by rows.
    pub fn at(&self, frequency_hz: f64) -> Vec<Complex64> {
        if frequency_hz <= 0.0 {
            return self.dc.iter().map(|&d| Complex64::new(d, 0.0)).collect();
        }
        let knots = &self.knots;
        let last = knots.len() - 1;
        // The interval and the exact-knot shortcut are shared by all N²
        // entries. The original matrices already obey any requested bound.
        let at = knots
            .partition_point(|&k| k <= frequency_hz)
            .saturating_sub(1);
        if knots[at] == frequency_hz {
            let offset = knots.len() - self.frequencies_hz.len();
            return self.matrices[at - offset].clone();
        }
        let matrix = (0..self.ports * self.ports)
            .map(|entry| {
                let (magnitude, phase) = if frequency_hz <= knots[0] {
                    (self.magnitude[entry][0], self.phase[entry][0])
                } else if frequency_hz >= knots[last] {
                    self.beyond_band(entry, frequency_hz)
                } else {
                    match &self.spline {
                        Some((mag2, phase2)) => (
                            spline_at(
                                knots,
                                &self.magnitude[entry],
                                &mag2[entry],
                                at,
                                frequency_hz,
                            )
                            .max(0.0),
                            spline_at(knots, &self.phase[entry], &phase2[entry], at, frequency_hz),
                        ),
                        None => {
                            let t = (frequency_hz - knots[at]) / (knots[at + 1] - knots[at]);
                            let lerp =
                                |values: &[f64]| values[at] + t * (values[at + 1] - values[at]);
                            (lerp(&self.magnitude[entry]), lerp(&self.phase[entry]))
                        }
                    }
                };
                Complex64::from_polar(magnitude, phase)
            })
            .collect();
        self.bound_evaluation(matrix)
    }

    pub(super) fn bound_evaluation(&self, matrix: Vec<Complex64>) -> Vec<Complex64> {
        if self.enforce {
            passive_matrix(matrix, self.ports)
        } else {
            matrix
        }
    }

    pub(super) fn enforces_passivity(&self) -> bool {
        self.enforce
    }

    /// One entry's magnitude and phase above the highest point.
    fn beyond_band(&self, entry: usize, frequency_hz: f64) -> (f64, f64) {
        let magnitude = &self.magnitude[entry];
        let phase = &self.phase[entry];
        let last = self.knots.len() - 1;
        if self.hf == HfExtrapolation::Constant || last == 0 {
            return (magnitude[last], phase[last]);
        }
        let span = self.knots[last] - self.knots[last - 1];
        let t = (frequency_hz - self.knots[last]) / span;
        (
            (magnitude[last] + t * (magnitude[last] - magnitude[last - 1])).max(0.0),
            phase[last] + t * (phase[last] - phase[last - 1]),
        )
    }

    /// Where the file's points exceed a singular value of `1 - pabstol`
    /// (Spectre's `pabstol`, negative to allow a little over 1); `None` when
    /// none does.
    pub fn passivity(&self, pabstol: f64) -> Option<DataPassivity> {
        let bound = 1.0 - pabstol;
        let mut found: Option<DataPassivity> = None;
        for (f, matrix) in self.frequencies_hz.iter().zip(&self.matrices) {
            let sigma = largest_singular_value(matrix, self.ports);
            if sigma <= bound {
                continue;
            }
            let entry = found.get_or_insert(DataPassivity {
                points: 0,
                worst: sigma,
                worst_frequency_hz: *f,
            });
            entry.points += 1;
            if sigma > entry.worst {
                entry.worst = sigma;
                entry.worst_frequency_hz = *f;
            }
        }
        found
    }

    /// The largest singular value of the data, at DC and at every point
    /// above it.
    pub fn largest_gain(&self) -> f64 {
        self.frequencies_hz
            .iter()
            .zip(&self.matrices)
            .filter(|(f, _)| **f > 0.0)
            .map(|(_, matrix)| largest_singular_value(matrix, self.ports))
            .fold(self.dc_gain(), f64::max)
    }

    fn dc_gain(&self) -> f64 {
        largest_singular_value(&self.at(0.0), self.ports)
    }

    /// Bring the DC matrix's singular values above 1 down to 1. The rational
    /// model of passive data holds the DC matrix so, and the operating point
    /// reads the same one.
    pub fn hold_dc_passive(&mut self) {
        if self.dc_gain() > 1.0 {
            // A real matrix's singular vectors share one phase, so the
            // clipped matrix is real.
            self.dc = clip_singular_values(&self.at(0.0), self.ports, 1.0)
                .into_iter()
                .map(|value| value.re)
                .collect();
        }
    }

    /// Enforce the power-wave singular-value bound after interpolation and
    /// extrapolation too. A passive file alone does not imply a passive spline.
    /// This frequency-domain policy does not certify a time-domain fit.
    pub fn enforce_passivity(&mut self, interpolation: Interpolation, dc_rule: DcExtrapolation) {
        self.enforce = true;
        for matrix in &mut self.matrices {
            *matrix = passive_matrix(std::mem::take(matrix), self.ports);
        }
        self.prepare(interpolation, dc_rule);
        self.hold_dc_passive();
    }
}

/// The Frobenius norm bounds the largest singular value, so weakly
/// coupled matrices can skip decomposition. One-port projection is radial.
fn passive_matrix(mut matrix: Vec<Complex64>, ports: usize) -> Vec<Complex64> {
    if ports == 1 {
        let magnitude = matrix[0].norm();
        if magnitude > 1.0 {
            matrix[0] /= magnitude;
        }
        return matrix;
    }
    if matrix.iter().map(Complex64::norm_sqr).sum::<f64>() <= 1.0 {
        return matrix;
    }
    clip_singular_values(&matrix, ports, 1.0)
}

/// One table per entry, entries by rows, each with a value per knot.
type EntryTables = Vec<Vec<f64>>;

/// The second derivatives of the natural cubic spline through `(x, y)`.
fn natural_spline(x: &[f64], y: &[f64]) -> Vec<f64> {
    let n = x.len();
    let mut second = vec![0.0; n];
    let mut u = vec![0.0; n];
    for i in 1..n - 1 {
        let sig = (x[i] - x[i - 1]) / (x[i + 1] - x[i - 1]);
        let p = sig * second[i - 1] + 2.0;
        second[i] = (sig - 1.0) / p;
        let slope = (y[i + 1] - y[i]) / (x[i + 1] - x[i]) - (y[i] - y[i - 1]) / (x[i] - x[i - 1]);
        u[i] = (6.0 * slope / (x[i + 1] - x[i - 1]) - sig * u[i - 1]) / p;
    }
    second[n - 1] = 0.0;
    for k in (0..n - 1).rev() {
        second[k] = second[k] * second[k + 1] + u[k];
    }
    second
}

/// The spline through `(x, y)` with second derivatives `second`, at `t` in
/// the interval starting at knot `at`.
fn spline_at(x: &[f64], y: &[f64], second: &[f64], at: usize, t: f64) -> f64 {
    let h = x[at + 1] - x[at];
    let a = (x[at + 1] - t) / h;
    let b = (t - x[at]) / h;
    a * y[at]
        + b * y[at + 1]
        + ((a * a * a - a) * second[at] + (b * b * b - b) * second[at + 1]) * h * h / 6.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(frequencies: &[f64], tau: f64) -> Vec<Vec<Complex64>> {
        frequencies
            .iter()
            .map(|f| {
                let thru = Complex64::from_polar(0.9, -std::f64::consts::TAU * f * tau);
                vec![
                    Complex64::new(0.0, 0.0),
                    thru,
                    thru,
                    Complex64::new(0.0, 0.0),
                ]
            })
            .collect()
    }

    fn data(frequencies: Vec<f64>, dc: DcExtrapolation, interp: Interpolation) -> NetworkData {
        let matrices = line(&frequencies, 1e-9);
        NetworkData::new(
            2,
            frequencies,
            matrices,
            vec![50.0, 50.0],
            interp,
            dc,
            HfExtrapolation::Constant,
        )
        .unwrap()
    }

    #[test]
    fn a_delay_is_read_exactly_between_points() {
        let frequencies: Vec<f64> = (1..=100).map(|i| i as f64 * 10e6).collect();
        for interp in [Interpolation::Linear, Interpolation::Spline] {
            let data = data(frequencies.clone(), DcExtrapolation::Constant, interp);
            let f = 333e6;
            let exact = Complex64::from_polar(0.9, -std::f64::consts::TAU * f * 1e-9);
            assert!((data.at(f)[1] - exact).norm() < 1e-9, "{interp:?}");
        }
    }

    #[test]
    fn dc_follows_the_chosen_rule() {
        let frequencies: Vec<f64> = (1..=100).map(|i| i as f64 * 10e6).collect();
        let constant = data(
            frequencies.clone(),
            DcExtrapolation::Constant,
            Interpolation::Linear,
        );
        let lowest = Complex64::from_polar(0.9, -std::f64::consts::TAU * 10e6 * 1e-9);
        assert!((constant.dc()[1] - lowest.re).abs() < 1e-12);
        assert_eq!(constant.at(1e6)[1], lowest);
        // Unwrapping carries the delay's phase to 0 at DC.
        let unwrap = data(frequencies, DcExtrapolation::Unwrap, Interpolation::Linear);
        assert!((unwrap.dc()[1] - 0.9).abs() < 1e-12);
        let exact = Complex64::from_polar(0.9, -std::f64::consts::TAU * 5e6 * 1e-9);
        assert!((unwrap.at(5e6)[1] - exact).norm() < 1e-9);
    }

    #[test]
    fn passive_samples_can_overshoot_between_knots_and_above_the_band() {
        let mut network = NetworkData::new(
            1,
            vec![1., 2., 3., 4., 5.],
            [0., 0.99, 0.99, 0., 0.9]
                .map(|x| vec![Complex64::new(x, 0.)])
                .to_vec(),
            vec![50.],
            Interpolation::Spline,
            DcExtrapolation::Constant,
            HfExtrapolation::Linear,
        )
        .unwrap();
        assert!(network.passivity(0.0).is_none());
        assert!(network.at(2.5)[0].norm() > 1.);
        assert!(network.at(6.)[0].norm() > 1.);
        network.enforce_passivity(Interpolation::Spline, DcExtrapolation::Constant);
        for i in 0..=600 {
            assert!(network.at(f64::from(i) / 100.)[0].norm() <= 1.0 + 1e-14);
        }
        assert_eq!(network.at(3.)[0].re, 0.99);
    }

    #[test]
    fn enforce_checks_singular_values_even_when_every_entry_is_below_one() {
        let a = Complex64::from_polar(0.62, std::f64::consts::FRAC_PI_4);
        let matrix = vec![a, a.conj(), a.conj(), a];
        let mut network = NetworkData::new(
            2,
            vec![1., 3.],
            vec![matrix.clone(), matrix.iter().map(Complex64::conj).collect()],
            vec![25., 75.],
            Interpolation::Linear,
            DcExtrapolation::Constant,
            HfExtrapolation::Constant,
        )
        .unwrap();
        assert!(network.passivity(0.0).is_none());
        let mid = network.at(2.);
        assert!(mid.iter().all(|s| s.norm() < 1.));
        assert!((largest_singular_value(&mid, 2) - 1.24).abs() < 1e-12);
        network.enforce_passivity(Interpolation::Linear, DcExtrapolation::Constant);
        assert_eq!(network.at(1.), matrix);
        assert!((largest_singular_value(&network.at(2.), 2) - 1.).abs() < 1e-12);
    }

    #[test]
    fn data_over_one_is_found_and_clipped() {
        let frequencies = vec![1e6, 2e6, 3e6];
        let matrices = vec![
            vec![Complex64::new(0.5, 0.0)],
            vec![Complex64::new(1.01, 0.0)],
            vec![Complex64::new(0.0, 1.002)],
        ];
        let mut data = NetworkData::new(
            1,
            frequencies,
            matrices,
            vec![50.0],
            Interpolation::Linear,
            DcExtrapolation::Constant,
            HfExtrapolation::Constant,
        )
        .unwrap();
        let found = data.passivity(-1e-6).unwrap();
        assert_eq!(found.points, 2);
        assert!((found.worst - 1.01).abs() < 1e-12);
        assert_eq!(found.worst_frequency_hz, 2e6);
        assert!((data.largest_gain() - 1.01).abs() < 1e-12);
        data.enforce_passivity(Interpolation::Linear, DcExtrapolation::Constant);
        assert!(data.passivity(-1e-6).is_none());
    }

    #[test]
    fn a_dc_matrix_a_little_over_one_is_brought_to_one() {
        // Both ports in phase gain 1.004, the difference 0.3.
        let dc = [0.652, 0.352];
        let matrix = vec![
            Complex64::new(dc[0], 0.0),
            Complex64::new(dc[1], 0.0),
            Complex64::new(dc[1], 0.0),
            Complex64::new(dc[0], 0.0),
        ];
        let mut data = NetworkData::new(
            2,
            vec![0.0, 1e6],
            vec![matrix; 2],
            vec![50.0; 2],
            Interpolation::Linear,
            DcExtrapolation::Constant,
            HfExtrapolation::Constant,
        )
        .unwrap();
        data.hold_dc_passive();
        for (now, held) in data.dc().iter().zip([0.65, 0.35, 0.35, 0.65]) {
            assert!((now - held).abs() < 1e-12, "{now} vs {held}");
        }
        // The points above DC stay as the file gives them.
        assert!((data.largest_gain() - 1.004).abs() < 1e-12);
    }
}
