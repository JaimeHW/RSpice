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
    device_current_probe, device_trace_probe, parse_probe_target, raw_probe_unit,
    validate_raw_probe,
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
    /// node voltage, a branch current, a terminal current or a module
    /// instance's variable, each a trace a run keeps (`V(out)`, `V(a, b)`,
    /// `I(V1)`, `@m1[id]`, `@x1[vdiff]`); any other device operating-point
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

/// How an authored expression reads a complex source signal.
///
/// `Magnitude`, the default and what every raw output takes, reads each
/// complex signal as its magnitude and evaluates in real arithmetic.
/// `Rectangular`, what a new derived expression takes, keeps each signal's
/// real and imaginary parts. Reopening a recipe never changes its policy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComplexExpressionPolicy {
    #[default]
    Magnitude,
    Rectangular,
}

impl ComplexExpressionPolicy {
    pub const ALL: [Self; 2] = [Self::Rectangular, Self::Magnitude];

    /// Whether complex source signals are read as their magnitudes.
    pub const fn reads_magnitudes(&self) -> bool {
        matches!(self, Self::Magnitude)
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Magnitude => "Real · magnitude arithmetic",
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
        /// The one number the output is on an operating point, which solves a
        /// single moment.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<ScalarOutputValue>,
    },
    /// One authored output evaluated independently for every retained DC
    /// member. Indices refer to this analysis' exact DC sweep evidence.
    MaterializedDcFamily { members: Vec<SavedOutputDcMember> },
    /// The expression evaluated to one number on this analysis, kept here in
    /// full precision. Nothing is drawn for it: one number is not a trace.
    Evaluated { value: ScalarOutputValue },
    /// The exact recipe is retained and can be evaluated against the source
    /// data in this same immutable analysis result.
    Deferred,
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
                ..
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
    /// A scalar's physical unit, including an explicit Unknown if it
    /// cannot be inferred. Historical receipts and waveforms omit this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scalar_unit: Option<rspice_units::MeasurementUnit>,
    pub output_id: SavedOutputId,
    pub output_revision: ObjectRevision,
    pub analysis_id: AnalysisInstanceId,
    pub contract_digest: ContentDigest,
    pub name: String,
    pub source_expression: String,
    #[serde(
        default,
        skip_serializing_if = "ComplexExpressionPolicy::reads_magnitudes"
    )]
    pub complex_policy: ComplexExpressionPolicy,
    pub output_kind: SavedOutputKind,
    /// Stored at every point the analysis keeps, or left as a recipe the
    /// run's retained data evaluates on demand.
    pub save: bool,
    #[serde(default)]
    pub display_intent: SavedOutputDisplayIntent,
    /// Absent only for historical receipts whose physical bindings are unknown.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "source_bindings::deserialize_bindings"
    )]
    pub source_bindings: Option<SavedOutputSourceBindings>,
    pub status: SavedOutputMaterializationStatus,
}

/// How the largest value of `expression` is written, as the example of a
/// measurement of it: `max(V(out))`. A long expression is left out.
#[must_use]
pub fn peak_of(expression: &str) -> String {
    const SHORT: usize = 40;
    let expression = expression.trim();
    if expression.chars().count() > SHORT {
        "max(\u{2026})".to_owned()
    } else {
        format!("max({expression})")
    }
}

impl SavedOutputReceipt {
    /// How to label a retained scalar with no requested display unit.
    /// Only historical scalars may fall back to reading their expression.
    #[must_use]
    pub fn scalar_display_unit(&self) -> Option<&str> {
        self.scalar_unit.as_ref().map(|unit| match unit.symbol() {
            Some("1") => "",
            Some(symbol) => symbol,
            None => "unit unknown",
        })
    }

    /// Convert a scalar to its limit's unit before using it in a value
    /// cell. A failed conversion cannot fall back to an unconverted value.
    #[must_use]
    pub fn scalar_in(&self, requested: &str) -> Option<f64> {
        let value = self.value()?.value();
        match &self.scalar_unit {
            Some(unit) if !requested.trim().is_empty() => unit.convert_value(value, requested).ok(),
            _ => Some(value),
        }
    }

    /// The one number the output is on this analysis: what its expression
    /// evaluated to, or what an operating point solved for it.
    #[must_use]
    pub const fn value(&self) -> Option<ScalarOutputValue> {
        match self.status {
            SavedOutputMaterializationStatus::Evaluated { value } => Some(value),
            SavedOutputMaterializationStatus::Materialized { value, .. } => value,
            _ => None,
        }
    }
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
            ("@x1[vdiff]", RawVoltageOrCurrent),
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
