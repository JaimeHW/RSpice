//! Retained traces for the Smith chart presentation and the reader's
//! controls for the sheet.

use num_complex::Complex64;

/// One S-parameter sample: a frequency and the complex value there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SParamPoint {
    /// Frequency in Hz
    pub frequency: f64,
    /// Complex S-parameter value
    pub s: Complex64,
}

/// A named S-parameter trace drawn on the chart.
#[derive(Debug, Clone)]
pub struct SParamTrace {
    /// Trace name (e.g. "S11", "S22")
    pub name: String,
    /// Data points
    pub points: Vec<SParamPoint>,
    /// Whether the chart opens with this trace drawn: each port's reflection
    /// in one mode is, by [`rspice_results::smith::network_term_opens_drawn`],
    /// as ADS opens a Smith chart on S11 and S22, or on Sdd11, Sdd22, Scc11 and
    /// Scc22, and leaves the transmission terms to the polar plot.
    pub visible: bool,
    /// Reference impedance for a physical reflection trace. Transmission and
    /// mixed-mode loci deliberately carry none and cannot claim Z or VSWR.
    pub reference_impedance_ohm: Option<f64>,
    /// A complex response of an AC or harmonic-balance analysis rather than
    /// a network coefficient. Its samples are the response itself; the pane
    /// reads them as Γ, Z or Y against the pane's own Z₀.
    pub response: bool,
}

impl SParamTrace {
    /// Create an empty, visible trace.
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            points: Vec::new(),
            visible: true,
            reference_impedance_ohm: None,
            response: false,
        }
    }
}

pub use rspice_results::smith::ResponseReading;

/// Which Smith-chart circles a two-port S-parameter sheet draws.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SmithCircleSet {
    /// Source- and load-plane stability circles.
    pub stability: bool,
    /// Source-plane constant available-gain circles.
    pub available_gain: bool,
    /// Load-plane constant operating-power-gain circles.
    pub power_gain: bool,
    /// Source-plane constant noise-figure circles; offered only when the run
    /// retained the two-port noise parameters.
    pub noise: bool,
}

impl SmithCircleSet {
    pub const fn any(self) -> bool {
        self.stability || self.available_gain || self.power_gain || self.noise
    }
}

/// The reader's controls for one Smith sheet.
#[derive(Debug, Clone)]
pub struct SmithSheetState {
    pub grid: super::grid::SmithGrid,
    /// How an AC or harmonic-balance response is read onto the chart.
    pub reading: ResponseReading,
    /// The pane's reference impedance for responses, in ohms.
    pub reference_ohm: f64,
    /// The Z₀ field's text while the reader is editing it.
    pub reference_draft: Option<String>,
    /// The responses an AC or harmonic-balance sheet draws, in order, as
    /// calculator expressions. A retained trace name is the simplest one;
    /// `V(in)/I(Vin)` is an input impedance.
    pub responses: Vec<String>,
    /// The expression field's text while it is open.
    pub expression_draft: Option<String>,
    /// Why the last expression the reader entered was refused.
    pub expression_error: Option<String>,
    /// Network terms the reader switched from how the chart opens them, by
    /// name: a term it opens with taken off, or one it opens without added
    /// from the bar.
    pub toggled: std::collections::BTreeSet<String>,
    pub circles: SmithCircleSet,
    /// Gain-circle values in dB; empty means the three whole decibels at
    /// and below the maximum gain.
    pub gain_db: Vec<f64>,
    /// Noise-circle values in dB; empty means three half-decibel steps from
    /// the first half decibel above NFmin.
    pub noise_db: Vec<f64>,
    /// The gain or noise value field's text while it is being edited.
    pub gain_draft: Option<String>,
    pub noise_draft: Option<String>,
    /// Whether the constant-Q contours are drawn.
    pub q_shown: bool,
    /// The contours' Q values; empty is the automatic set.
    pub q_values: Vec<f64>,
    /// The Q field's text while it is being edited.
    pub q_draft: Option<String>,
    /// The two-port the sheet resolved for the analysis it last drew, keyed
    /// by that analysis' samples, so a frame does not re-resolve four
    /// retained columns to place its circles.
    pub two_port_cache: Option<(
        rspice_results::result_presentation::ResultIdentity,
        Option<std::sync::Arc<rspice_results::network_matrix::two_port::TwoPortSweep>>,
    )>,
}

impl Default for SmithSheetState {
    fn default() -> Self {
        Self {
            grid: super::grid::SmithGrid::default(),
            reading: ResponseReading::default(),
            reference_ohm: rspice_results::smith::DEFAULT_REFERENCE_OHM,
            reference_draft: None,
            responses: Vec::new(),
            expression_draft: None,
            expression_error: None,
            toggled: std::collections::BTreeSet::new(),
            circles: SmithCircleSet::default(),
            gain_db: Vec::new(),
            noise_db: Vec::new(),
            gain_draft: None,
            noise_draft: None,
            q_shown: false,
            q_values: Vec::new(),
            q_draft: None,
            two_port_cache: None,
        }
    }
}

impl SmithSheetState {
    /// The constant-Q contours to draw: none when switched off, else the
    /// typed values, or Q of 1, 2 and 5.
    pub fn q_contours(&self) -> Vec<f64> {
        match (self.q_shown, self.q_values.is_empty()) {
            (false, _) => Vec::new(),
            (true, true) => vec![1.0, 2.0, 5.0],
            (true, false) => self.q_values.clone(),
        }
    }
}

/// Q values typed as numbers apart by spaces or commas; `None` unless every
/// one is a positive, finite number.
pub fn parse_q_values(text: &str) -> Option<Vec<f64>> {
    text.split(|character: char| character == ',' || character.is_whitespace())
        .filter(|token| !token.is_empty())
        .map(|token| {
            token
                .parse::<f64>()
                .ok()
                .filter(|value| value.is_finite() && *value > 0.0)
        })
        .collect()
}

/// Smith chart viewer state.
#[derive(Debug, Clone, Default)]
pub struct SmithChartState {
    /// S-parameter traces
    pub traces: Vec<SParamTrace>,
}

impl SmithChartState {
    /// Drop every trace.
    pub fn clear_traces(&mut self) {
        self.traces.clear();
    }

    /// Append a trace from a run's S-parameter arrays.
    ///
    /// Malformed arrays fail closed. A viewer must never turn truncated or
    /// non-finite retained evidence into a plausible-looking RF locus.
    pub fn load_sparam_data(
        &mut self,
        name: &str,
        frequencies: &[f64],
        s_real: &[f64],
        s_imag: &[f64],
        reference_impedance_ohm: Option<f64>,
    ) -> Result<(), String> {
        self.load(
            name,
            frequencies,
            s_real,
            s_imag,
            reference_impedance_ohm,
            false,
        )
    }

    /// Append a complex AC or harmonic-balance response, which the pane
    /// reads against its own Z₀. Fails closed exactly as
    /// [`Self::load_sparam_data`] does.
    pub fn load_response_data(
        &mut self,
        name: &str,
        frequencies: &[f64],
        real: &[f64],
        imag: &[f64],
    ) -> Result<(), String> {
        self.load(name, frequencies, real, imag, None, true)
    }

    fn load(
        &mut self,
        name: &str,
        frequencies: &[f64],
        s_real: &[f64],
        s_imag: &[f64],
        reference_impedance_ohm: Option<f64>,
        response: bool,
    ) -> Result<(), String> {
        if name.trim().is_empty() || name.chars().any(char::is_control) {
            return Err("Smith trace name must be non-empty and printable".to_owned());
        }
        if frequencies.is_empty()
            || frequencies.len() != s_real.len()
            || frequencies.len() != s_imag.len()
        {
            return Err(
                "Smith frequency, real, and imaginary arrays must be non-empty and equal length"
                    .to_owned(),
            );
        }
        if frequencies
            .iter()
            .any(|frequency| !frequency.is_finite() || *frequency <= 0.0)
            || !frequencies.windows(2).all(|pair| pair[0] < pair[1])
        {
            return Err(
                "Smith frequencies must be finite, positive, and strictly increasing".to_owned(),
            );
        }
        if s_real.iter().chain(s_imag).any(|value| !value.is_finite()) {
            return Err("Smith coefficients must be finite".to_owned());
        }
        if reference_impedance_ohm
            .is_some_and(|impedance| !impedance.is_finite() || impedance <= 0.0)
        {
            return Err("Smith reference impedance must be finite and positive".to_owned());
        }

        let mut trace = SParamTrace::new(name);
        trace.reference_impedance_ohm = reference_impedance_ohm;
        trace.response = response;
        trace.points.reserve(frequencies.len());

        for i in 0..frequencies.len() {
            trace.points.push(SParamPoint {
                frequency: frequencies[i],
                s: Complex64::new(s_real[i], s_imag[i]),
            });
        }

        self.traces.push(trace);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_arrays_are_rejected_without_partial_trace() {
        let mut state = SmithChartState::default();
        assert!(
            state
                .load_sparam_data("S11", &[1.0, 2.0], &[0.25], &[0.0, 0.1], Some(75.0))
                .is_err()
        );
        assert!(state.traces.is_empty());
    }

    #[test]
    fn retained_reference_impedance_belongs_to_the_exact_trace() {
        let mut state = SmithChartState::default();
        state
            .load_sparam_data("S22", &[1.0], &[0.2], &[-0.1], Some(75.0))
            .expect("valid reflection trace");
        assert_eq!(state.traces[0].reference_impedance_ohm, Some(75.0));
    }

    /// A response read as Z or Y lands where that impedance belongs on a
    /// chart of the pane's Z₀, and reads back as the same impedance.
    #[test]
    fn a_response_read_as_an_impedance_lands_at_its_reflection() {
        let reference = 50.0;
        let at = |reading: ResponseReading, value: Complex64| reading.reflection(value, reference);
        assert_eq!(
            at(ResponseReading::Impedance, Complex64::new(50.0, 0.0)),
            Complex64::new(0.0, 0.0)
        );
        assert!((at(ResponseReading::Impedance, Complex64::new(150.0, 0.0)) - 0.5).norm() < 1e-15);
        assert!((at(ResponseReading::Admittance, Complex64::new(0.02, 0.0))).norm() < 1e-15);
        let impedance = Complex64::new(23.0, -41.0);
        for (reading, value) in [
            (ResponseReading::Impedance, impedance),
            (ResponseReading::Admittance, 1.0 / impedance),
        ] {
            let gamma = at(reading, value);
            let (resistance, reactance) =
                rspice_results::network_matrix::impedance_from_gamma(gamma.re, gamma.im, reference)
                    .expect("finite impedance");
            assert!((resistance - 23.0).abs() < 1e-12 && (reactance + 41.0).abs() < 1e-12);
        }
        let coefficient = Complex64::new(0.3, -0.2);
        assert_eq!(at(ResponseReading::Reflection, coefficient), coefficient);
    }

    #[test]
    fn a_response_trace_carries_no_retained_reference() {
        let mut state = SmithChartState::default();
        state
            .load_response_data("V(in)", &[1.0, 2.0], &[0.2, 0.3], &[-0.1, 0.0])
            .expect("valid response");
        assert!(state.traces[0].response);
        assert_eq!(state.traces[0].reference_impedance_ohm, None);
    }
}
