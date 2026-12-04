//! Pole-Zero Analysis Configuration
//!
//! Configuration for pole-zero analysis (.pz).
//! Computes poles and zeros of a network transfer function.
//!
//! The extraction is a generalized eigenvalue solve, not an iteration, so
//! there is no iteration count or convergence tolerance to configure — the
//! ports and which roots to report are the whole contract.

use crate::field_refusal::{FieldRefusal, Refusals, first_reason};
use serde::{Deserialize, Deserializer};

/// Pole-Zero analysis type
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PzAnalysisType {
    #[default]
    PolesAndZeros,
    PolesOnly,
    ZerosOnly,
}

/// Transfer function type
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PzTransferType {
    #[default]
    Voltage,
    Current,
}

/// Pole-Zero analysis configuration
#[derive(Debug, Clone)]
pub struct PzConfig {
    /// Input positive node
    pub input_pos: String,
    /// Input negative node
    pub input_neg: String,
    /// Output positive node
    pub output_pos: String,
    /// Output negative node
    pub output_neg: String,
    /// Transfer type
    pub transfer_type: PzTransferType,
    /// Analysis type
    pub analysis_type: PzAnalysisType,
}

impl Default for PzConfig {
    fn default() -> Self {
        Self {
            input_pos: "IN".into(),
            input_neg: "0".into(),
            output_pos: "OUT".into(),
            output_neg: "0".into(),
            transfer_type: PzTransferType::Voltage,
            analysis_type: PzAnalysisType::PolesAndZeros,
        }
    }
}

impl PzConfig {
    pub fn validate(&self) -> Result<(), String> {
        let mut refused = Refusals::default();
        self.refuse_into(&mut refused);
        refused.first(())
    }

    /// Keep every rule these settings break in `refused`, each at the
    /// row of the form that holds it where one does.
    pub(crate) fn refuse_into(&self, refused: &mut Refusals) {
        if self.input_pos.is_empty() {
            refused.refuse("Input +", "Input positive node required");
        }
        if self.output_pos.is_empty() {
            refused.refuse("Output +", "Output positive node required");
        }
    }
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct PzDialogState {
    pub input_pos: String,
    pub input_neg: String,
    pub output_pos: String,
    pub output_neg: String,
    pub transfer_idx: usize,
    pub analysis_idx: usize,
    /// Where it linearizes the circuit: its operating point, or times
    /// during one of the test's transients.
    #[serde(
        default,
        skip_serializing_if = "crate::small_signal_at::SmallSignalAt::is_operating_point"
    )]
    pub at: crate::small_signal_at::SmallSignalAt,
    #[serde(skip)]
    pub initialized: bool,
}

/// Persisted editor state. New fields serialize; retired fields only decode.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PersistedPzDialogState {
    #[serde(default)]
    input_pos: String,
    #[serde(default)]
    input_neg: String,
    #[serde(default)]
    output_pos: String,
    #[serde(default)]
    output_neg: String,
    #[serde(default)]
    transfer_idx: usize,
    #[serde(default)]
    analysis_idx: usize,
    #[serde(default)]
    at: crate::small_signal_at::SmallSignalAt,
    /// Retired. The eigenvalue extraction has no tolerance to accept, so this
    /// never reached it. Accepted so earlier projects still open.
    #[serde(default, rename = "tolerance")]
    _tolerance: serde::de::IgnoredAny,
}

impl<'de> Deserialize<'de> for PzDialogState {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let persisted = PersistedPzDialogState::deserialize(deserializer)?;
        Ok(Self {
            input_pos: persisted.input_pos,
            input_neg: persisted.input_neg,
            output_pos: persisted.output_pos,
            output_neg: persisted.output_neg,
            transfer_idx: persisted.transfer_idx,
            analysis_idx: persisted.analysis_idx,
            at: persisted.at,
            initialized: false,
        })
    }
}

impl PzDialogState {
    pub fn from_config(config: &PzConfig) -> Self {
        Self {
            input_pos: config.input_pos.clone(),
            input_neg: config.input_neg.clone(),
            output_pos: config.output_pos.clone(),
            output_neg: config.output_neg.clone(),
            transfer_idx: match config.transfer_type {
                PzTransferType::Voltage => 0,
                PzTransferType::Current => 1,
            },
            analysis_idx: match config.analysis_type {
                PzAnalysisType::PolesAndZeros => 0,
                PzAnalysisType::PolesOnly => 1,
                PzAnalysisType::ZerosOnly => 2,
            },
            at: Default::default(),
            initialized: true,
        }
    }

    pub fn to_config(&self) -> Result<PzConfig, String> {
        self.read_config().map_err(first_reason)
    }

    /// Every refusal of these settings, each at the row of the form that
    /// holds it.
    #[must_use]
    pub fn field_refusals(&self) -> Vec<FieldRefusal> {
        self.read_config().err().unwrap_or_default()
    }

    /// What these settings hold, or every refusal of them.
    fn read_config(&self) -> Result<PzConfig, Vec<FieldRefusal>> {
        let mut refused = Refusals::default();
        let transfer = match self.transfer_idx {
            0 => PzTransferType::Voltage,
            _ => PzTransferType::Current,
        };
        let analysis = match self.analysis_idx {
            0 => PzAnalysisType::PolesAndZeros,
            1 => PzAnalysisType::PolesOnly,
            _ => PzAnalysisType::ZerosOnly,
        };
        let config = PzConfig {
            input_pos: self.input_pos.clone(),
            input_neg: self.input_neg.clone(),
            output_pos: self.output_pos.clone(),
            output_neg: self.output_neg.clone(),
            transfer_type: transfer,
            analysis_type: analysis,
        };
        config.refuse_into(&mut refused);
        refused.finish(config)
    }

    pub fn ensure_initialized(&mut self) {
        if !self.initialized {
            *self = Self::from_config(&PzConfig::default());
        }
    }
}
