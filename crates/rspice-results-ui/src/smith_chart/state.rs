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

pub use rspice_results::smith::{ResponseReading, SmithCircleSet, SmithSettings};

/// The reader's controls for one Smith sheet.
#[derive(Debug, Clone, Default)]
pub struct SmithSheetState {
    /// What the chart shown is set to draw. The view keeps it for each
    /// analysis; this is the one of the analysis shown.
    pub settings: SmithSettings,
    /// The analysis the settings and the field's text are of.
    pub of: Option<rspice_results::result_presentation::AnalysisPresentationSource>,
    /// The expression field's text while it is open.
    pub expression_draft: Option<String>,
    /// Why the last expression the reader entered was refused.
    pub expression_error: Option<String>,
    /// The two-port the sheet resolved for the analysis it last drew, keyed
    /// by that analysis' samples, so a frame does not re-resolve four
    /// retained columns to place its circles.
    pub two_port_cache: Option<(
        rspice_results::result_presentation::ResultIdentity,
        Option<std::sync::Arc<rspice_results::network_matrix::two_port::TwoPortSweep>>,
    )>,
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
