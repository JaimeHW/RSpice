//! Policies and source identities retained with saved engineering outputs.

use rspice_vocabulary::product::{
    AnalysisInstanceId, ContentDigest, ObjectRevision, SavedOutputId,
};
use serde::{Deserialize, Serialize};

#[cfg(feature = "engine-evidence")]
mod expressions;
#[cfg(feature = "engine-evidence")]
pub use expressions::{respell_saved_output_nodes, saved_output_references};
#[cfg(feature = "engine-evidence")]
pub use rspice_vocabulary::raw_probe::{
    device_current_probe, parse_probe_target, raw_probe_unit, validate_raw_probe,
};

/// Initial presentation intent, independent from whether and how the full
/// precision quantity is retained.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SavedOutputDisplayIntent {
    #[default]
    Plot,
    DataBrowserOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SavedOutputKind {
    RawVoltageOrCurrent,
    DerivedExpression,
    DeviceOperatingPointQuantity,
    NoiseContributor,
    RfPortQuantity,
}

impl SavedOutputKind {
    /// The byte this value encodes as in result digests and run snapshots.
    pub const fn digest_tag(self) -> u8 {
        match self {
            Self::RawVoltageOrCurrent => 0,
            Self::DerivedExpression => 1,
            Self::DeviceOperatingPointQuantity => 2,
            Self::NoiseContributor => 3,
            Self::RfPortQuantity => 4,
        }
    }

    pub const ALL: [Self; 5] = [
        Self::RawVoltageOrCurrent,
        Self::DerivedExpression,
        Self::DeviceOperatingPointQuantity,
        Self::NoiseContributor,
        Self::RfPortQuantity,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::RawVoltageOrCurrent => "Raw voltage / current",
            Self::DerivedExpression => "Derived expression",
            Self::DeviceOperatingPointQuantity => "Device operating-point quantity",
            Self::NoiseContributor => "Noise contributor",
            Self::RfPortQuantity => "RF port quantity",
        }
    }

    /// The kind `expression` is, read from how it is written, never chosen: a
    /// node voltage, a branch current or a terminal current (`V(out)`,
    /// `V(a, b)`, `I(V1)`, `@m1[id]`); any other device operating-point
    /// quantity (`@m1[gm]`); an S-parameter (`S(2,1)`); one noise
    /// contributor (`noise(r1)`). Anything else is an expression in the
    /// calculator's language, whether it is a waveform or a single number.
    #[must_use]
    pub fn of_expression(expression: &str) -> Self {
        let expression = expression.trim();
        if rspice_vocabulary::raw_probe::validate_raw_probe(expression).is_ok() {
            return Self::RawVoltageOrCurrent;
        }
        if expression.starts_with('@') {
            return Self::DeviceOperatingPointQuantity;
        }
        let argument_of = |function: &str| {
            let open = expression.find('(')?;
            (expression[..open].trim().eq_ignore_ascii_case(function) && expression.ends_with(')'))
                .then(|| expression[open + 1..expression.len() - 1].trim())
        };
        if let Some(ports) = argument_of("S")
            && let [output, input] = ports.split(',').map(str::trim).collect::<Vec<_>>()[..]
            && output.parse::<usize>().is_ok()
            && input.parse::<usize>().is_ok()
        {
            return Self::RfPortQuantity;
        }
        if let Some(contributor) = argument_of("noise")
            && rspice_vocabulary::raw_probe::parse_probe_target(contributor).is_ok()
        {
            return Self::NoiseContributor;
        }
        Self::DerivedExpression
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SavedOutputPolicy {
    EveryAcceptedPoint,
    SelectedAndFinalPoints,
    OnDemandFromRetainedState,
    FailureDiagnosticsOnly,
}

impl SavedOutputPolicy {
    /// The byte this value encodes as in result digests and run snapshots.
    pub const fn digest_tag(self) -> u8 {
        match self {
            Self::EveryAcceptedPoint => 0,
            Self::SelectedAndFinalPoints => 1,
            Self::OnDemandFromRetainedState => 2,
            Self::FailureDiagnosticsOnly => 3,
        }
    }

    pub const ALL: [Self; 4] = [
        Self::EveryAcceptedPoint,
        Self::SelectedAndFinalPoints,
        Self::OnDemandFromRetainedState,
        Self::FailureDiagnosticsOnly,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::EveryAcceptedPoint => "Every accepted point",
            Self::SelectedAndFinalPoints => "Selected + final points",
            Self::OnDemandFromRetainedState => "On demand from retained state",
            Self::FailureDiagnosticsOnly => "Failure diagnostics only",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SavedOutputStreaming {
    LivePlotAdaptiveDisplayDecimation,
    StoreOnly,
}

impl SavedOutputStreaming {
    /// The byte this value encodes as in result digests and run snapshots.
    pub const fn digest_tag(self) -> u8 {
        match self {
            Self::LivePlotAdaptiveDisplayDecimation => 0,
            Self::StoreOnly => 1,
        }
    }

    pub const ALL: [Self; 2] = [Self::LivePlotAdaptiveDisplayDecimation, Self::StoreOnly];

    pub const fn label(self) -> &'static str {
        match self {
            Self::LivePlotAdaptiveDisplayDecimation => "Live plot · adaptive display decimation",
            Self::StoreOnly => "Store only",
        }
    }
}

/// Interpretation of complex source signals in an authored expression.
/// Missing fields preserve historical magnitude arithmetic. New expressions
/// opt into rectangular arithmetic; reopening a recipe never changes it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComplexExpressionPolicy {
    #[default]
    LegacyMagnitude,
    Rectangular,
}

impl ComplexExpressionPolicy {
    pub const ALL: [Self; 2] = [Self::Rectangular, Self::LegacyMagnitude];

    pub const fn is_legacy(&self) -> bool {
        matches!(self, Self::LegacyMagnitude)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::LegacyMagnitude => "Legacy · magnitude arithmetic",
            Self::Rectangular => "Complex · rectangular arithmetic",
        }
    }
}

mod source_bindings;
pub use source_bindings::{SavedOutputAxis, SavedOutputBoundSource, SavedOutputSourceBindings};
#[cfg(feature = "engine-evidence")]
mod validation;
#[cfg(feature = "engine-evidence")]
pub use validation::SavedOutputValidationRef;

/// Durable outcome of applying one immutable saved-output contract to an
/// analysis result. Receipts are persisted with the dataset so result viewers
/// never have to infer which live project configuration produced a trace.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SavedOutputMaterializationStatus {
    /// The named waveform was materialized into `AnalysisResult::waveforms`.
    Materialized {
        waveform_name: String,
        sample_count: u64,
    },
    /// One authored output evaluated independently for every retained DC
    /// member. Indices refer to this analysis' exact DC sweep evidence.
    MaterializedDcFamily { members: Vec<SavedOutputDcMember> },
    /// The exact recipe is retained and can be evaluated against the source
    /// data in this same immutable analysis result.
    Deferred,
    /// A failure-only contract was intentionally inactive on a successful
    /// analysis.
    SuppressedOnSuccess,
    /// The contract applied, but its required source evidence was absent.
    Unavailable { reason: String },
}

/// One member's samples, with no copy of its coordinate or numerical arrays.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedOutputDcMember {
    pub member: usize,
    pub waveform_name: String,
    pub sample_count: u64,
}

impl SavedOutputMaterializationStatus {
    pub fn materialized_waveforms(&self) -> impl Iterator<Item = (&str, u64)> {
        let single = match self {
            Self::Materialized {
                waveform_name,
                sample_count,
            } => Some((waveform_name.as_str(), *sample_count)),
            _ => None,
        };
        let members = match self {
            Self::MaterializedDcFamily { members } => members.as_slice(),
            _ => &[],
        };
        single.into_iter().chain(
            members
                .iter()
                .map(|member| (member.waveform_name.as_str(), member.sample_count)),
        )
    }
}

/// The one number an output's expression evaluated to on one analysis at one
/// point of the run: a phase margin, a delay, a peak. Kept at full precision,
/// and equal to another only when it is bit for bit the same number.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct ScalarOutputValue(f64);

impl ScalarOutputValue {
    /// `value`, when it is a number a run can keep: a finite one.
    #[must_use]
    pub fn new(value: f64) -> Option<Self> {
        value.is_finite().then_some(Self(value))
    }

    #[must_use]
    pub const fn value(self) -> f64 {
        self.0
    }
}

impl PartialEq for ScalarOutputValue {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_bits() == other.0.to_bits()
    }
}

impl Eq for ScalarOutputValue {}

/// Immutable provenance for a single saved output in one retained analysis.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedOutputReceipt {
    pub output_id: SavedOutputId,
    pub output_revision: ObjectRevision,
    pub analysis_id: AnalysisInstanceId,
    pub contract_digest: ContentDigest,
    pub name: String,
    pub source_expression: String,
    #[serde(default, skip_serializing_if = "ComplexExpressionPolicy::is_legacy")]
    pub complex_policy: ComplexExpressionPolicy,
    pub output_kind: SavedOutputKind,
    pub save_policy: SavedOutputPolicy,
    pub streaming: SavedOutputStreaming,
    #[serde(default)]
    pub display_intent: SavedOutputDisplayIntent,
    /// Absent only for historical receipts whose physical bindings are unknown.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "source_bindings::deserialize_bindings"
    )]
    pub source_bindings: Option<SavedOutputSourceBindings>,
    /// The number the output's expression evaluated to, when it evaluates to
    /// one, whatever the output keeps of its samples.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scalar: Option<ScalarOutputValue>,
    pub status: SavedOutputMaterializationStatus,
}

#[cfg(test)]
mod tests {
    use super::SavedOutputKind::{self, *};

    #[test]
    fn an_output_is_the_kind_its_expression_is_written_as() {
        for (expression, kind) in [
            ("V(out)", RawVoltageOrCurrent),
            (" V(a, b) ", RawVoltageOrCurrent),
            ("V(/X1/n)", RawVoltageOrCurrent),
            ("I(V1)", RawVoltageOrCurrent),
            ("@m1[id]", RawVoltageOrCurrent),
            ("@x1.m1[gm]", DeviceOperatingPointQuantity),
            ("@m1", DeviceOperatingPointQuantity),
            ("S(2,1)", RfPortQuantity),
            ("s(1, 1)", RfPortQuantity),
            ("noise(x1.rload)", NoiseContributor),
            ("db(V(out)/V(in))", DerivedExpression),
            ("phaseMargin(V(out)/V(in))", DerivedExpression),
            ("V(out)*2", DerivedExpression),
            ("S(2,1)*S(1,2)", DerivedExpression),
            ("S(a,1)", DerivedExpression),
            ("noise(r1)+noise(r2)", DerivedExpression),
            ("onoise", DerivedExpression),
        ] {
            assert_eq!(
                SavedOutputKind::of_expression(expression),
                kind,
                "{expression}"
            );
        }
    }
}
