//! Periodic transfer functions from every source into one output, around a
//! harmonic-balance steady state.
//!
//! For each swept output frequency `f`, the result holds the transfer from
//! every independent source, driven at each input sideband `k`, i.e. at
//! `f + k*f0`, to the output read at `f`. One transposed solve per frequency
//! yields every entry: see `HbSolver::solve_periodic_adjoints`.

use crate::Value;
use num_complex::Complex64;
use serde::{Deserialize, Serialize};

/// What the transfers are read into.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum HbxfObservation {
    /// `V(node)` or `V(node,reference)`.
    Voltage {
        node: String,
        reference: Option<String>,
    },
    /// The current through a voltage source, `I(source)`.
    Current { source: String },
}

impl HbxfObservation {
    /// The output as a deck writes it: `V(OUT)`, `V(OUT,REF)` or `I(VPROBE)`.
    pub fn label(&self) -> String {
        match self {
            Self::Voltage {
                node,
                reference: Some(reference),
            } => format!("V({node},{reference})"),
            Self::Voltage {
                node,
                reference: None,
            } => format!("V({node})"),
            Self::Current { source } => format!("I({source})"),
        }
    }

    /// Whether the output is a voltage or a current.
    pub fn quantity(&self) -> HbxfQuantity {
        match self {
            Self::Voltage { .. } => HbxfQuantity::Voltage,
            Self::Current { .. } => HbxfQuantity::Current,
        }
    }
}

/// Whether a source drives a voltage or a current.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HbxfQuantity {
    Voltage,
    Current,
}

/// One independent source the transfers are read from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HbxfInput {
    pub name: String,
    pub quantity: HbxfQuantity,
}

/// The frequency the results are stated against; it changes no number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HbxfFrequencyAxis {
    /// The absolute value of each sideband's input frequency.
    #[default]
    AbsoluteInput,
    /// Each sideband's signed input frequency.
    Input,
    /// The output frequency.
    Output,
}

/// Every source's transfer at every input sideband into one output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HbxfResult {
    pub output: HbxfObservation,
    /// The steady state's fundamental, in hertz.
    pub fundamental_hz: Value,
    /// The authored sweep values, in hertz.
    pub swept_hz: Vec<Value>,
    /// For a relative sweep, the harmonic each swept value counts from.
    pub relative_harmonic: Option<u32>,
    /// The output frequency at each sweep point: the swept value plus
    /// `relative_harmonic` fundamentals.
    pub output_frequencies_hz: Vec<Value>,
    /// The input sidebands reported, ascending.
    pub sidebands: Vec<i32>,
    pub sources: Vec<HbxfInput>,
    pub frequency_axis: HbxfFrequencyAxis,
    /// Frequency-major, then source, then sideband.
    pub transfers: Vec<Complex64>,
    /// Sidebands spanned by the solve, including internal conversion paths.
    pub solved_sideband_min: i32,
    pub solved_sideband_max: i32,
    /// Older every-source documents retain the bounds but no stopping reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversion_solve: Option<crate::analysis::pac::ConversionSolve>,
}

impl HbxfResult {
    /// The transfer at sweep point `point` from source `source` driven at
    /// the `sideband_index`-th reported sideband.
    pub fn transfer(
        &self,
        point: usize,
        source: usize,
        sideband_index: usize,
    ) -> Option<Complex64> {
        if source >= self.sources.len() || sideband_index >= self.sidebands.len() {
            return None;
        }
        let index = (point * self.sources.len() + source) * self.sidebands.len() + sideband_index;
        self.transfers.get(index).copied()
    }

    /// One source's transfer at one sideband across the sweep.
    pub fn series(&self, source: usize, sideband_index: usize) -> Option<Vec<Complex64>> {
        (0..self.output_frequencies_hz.len())
            .map(|point| self.transfer(point, source, sideband_index))
            .collect()
    }

    /// The signed input frequency of a sideband across the sweep:
    /// `f_out + k*f0`.
    pub fn input_frequencies_hz(&self, sideband: i32) -> Vec<Value> {
        self.output_frequencies_hz
            .iter()
            .map(|&output| Value::from(sideband).mul_add(self.fundamental_hz, output))
            .collect()
    }

    /// The name a reader gives one series: `V(OUT)/VDD[sb=-1]`.
    pub fn series_name(&self, source: usize, sideband_index: usize) -> Option<String> {
        Some(format!(
            "{}/{}[sb={:+}]",
            self.output.label(),
            self.sources.get(source)?.name,
            self.sidebands.get(sideband_index)?
        ))
    }

    /// The unit of a source's transfers: 1 between like quantities, ohms
    /// from a current to a voltage, siemens from a voltage to a current.
    pub fn unit(&self, source: usize) -> Option<HbxfUnit> {
        Some(
            match (self.output.quantity(), self.sources.get(source)?.quantity) {
                (HbxfQuantity::Voltage, HbxfQuantity::Current) => HbxfUnit::Ohm,
                (HbxfQuantity::Current, HbxfQuantity::Voltage) => HbxfUnit::Siemens,
                _ => HbxfUnit::Ratio,
            },
        )
    }

    /// Check the result's shape and values, as a stored copy is checked
    /// when it is read back.
    pub fn validate(&self) -> Result<(), String> {
        let points = self.output_frequencies_hz.len();
        if points == 0 || self.swept_hz.len() != points {
            return Err(format!(
                "the sweep has {} values for {points} output frequencies",
                self.swept_hz.len()
            ));
        }
        if !self.fundamental_hz.is_finite() || self.fundamental_hz <= 0.0 {
            return Err(format!(
                "the fundamental {} Hz is not a positive frequency",
                self.fundamental_hz
            ));
        }
        for (index, (&swept, &output)) in self
            .swept_hz
            .iter()
            .zip(&self.output_frequencies_hz)
            .enumerate()
        {
            let expected = Value::from(self.relative_harmonic.unwrap_or(0))
                .mul_add(self.fundamental_hz, swept);
            if !output.is_finite() || output <= 0.0 || output != expected {
                return Err(format!(
                    "output frequency {index} is {output} Hz, not the swept {swept} Hz plus \
                     the relative harmonic's fundamentals"
                ));
            }
        }
        if self
            .output_frequencies_hz
            .windows(2)
            .any(|pair| pair[0] >= pair[1])
        {
            return Err("the output frequencies are not strictly increasing".into());
        }
        if self.sidebands.is_empty() || self.sidebands.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err("the sidebands are empty or not strictly ascending".into());
        }
        let (Some(&first), Some(&last)) = (self.sidebands.first(), self.sidebands.last()) else {
            return Err("the sidebands are empty".into());
        };
        if self.solved_sideband_min > first.min(0) || self.solved_sideband_max < last.max(0) {
            return Err(format!(
                "the solved sidebands {} to {} do not hold the reported {first} to {last} and \
                 the output's sideband 0",
                self.solved_sideband_min, self.solved_sideband_max
            ));
        }
        if let Some(solve) = self.conversion_solve {
            solve.validate(first, last)?;
            if (solve.sideband_min, solve.sideband_max)
                != (self.solved_sideband_min, self.solved_sideband_max)
            {
                return Err("conversion evidence disagrees with the solved sidebands".into());
            }
        }
        if self.sources.is_empty() {
            return Err("no source is reported".into());
        }
        let mut names = self
            .sources
            .iter()
            .map(|source| source.name.to_ascii_lowercase())
            .collect::<Vec<_>>();
        names.sort_unstable();
        if names.iter().any(String::is_empty) || names.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err("a source name is empty or repeated".into());
        }
        let expected = points
            .checked_mul(self.sources.len())
            .and_then(|count| count.checked_mul(self.sidebands.len()));
        if expected != Some(self.transfers.len()) {
            return Err(format!(
                "{} transfers for {points} frequencies, {} sources and {} sidebands",
                self.transfers.len(),
                self.sources.len(),
                self.sidebands.len()
            ));
        }
        if self
            .transfers
            .iter()
            .any(|value| !value.re.is_finite() || !value.im.is_finite())
        {
            return Err("a transfer is not finite".into());
        }
        Ok(())
    }
}

/// The unit of one source's transfers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HbxfUnit {
    /// Volts per volt or amps per amp.
    Ratio,
    /// Volts per amp.
    Ohm,
    /// Amps per volt.
    Siemens,
}
