//! Complete QPNOISE primary evidence and deterministic measurement products.
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QpnoiseUnavailable {
    ZeroInputTransfer,
    OutsideNumericRange,
    NoFrequencyInterval,
    NegativeIntegrationFrequency,
    IncompleteIntegrationBand,
    UndefinedIntegrationSample,
}
/// An undefined referred quantity does not invalidate the output spectrum.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(
    tag = "status",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum QpnoiseValue {
    Finite(Value),
    Unavailable(QpnoiseUnavailable),
}
impl QpnoiseValue {
    pub(super) fn from_nonnegative(value: Value) -> Self {
        if value.is_finite() && value >= 0.0 {
            Self::Finite(value)
        } else {
            Self::Unavailable(QpnoiseUnavailable::OutsideNumericRange)
        }
    }
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QpnoiseReference {
    pub source_index: usize,
    pub source_resistor: String,
    pub resistance: Value,
    pub temperature: Value,
    pub boltzmann: Value,
    pub lattices: Vec<Vec<i32>>,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QpnoiseResultMetadata {
    pub version: u32,
    pub retained_identity: String,
    pub operating_point_identity: String,
    pub request: QpnoiseRequest,
    pub grid: QuasiPeriodicGridConfig,
    pub node_names: Vec<String>,
    pub branch_names: Vec<String>,
    pub ground_policy: crate::netlist::GroundPolicy,
    pub observations: Vec<Vec<(usize, Complex64)>>,
    pub input_source: Option<super::super::qpxf::QpxfInputSource>,
    pub input_lattices: Vec<Vec<i32>>,
    pub reference: Option<QpnoiseReference>,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QpnoiseIntegrated {
    /// Output units (V or A) RMS, not squared power.
    pub output_rms: QpnoiseValue,
    pub input_rms: Option<QpnoiseValue>,
    /// One per contributor, in [`QpnoiseAnalysisResult::contributors`] order.
    pub contributor_rms: Vec<QpnoiseValue>,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QpnoiseContributorRank {
    /// Index into [`QpnoiseAnalysisResult::contributors`].
    pub contributor_index: usize,
    /// Percentage of summed contributor power in the integration band, or
    /// point PSD for a one-point sweep. Zero total gives zero percentages.
    pub percentage: Value,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QpnoiseOutputSpectrum {
    pub frequencies_hz: Vec<Value>,
    pub input_transfer: Option<Vec<Complex64>>,
    /// Squared input units / Hz. Uses a unit independent-source excitation.
    pub input_noise: Option<Vec<QpnoiseValue>>,
    pub noise_figure_db: Option<Vec<QpnoiseValue>>,
    pub integrated: Option<QpnoiseIntegrated>,
    /// None if disabled or an unavailable integration band prevents ranking.
    pub ranking: Option<Vec<QpnoiseContributorRank>>,
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QpnoiseAnalysisResult {
    pub metadata: QpnoiseResultMetadata,
    pub sources: Vec<QuasiPeriodicNoiseSource>,
    pub points: Vec<QuasiPeriodicNoisePoint>,
    /// Row-major C[r,c]=E[y_r conj(y_c)], including total accumulation bounds.
    pub total_covariances: Vec<QuasiPeriodicNoiseCovariance>,
    pub outputs: Vec<QpnoiseOutputSpectrum>,
}
/// One contributor as QPNOISE reports it, under one name: a noise source,
/// or every source of a generated model's mechanism that its unlabelled
/// noise calls repeat, whose powers sum as `.NOISE` sums them, the sources
/// being independent. `sources` index [`QpnoiseAnalysisResult::sources`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QpnoiseContributor {
    pub name: String,
    pub sources: Vec<usize>,
}
impl QpnoiseAnalysisResult {
    /// Every contributor, in order of its first source. A source's own name
    /// can carry an internal ordinal; a contributor's never does.
    pub fn contributors(&self) -> Vec<QpnoiseContributor> {
        super::super::noise_sources::reported_contributors(
            self.sources.iter().map(|source| source.name.as_str()),
        )
    }
    /// The output covariance `contributor` gives at authored frequency
    /// `point`, or `None` for a point or source the result lacks.
    pub fn contributor_covariance(
        &self,
        point: usize,
        contributor: &QpnoiseContributor,
    ) -> Option<QuasiPeriodicNoiseCovariance> {
        super::super::noise_sources::contributor_covariance(
            &self.points.get(point)?.source_covariances,
            &contributor.sources,
            &crate::NoAbort,
        )
        .ok()
    }
}
