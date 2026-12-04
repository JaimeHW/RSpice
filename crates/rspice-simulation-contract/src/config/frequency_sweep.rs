//! Shared sweep vocabulary for retained analysis specifications.

use serde::{Deserialize, Serialize};

/// Frequency sweep mode used by AC/noise analyses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum FrequencySweep {
    /// Decade (logarithmic)
    #[default]
    Decade,
    /// Octave (logarithmic)
    Octave,
    /// Linear
    Linear,
}

impl FrequencySweep {
    /// Keyword expected by the simulation runner.
    pub fn runner_keyword(self) -> &'static str {
        match self {
            FrequencySweep::Decade => "dec",
            FrequencySweep::Octave => "oct",
            FrequencySweep::Linear => "lin",
        }
    }

    /// The engine's own sweep kind, which is what its grid functions take.
    pub fn freq_variation(self) -> rspice_core::netlist::FreqVariation {
        match self {
            FrequencySweep::Decade => rspice_core::netlist::FreqVariation::Dec,
            FrequencySweep::Octave => rspice_core::netlist::FreqVariation::Oct,
            FrequencySweep::Linear => rspice_core::netlist::FreqVariation::Lin,
        }
    }

    /// What a form's point field is called under this spacing, which is the
    /// label a refusal of the point count is keyed by.
    #[must_use]
    pub const fn point_label(self) -> &'static str {
        crate::field_refusal::sweep_point_label(match self {
            FrequencySweep::Decade => 0,
            FrequencySweep::Octave => 1,
            FrequencySweep::Linear => 2,
        })
    }
}

/// The band of a swept transfer function: the transfer from every
/// independent source to the output at each of its frequencies.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TfSweepSpec {
    pub start_freq: f64,
    pub stop_freq: f64,
    /// Points per decade or octave; the total for a linear sweep.
    pub points_per_unit: usize,
    pub sweep: FrequencySweep,
}

impl TfSweepSpec {
    /// The card's band, written as `.ac` writes it: variation, points,
    /// start, stop.
    pub fn to_spice(&self) -> String {
        format!(
            "{} {} {} {}",
            self.sweep.runner_keyword(),
            self.points_per_unit,
            self.start_freq,
            self.stop_freq
        )
    }
}

/// The rest of an AC sensitivity band, beyond the start frequency.
///
/// Held beside `frequency` rather than replacing it, because one frequency
/// and a sweep starting there are the same card with a different count, and
/// nothing should have two spellings for the band's lower edge.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SensitivitySweepSpec {
    pub stop_frequency: f64,
    pub points: u32,
    pub variation: FrequencySweep,
}
