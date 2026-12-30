//! How a Smith chart reads what it draws: the grid it rules and how a complex
//! response that is not a network coefficient lands on it. The sheet and its
//! print take both from here, so a printed chart is read as the sheet is.

use num_complex::Complex64;
use serde::{Deserialize, Serialize};

#[cfg(feature = "engine-evidence")]
use crate::network_matrix::{joins_one_sideband, trace_identity};

/// The reference impedance a Smith chart opens on, in ohms.
pub const DEFAULT_REFERENCE_OHM: f64 = 50.0;

/// Whether a network's Smith chart opens with `term` drawn: a port's
/// reflection on its own sideband, in one mode. That is S11 and S22 of a
/// two-port, and Sdd11, Sdd22, Scc11 and Scc22 of a mixed-mode pair, as ADS
/// shows mixed-mode reflection. Transmission terms, mode conversions (Sdc and
/// Scd) and terms between two sidebands are drawn once the reader adds them.
#[cfg(feature = "engine-evidence")]
#[must_use]
pub fn network_term_opens_drawn(term: &str) -> bool {
    trace_identity(term).is_some_and(|identity| {
        identity.output_port == identity.input_port
            && joins_one_sideband(term)
            && !matches!(mode_pair(term), Some(('d', 'c') | ('c', 'd')))
    })
}

/// Where a network's Smith chart lists `term`: the network's own coefficients
/// before the terms between its sidebands; the differential mode, then each
/// conversion, then the common mode, the order a differential network is read
/// in; and then by name.
#[must_use]
pub fn network_term_order(term: &str) -> (bool, u8, &str) {
    let mode = match mode_pair(term) {
        None | Some(('d', 'd')) => 0,
        Some(('d', 'c')) => 1,
        Some(('c', 'd')) => 2,
        Some(_) => 3,
    };
    (term.contains('['), mode, term)
}

/// The place in the trace colours of each locus a Smith chart draws, from
/// each trace's name and whether the chart draws it, in the chart's order;
/// `None` for a trace not drawn. The network terms the chart opens with keep
/// the first colours, drawn or not, so neither taking one off nor adding a
/// term recolours them; every other trace drawn takes the next colours in
/// order.
#[cfg(feature = "engine-evidence")]
#[must_use]
pub fn smith_trace_inks<'a>(
    traces: impl IntoIterator<Item = (&'a str, bool)>,
) -> Vec<Option<usize>> {
    let traces = traces.into_iter().collect::<Vec<_>>();
    let opening = traces
        .iter()
        .filter(|(name, _)| network_term_opens_drawn(name))
        .count();
    let (mut first, mut rest) = (0, opening);
    traces
        .into_iter()
        .map(|(name, drawn)| {
            let next = if network_term_opens_drawn(name) {
                &mut first
            } else if drawn {
                &mut rest
            } else {
                return None;
            };
            *next += 1;
            drawn.then_some(*next - 1)
        })
        .collect()
}

/// The modes a mixed-mode term is spelled with, `('d', 'c')` for `Sdc21`;
/// `None` for a physical term.
fn mode_pair(term: &str) -> Option<(char, char)> {
    let core = term.trim().trim_matches('|');
    let suffix = core.strip_prefix('S').or_else(|| core.strip_prefix('s'))?;
    let mut modes = suffix.chars().map(|mode| mode.to_ascii_lowercase());
    let pair = (modes.next()?, modes.next()?);
    matches!(pair, ('d' | 'c', 'd' | 'c')).then_some(pair)
}

/// Which coordinate grid a Smith chart rules.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SmithGrid {
    /// Constant resistance and reactance.
    #[default]
    Impedance,
    /// Constant conductance and susceptance.
    Admittance,
    /// Both, the admittance grid drawn in its own ink.
    ImpedanceAdmittance,
}

impl SmithGrid {
    /// Segmented-control labels, in [`Self::index`] order.
    pub const OPTIONS: [&'static str; 3] = ["Z", "Y", "Z+Y"];

    pub const fn index(self) -> usize {
        match self {
            Self::Impedance => 0,
            Self::Admittance => 1,
            Self::ImpedanceAdmittance => 2,
        }
    }

    pub const fn from_index(index: usize) -> Self {
        match index {
            1 => Self::Admittance,
            2 => Self::ImpedanceAdmittance,
            _ => Self::Impedance,
        }
    }

    pub const fn draws_impedance(self) -> bool {
        matches!(self, Self::Impedance | Self::ImpedanceAdmittance)
    }

    pub const fn draws_admittance(self) -> bool {
        matches!(self, Self::Admittance | Self::ImpedanceAdmittance)
    }
}

/// Which circles a two-port's Smith chart draws.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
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

/// What the reader set a Smith chart to draw, and how it is read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct SmithSettings {
    pub grid: SmithGrid,
    /// How an AC or harmonic-balance response is read onto the chart.
    pub reading: ResponseReading,
    /// The reference impedance for responses, in ohms.
    pub reference_ohm: f64,
    /// The responses an AC or harmonic-balance chart draws, in order, as
    /// calculator expressions. A retained trace name is the simplest one;
    /// `-V(in)/I(Vin)` is an input impedance.
    pub responses: Vec<String>,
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
    /// Whether the constant-Q contours are drawn.
    pub q_shown: bool,
    /// The contours' Q values; empty is the automatic set.
    pub q_values: Vec<f64>,
}

impl Default for SmithSettings {
    fn default() -> Self {
        Self {
            grid: SmithGrid::default(),
            reading: ResponseReading::default(),
            reference_ohm: DEFAULT_REFERENCE_OHM,
            responses: Vec::new(),
            toggled: std::collections::BTreeSet::new(),
            circles: SmithCircleSet::default(),
            gain_db: Vec::new(),
            noise_db: Vec::new(),
            q_shown: false,
            q_values: Vec::new(),
        }
    }
}

impl SmithSettings {
    /// The constant-Q contours to draw: none when switched off, else the
    /// typed values, or Q of 1, 2 and 5.
    pub fn q_contours(&self) -> Vec<f64> {
        match (self.q_shown, self.q_values.is_empty()) {
            (false, _) => Vec::new(),
            (true, true) => vec![1.0, 2.0, 5.0],
            (true, false) => self.q_values.clone(),
        }
    }

    /// Why a chart cannot be set so, if it cannot.
    pub fn validate(&self) -> Result<(), String> {
        let positive = |value: f64| value.is_finite() && value > 0.0;
        if !positive(self.reference_ohm) {
            return Err(format!(
                "a chart cannot be read against {} ohm",
                self.reference_ohm
            ));
        }
        if let Some(level) = (self.gain_db.iter().chain(&self.noise_db)).find(|db| !db.is_finite())
        {
            return Err(format!("no circle is drawn at {level} dB"));
        }
        if let Some(q) = self.q_values.iter().find(|q| !positive(**q)) {
            return Err(format!("no contour is drawn at a Q of {q}"));
        }
        Ok(())
    }
}

/// How a complex response that is not a network coefficient lands on the
/// chart.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ResponseReading {
    /// The response is a reflection coefficient and is drawn as it is.
    #[default]
    Reflection,
    /// The response is an impedance in ohms: Γ = (Z − Z₀)/(Z + Z₀).
    Impedance,
    /// The response is an admittance in siemens: Γ = (1 − Y·Z₀)/(1 + Y·Z₀).
    Admittance,
}

impl ResponseReading {
    /// Segmented-control labels, in [`Self::index`] order.
    pub const OPTIONS: [&'static str; 3] = ["Γ", "Z", "Y"];

    pub const fn index(self) -> usize {
        match self {
            Self::Reflection => 0,
            Self::Impedance => 1,
            Self::Admittance => 2,
        }
    }

    pub const fn from_index(index: usize) -> Self {
        match index {
            1 => Self::Impedance,
            2 => Self::Admittance,
            _ => Self::Reflection,
        }
    }

    /// The reflection coefficient a response sample stands for against
    /// `reference_ohm`. A response at the chart's singular point (Z = −Z₀)
    /// is not finite and is not drawn.
    pub fn reflection(self, value: Complex64, reference_ohm: f64) -> Complex64 {
        match self {
            Self::Reflection => value,
            Self::Impedance => (value - reference_ohm) / (value + reference_ohm),
            Self::Admittance => {
                let normalized = value * reference_ohm;
                (1.0 - normalized) / (1.0 + normalized)
            }
        }
    }

    /// [`Self::reflection`] of a sample given by its real and imaginary
    /// parts, as a print holds it.
    pub fn reflection_of(self, (real, imaginary): (f64, f64), reference_ohm: f64) -> (f64, f64) {
        let gamma = self.reflection(Complex64::new(real, imaginary), reference_ohm);
        (gamma.re, gamma.im)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIXED_MODE: [&str; 16] = [
        "Scc11", "Scc12", "Scc21", "Scc22", "Scd11", "Scd12", "Scd21", "Scd22", "Sdc11", "Sdc12",
        "Sdc21", "Sdc22", "Sdd11", "Sdd12", "Sdd21", "Sdd22",
    ];

    #[cfg(feature = "engine-evidence")]
    fn opening(terms: &[&'static str]) -> Vec<&'static str> {
        terms
            .iter()
            .copied()
            .filter(|term| network_term_opens_drawn(term))
            .collect()
    }

    /// A two-port opens on S11 and S22, and a mixed-mode pair on the
    /// reflections of its two pure modes; a conversion between modes or
    /// between sidebands opens off.
    #[cfg(feature = "engine-evidence")]
    #[test]
    fn a_network_opens_on_each_ports_reflection_in_one_mode() {
        assert_eq!(opening(&["S11", "S12", "S21", "S22"]), ["S11", "S22"]);
        assert_eq!(opening(&MIXED_MODE), ["Scc11", "Scc22", "Sdd11", "Sdd22"]);
        assert!(network_term_opens_drawn("|Sdd22|"));
        assert!(network_term_opens_drawn("S11[k=(1,-1),m=(1,-1)]"));
        assert!(!network_term_opens_drawn("S11[k=(1,-1),m=(0,0)]"));
        assert!(!network_term_opens_drawn("V(out)"));
    }

    /// The terms a network opens with keep the first colours, drawn or not,
    /// and every other locus drawn takes the next colours in order.
    #[cfg(feature = "engine-evidence")]
    #[test]
    fn the_terms_a_chart_opens_with_keep_the_first_colours() {
        let two_port = |drawn: [bool; 4]| {
            smith_trace_inks(["S11", "S12", "S21", "S22"].into_iter().zip(drawn))
        };
        assert_eq!(
            two_port([true, false, false, true]),
            [Some(0), None, None, Some(1)]
        );
        assert_eq!(
            two_port([false, false, true, true]),
            [None, None, Some(2), Some(1)],
            "S22 keeps its colour with S11 off and S21 added"
        );
        assert_eq!(
            smith_trace_inks(
                ["Sdd11", "Sdd12", "Sdd22", "Sdc21", "Scc11", "Scc22"]
                    .into_iter()
                    .zip([true, false, true, true, true, true])
            ),
            [Some(0), None, Some(1), Some(4), Some(2), Some(3)]
        );
        assert_eq!(
            smith_trace_inks([("V(out)", true), ("V(in)/I(V1)", true)]),
            [Some(0), Some(1)]
        );
    }

    /// A differential network lists its differential terms first, then each
    /// conversion, then its common-mode terms, with the terms between
    /// sidebands after all of them.
    #[test]
    fn a_differential_network_lists_its_differential_terms_first() {
        let mut terms = MIXED_MODE.to_vec();
        terms.push("Sdd11[k=+1,m=+0]");
        terms.sort_by(|left, right| network_term_order(left).cmp(&network_term_order(right)));
        assert_eq!(
            terms,
            [
                "Sdd11",
                "Sdd12",
                "Sdd21",
                "Sdd22",
                "Sdc11",
                "Sdc12",
                "Sdc21",
                "Sdc22",
                "Scd11",
                "Scd12",
                "Scd21",
                "Scd22",
                "Scc11",
                "Scc12",
                "Scc21",
                "Scc22",
                "Sdd11[k=+1,m=+0]",
            ]
        );
    }
}
