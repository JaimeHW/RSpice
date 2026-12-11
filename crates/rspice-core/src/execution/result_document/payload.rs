//! Per-family typed payloads for [`AnalysisResultDocument`].
//!
//! Everything a core result carries that is not "an axis plus signals plus
//! scalars" lives here: S-matrix ports, distortion product identity, pole and
//! zero sets with their numerical evidence, noise contributor tables, Monte
//! Carlo statistics, PSS Floquet provenance, PAC sideband and conversion data,
//! HB reactive spectra, FFT transform settings and ranked harmonics, transient
//! step sizes, event traces and the compression certificate, and the envelope
//! continuation identity.
//!
//! [`AnalysisResultDocument`]: super::AnalysisResultDocument

use serde::{Deserialize, Serialize};

use super::{ComplexSample, ResultDocumentError, finite, finite_optional, finite_slice};
use super::{
    HbxfPayload, PspPayload, QpacPayload, QpnoisePayload, QpspPayload, QpssPayload, QpxfPayload,
};
use crate::analysis::dcmatch::DcMatchScope;
use crate::analysis::distortion::DistortionProduct;
use crate::analysis::floquet::{FloquetOrbitKind, FloquetSpectrumEvidence};
use crate::analysis::harmonic_balance::{HbContinuationLimitation, HbReactiveKind};
use crate::analysis::noise::NoiseSourceType;
use crate::analysis::pole_zero::{RootSetEvidence, SpectrumCertificate};
use crate::analysis::pstb::StabilityType;
use crate::analysis::sensitivity::{ElementType, SensitivityUnavailability, SensitivityValue};
use crate::engine::waveform::{
    TransientCompressionAlgorithm, TransientCompressionErrorObservation,
    TransientCompressionPolicy, TransientCompressionReport, TransientCompressionSampleDomain,
    TransientCompressionSignalKind,
};
use crate::engine::{
    DigitalBusDeclaration, DigitalBusSource, HbEnvelopeStateGuarantee, HdlDriverKind,
    HdlSourceLine, HdlTraceDriver, HdlTraceSource, validate_digital_bus_table,
};
use crate::execution::capability::AnalysisResultKind;
use crate::execution::plan::AnalysisInstanceId;
use crate::execution::schema::SignalUnit;
use crate::netlist::{FftFormat, FftOutput, FftWindow, XyceFftMode};
use crate::xspice::{DigitalState, DigitalStrength};

/// Data that does not fit the shared axis/signal/scalar shape, one variant per
/// [`AnalysisResultKind`].
///
/// The exhaustive [`ResultPayload::result_kind`] match is the compile-time half
/// of the capability gate: a new result family cannot be added to
/// `AnalysisResultKind` without also being given a payload here.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "family", rename_all = "kebab-case")]
pub enum ResultPayload {
    Op(OperatingPointPayload),
    Dc(DcSweepPayload),
    Ac(AcPayload),
    Tran(TransientPayload),
    Noise(NoisePayload),
    Sp(SParameterPayload),
    PortNoise(PortNoisePayload),
    Distortion(DistortionPayload),
    Tf(TransferFunctionPayload),
    Stb(StabilityPayload),
    Sensitivity(SensitivityPayload),
    PoleZero(PoleZeroPayload),
    Fourier(FourierPayload),
    Fft(FftPayload),
    MonteCarlo(MonteCarloPayload),
    Pss(PssPayload),
    Pac(PacPayload),
    Pxf(PxfPayload),
    PNoise(PNoisePayload),
    Pstb(PstbPayload),
    Hb(HarmonicBalancePayload),
    /// Boxed because an envelope payload embeds a whole transient payload
    /// beside its carrier and continuation evidence, which made this one
    /// variant several times the size of every other and made every document
    /// of every family pay for it.
    Envelope(Box<EnvelopePayload>),
    /// Renamed because the family tag is documented to be the result kind's
    /// own tag, and `.DCMATCH` spells it as one word.
    #[serde(rename = "dcmatch")]
    DcMatch(DcMatchPayload),
    /// Renamed for the same reason as `DcMatch`: `.ACMATCH` is one word.
    #[serde(rename = "acmatch")]
    AcMatch(AcMatchPayload),
    Qpss(Box<QpssPayload>),
    Qpac(Box<QpacPayload>),
    Qpxf(Box<QpxfPayload>),
    Qpnoise(Box<QpnoisePayload>),
    Qpsp(Box<QpspPayload>),
    Hbxf(Box<HbxfPayload>),
    Psp(Box<PspPayload>),
    Hbsp(Box<PspPayload>),
}

impl ResultPayload {
    /// The result family this payload belongs to.
    pub const fn result_kind(&self) -> AnalysisResultKind {
        match self {
            Self::Op(_) => AnalysisResultKind::OperatingPoint,
            Self::Dc(_) => AnalysisResultKind::DcSweep,
            Self::Ac(_) => AnalysisResultKind::Ac,
            Self::Tran(_) => AnalysisResultKind::Transient,
            Self::Noise(_) => AnalysisResultKind::Noise,
            Self::Sp(_) => AnalysisResultKind::SParameters,
            Self::PortNoise(_) => AnalysisResultKind::PortNoise,
            Self::Distortion(_) => AnalysisResultKind::Distortion,
            Self::Tf(_) => AnalysisResultKind::TransferFunction,
            Self::Stb(_) => AnalysisResultKind::Stability,
            Self::Sensitivity(_) => AnalysisResultKind::Sensitivity,
            Self::PoleZero(_) => AnalysisResultKind::PoleZero,
            Self::Fourier(_) => AnalysisResultKind::Fourier,
            Self::Fft(_) => AnalysisResultKind::Fft,
            Self::MonteCarlo(_) => AnalysisResultKind::MonteCarlo,
            Self::Pss(_) => AnalysisResultKind::Pss,
            Self::Pac(_) => AnalysisResultKind::Pac,
            Self::Pxf(_) => AnalysisResultKind::Pxf,
            Self::PNoise(_) => AnalysisResultKind::PNoise,
            Self::Pstb(_) => AnalysisResultKind::Pstb,
            Self::Hb(_) => AnalysisResultKind::HarmonicBalance,
            Self::Envelope(_) => AnalysisResultKind::Envelope,
            Self::DcMatch(_) => AnalysisResultKind::DcMatch,
            Self::AcMatch(_) => AnalysisResultKind::AcMatch,
            Self::Qpss(_) => AnalysisResultKind::Qpss,
            Self::Qpac(_) => AnalysisResultKind::Qpac,
            Self::Qpxf(_) => AnalysisResultKind::Qpxf,
            Self::Qpnoise(_) => AnalysisResultKind::Qpnoise,
            Self::Qpsp(_) => AnalysisResultKind::Qpsp,
            Self::Hbxf(_) => AnalysisResultKind::Hbxf,
            Self::Psp(_) => AnalysisResultKind::Psp,
            Self::Hbsp(_) => AnalysisResultKind::Hbsp,
        }
    }

    /// Numerical values retained by this payload, for resource accounting.
    pub(crate) fn value_count(&self) -> usize {
        match self {
            Self::Qpss(payload) => payload.value_count(),
            Self::Qpac(payload) => payload.value_count(),
            Self::Qpxf(payload) => payload.value_count(),
            Self::Qpnoise(payload) => payload.value_count(),
            Self::Qpsp(payload) => payload.value_count(),
            Self::Hbxf(payload) => payload.value_count(),
            Self::Psp(payload) | Self::Hbsp(payload) => payload.value_count(),
            Self::Op(payload) => payload.observables.len(),
            Self::Dc(payload) => payload
                .observables
                .iter()
                .map(|series| series.values.len())
                .fold(0, usize::saturating_add),
            Self::Ac(_) => 0,
            Self::Tran(payload) => payload.value_count(),
            Self::Noise(payload) => payload
                .contributions
                .iter()
                .map(NoiseContributionSeries::value_count)
                .fold(0, usize::saturating_add),
            Self::Sp(payload) => payload
                .ports
                .len()
                .saturating_mul(2)
                .saturating_add(payload.angular_frequencies.len()),
            Self::PortNoise(payload) => payload.two_port.len().saturating_mul(6),
            Self::Distortion(payload) => payload
                .products
                .iter()
                .map(|product| product.frequencies.len())
                .fold(0, usize::saturating_add),
            Self::Tf(_) => 0,
            Self::Stb(payload) => payload
                .nyquist
                .len()
                .saturating_mul(3)
                .saturating_add(payload.circuit_poles.retained_value_count()),
            Self::Sensitivity(payload) => payload.ac_entries.iter().fold(
                payload.entries.len().saturating_mul(3),
                |count, entry| {
                    count
                        .saturating_add(1)
                        .saturating_add(entry.absolute.len().saturating_mul(2))
                        .saturating_add(entry.normalized.len().saturating_mul(2))
                        .saturating_add(entry.magnitude.len())
                        .saturating_add(entry.phase.len())
                },
            ),
            Self::PoleZero(payload) => payload
                .poles
                .len()
                .saturating_add(payload.zeros.len())
                .saturating_mul(2),
            Self::Fourier(_) => 0,
            Self::Fft(payload) => payload
                .metrics
                .as_ref()
                .map_or(0, |metrics| {
                    metrics.largest_harmonics.len().saturating_mul(4)
                })
                .saturating_add(if payload.status.unwrap_or_default().is_complete() {
                    0
                } else {
                    2
                }),
            Self::MonteCarlo(payload) => payload
                .statistics
                .iter()
                .map(MonteCarloVariableStatistics::value_count)
                .fold(
                    payload
                        .successful_trial_indices
                        .as_ref()
                        .map_or(0, Vec::len),
                    usize::saturating_add,
                ),
            Self::Pss(payload) => payload.floquet_multipliers.len().saturating_mul(2),
            Self::Pac(payload) => payload.value_count(),
            Self::Pxf(payload) => payload.value_count(),
            Self::Pstb(payload) => payload.value_count(),
            Self::PNoise(payload) => payload
                .contributors
                .iter()
                .map(|contributor| contributor.contributions.len().saturating_mul(2))
                .fold(0, usize::saturating_add),
            Self::Hb(payload) => payload
                .reactive_spectra
                .iter()
                .map(HbReactiveSpectrumDocument::value_count)
                .fold(0, usize::saturating_add),
            Self::Envelope(payload) => payload
                .carrier
                .value_count()
                .saturating_add(payload.transient.value_count()),
            // Four numbers per contributor, five floating-point report fields,
            // and three contributor/correlation counts.
            Self::DcMatch(payload) => payload
                .contributors
                .len()
                .saturating_mul(4)
                .saturating_add(8),
            // Per contributor its parameter sigma, a complex contribution and a
            // share at every frequency; the multiplier and three counts.
            Self::AcMatch(payload) => payload
                .contributors
                .iter()
                .map(|contributor| {
                    contributor
                        .contributions
                        .len()
                        .saturating_mul(2)
                        .saturating_add(contributor.shares.len())
                        .saturating_add(1)
                })
                .fold(4, usize::saturating_add),
        }
    }

    pub(super) fn validate(
        &self,
        limits: &crate::ResourceLimits,
        abort: &dyn crate::AbortSignal,
    ) -> Result<(), ResultDocumentError> {
        match self {
            Self::Qpss(payload) => payload.validate(limits, abort),
            Self::Qpac(payload) => payload.validate(limits, abort),
            Self::Qpxf(payload) => payload.validate(limits, abort),
            Self::Qpnoise(payload) => payload.validate(limits, abort),
            Self::Qpsp(payload) => payload.validate(limits, abort),
            Self::Hbxf(payload) => payload.validate(abort),
            Self::Psp(payload) | Self::Hbsp(payload) => payload.validate(abort),
            Self::Op(payload) => payload.validate(),
            Self::Dc(payload) => payload.validate(),
            Self::Ac(_) => Ok(()),
            Self::PortNoise(payload) => payload.validate(),
            Self::Tran(payload) => payload.validate(),
            Self::Noise(payload) => payload.validate(),
            Self::Sp(payload) => payload.validate(),
            // Distortion metadata is validated with the document's F1 axis.
            Self::Distortion(_) => Ok(()),
            Self::Tf(payload) => payload.validate(),
            Self::Stb(payload) => payload.validate(limits, abort),
            Self::Sensitivity(payload) => payload.validate(),
            Self::PoleZero(payload) => payload.validate(),
            Self::Fourier(payload) => payload.validate(),
            Self::Fft(payload) => payload.validate(),
            Self::MonteCarlo(payload) => payload.validate(),
            Self::Pss(payload) => payload.validate(),
            // PAC metadata is validated with the primary coordinates and qualifiers.
            Self::Pac(_) => Ok(()),
            // PXF metadata is validated with the retained conversion coordinates.
            Self::Pxf(_) => Ok(()),
            Self::Pstb(payload) => payload.validate(),
            Self::PNoise(payload) => payload.validate(),
            Self::Hb(payload) => payload.validate(),
            Self::Envelope(payload) => payload.validate(),
            Self::DcMatch(payload) => payload.validate(),
            Self::AcMatch(payload) => payload.validate(),
        }
    }
}

//=============================================================================
// Shared named observables
//=============================================================================

/// One named quantity a result carries under its own probe spelling.
///
/// `unit` is `None` when the producing result declares no unit for the probe.
/// The document does not infer one from the name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NamedObservable {
    pub name: String,
    #[serde(with = "super::wire::optional_signal_unit")]
    pub unit: Option<SignalUnit>,
    pub value: Option<f64>,
}

/// One named quantity sampled once per point of the document's axis.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NamedObservableSeries {
    pub name: String,
    #[serde(with = "super::wire::optional_signal_unit")]
    pub unit: Option<SignalUnit>,
    pub values: Vec<Option<f64>>,
}

//=============================================================================
// Operating point and DC sweep
//=============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OperatingPointPayload {
    /// Converged DC observables in their canonical SPICE probe spelling.
    pub observables: Vec<NamedObservable>,
}

impl OperatingPointPayload {
    fn validate(&self) -> Result<(), ResultDocumentError> {
        for observable in &self.observables {
            super::require_name("operating-point observable", &observable.name)?;
            finite_optional("operating-point observable", observable.value)?;
        }
        Ok(())
    }
}

/// One authored sweep axis of a `.DC` card.
///
/// A nested `.DC v1 ... v2 ...` sweep re-runs the inner source for every value
/// of the outer one. Both variables are authored evidence, so both are named
/// here; `value_count` is what lets a reader recover the rectangular grid from
/// the flattened point list without re-deriving the card's arithmetic.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DcSweepAxisDocument {
    /// Case-normalized authored source, device, or parameter name.
    pub name: String,
    /// Unit of the swept quantity.
    #[serde(with = "super::wire::signal_unit")]
    pub unit: SignalUnit,
    /// How many distinct values this axis contributes.
    pub value_count: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DcSweepPayload {
    /// Every authored sweep axis, outermost first and innermost last. A
    /// single-source `.DC` card has exactly one entry; a nested two-source
    /// sweep has two, and the document's `sweep:` axes carry their values.
    pub sweep_variables: Vec<DcSweepAxisDocument>,
    /// Per-point converged DC observables.
    pub observables: Vec<NamedObservableSeries>,
}

impl DcSweepPayload {
    fn validate(&self) -> Result<(), ResultDocumentError> {
        if self.sweep_variables.is_empty() {
            return Err(ResultDocumentError::Malformed {
                location: "DC sweep payload",
                detail: "a DC sweep must name at least one sweep variable".to_owned(),
            });
        }
        for axis in &self.sweep_variables {
            super::require_name("DC sweep variable", &axis.name)?;
            if axis.value_count == 0 {
                return Err(ResultDocumentError::Malformed {
                    location: "DC sweep payload",
                    detail: format!("sweep variable '{}' contributes no values", axis.name),
                });
            }
        }
        for observable in &self.observables {
            super::require_name("DC sweep observable", &observable.name)?;
            for value in &observable.values {
                finite_optional("DC sweep observable", *value)?;
            }
        }
        Ok(())
    }
}

/// AC carries no data outside its frequency axis and complex signals.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcPayload {}

//=============================================================================
// Transient
//=============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TransientPayload {
    /// Sparse current charge impulses and higher derivatives, independent of finite samples.
    /// Absent owners have no coverage claim. An empty complete trace proves
    /// no impulses for its owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_impulses: Option<Vec<crate::CurrentImpulseTrace>>,
    /// Sparse node-voltage actions, retained separately from finite samples.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voltage_impulses: Option<Vec<crate::VoltageImpulseTrace>>,

    /// Accepted integration interval for each time point: the exact timestep
    /// that produced its sample, zero at the run's first point. Rows that
    /// start after the run did start with the step that reached the first.
    pub step_sizes: Vec<f64>,
    /// Typed non-solution device store waveforms, such as a compact-model
    /// internal resistance, in their canonical Xyce store spelling.
    pub store_traces: Vec<NamedObservableSeries>,
    /// XSPICE digital event histories. These have their own event times and
    /// are deliberately not resampled onto the transient axis.
    ///
    /// This is the lossless route: the twelve-state value survives here, and
    /// the `D(node)` column the tabular projection builds does not carry it.
    /// [`DigitalEventTrace`] states what a consumer may rely on.
    pub digital_traces: Vec<DigitalEventTrace>,
    /// Buses declared over `digital_traces`, in declaration order.
    ///
    /// A bus records nothing of its own; it says which member traces belong
    /// together and in which order, which is what lets a consumer reassemble
    /// an XSPICE vector port instead of guessing that four separately named
    /// nodes are one word. [`DigitalEventBus`] states the rules.
    ///
    /// Absent from the encoding when empty, and absent from every version-1
    /// document, which is why a version-1 document still decodes here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub digital_buses: Vec<DigitalEventBus>,
    /// XSPICE real-valued event histories, under the same rules as
    /// `digital_traces`.
    ///
    /// These have no tabular counterpart at all: the projection that builds
    /// `D(node)` columns walks the digital histories only, so a real event net
    /// reaches a consumer through this document, through the rawfile event
    /// plots, or through a VCD dump, and through nothing else.
    pub real_traces: Vec<RealEventTrace>,
    /// Where each traced HDL net or variable was declared and which processes
    /// drive it, by the trace or bus it was published under.
    ///
    /// Absent from the encoding when empty, so the document of a run with no
    /// HDL carries no key.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hdl_sources: Vec<HdlSourceDocument>,
    /// Identity of each `.FFT` post-process this transient produced. The
    /// spectra themselves are separate documents that name this analysis as
    /// their parent.
    pub fft_children: Vec<FftChildReference>,
    /// Compression certificate, when the published result was decimated.
    pub compression: Option<CompressionReportDocument>,
}

impl TransientPayload {
    pub(super) fn value_count(&self) -> usize {
        let stores = self
            .store_traces
            .iter()
            .map(|trace| trace.values.len())
            .fold(0, usize::saturating_add);
        let digital = self
            .digital_traces
            .iter()
            .map(|trace| trace.points.len())
            .fold(0, usize::saturating_add);
        let real = self
            .real_traces
            .iter()
            .map(|trace| trace.points.len().saturating_mul(2))
            .fold(0, usize::saturating_add);
        // A bus declares no sample, but a member name costs a document as much
        // room as a value does, and a table of 4,096-member declarations is a
        // way to grow a document without any of it counting.
        let buses = self
            .digital_buses
            .iter()
            .map(|bus| bus.members.len())
            .fold(0, usize::saturating_add);
        // The same holds for a source map entry and each of its drivers.
        let sources = self
            .hdl_sources
            .iter()
            .map(|source| source.drivers.len().saturating_add(1))
            .fold(0, usize::saturating_add);
        self.step_sizes
            .len()
            .saturating_add(stores)
            .saturating_add(digital)
            .saturating_add(real)
            .saturating_add(buses)
            .saturating_add(sources)
            .saturating_add(crate::transient_observation::current_impulse_value_count(
                self.current_impulses.as_deref(),
            ))
            .saturating_add(crate::transient_observation::voltage_impulse_value_count(
                self.voltage_impulses.as_deref(),
            ))
    }

    fn validate(&self) -> Result<(), ResultDocumentError> {
        finite_slice("transient step size", &self.step_sizes)?;
        if let Some(first) = self.step_sizes.first()
            && *first < 0.0
        {
            return Err(ResultDocumentError::Malformed {
                location: "transient step sizes",
                detail: "the first accepted sample cannot have a negative integration interval"
                    .to_owned(),
            });
        }
        if self.step_sizes.iter().skip(1).any(|step| *step <= 0.0) {
            return Err(ResultDocumentError::Malformed {
                location: "transient step sizes",
                detail: "every accepted integration interval after the first must be positive"
                    .to_owned(),
            });
        }
        for trace in &self.store_traces {
            super::require_name("transient store trace", &trace.name)?;
            for value in &trace.values {
                finite_optional("transient store trace", *value)?;
            }
        }
        for trace in &self.digital_traces {
            super::require_name("digital trace node", &trace.node_name)?;
            for point in &trace.points {
                finite("digital event time", point.time)?;
            }
            if let Some(precision) = trace.hdl_time_precision {
                finite("digital trace HDL time precision", precision)?;
                if precision <= 0.0 {
                    return Err(ResultDocumentError::Malformed {
                        location: "digital trace HDL time precision",
                        detail: format!("{precision} s is not a positive time"),
                    });
                }
            }
        }
        for trace in &self.real_traces {
            super::require_name("real event trace node", &trace.node_name)?;
            for point in &trace.points {
                finite("real event time", point.time)?;
                finite("real event value", point.value)?;
            }
        }
        self.validate_digital_buses()?;
        self.validate_hdl_sources()?;
        if let Some(report) = &self.compression {
            report.validate()?;
        }
        Ok(())
    }

    /// Judge the bus table against the traces it declares over.
    ///
    /// The rules are the engine's, applied to the document's own spelling of a
    /// declaration, so a document cannot carry a bus a result could not: the
    /// range and the member list describe one width within
    /// [`crate::engine::MAX_DIGITAL_BUS_WIDTH`], no member is named twice, every member names
    /// a trace *in this payload*, and no conductor is claimed by two buses.
    /// The last two are what make the table readable — a declaration whose
    /// member is not here says nothing a reader can act on.
    fn validate_digital_buses(&self) -> Result<(), ResultDocumentError> {
        if self.digital_buses.is_empty() {
            return Ok(());
        }
        let declarations = self
            .digital_buses
            .iter()
            .map(DigitalBusDeclaration::from)
            .collect::<Vec<_>>();
        validate_digital_bus_table(
            &declarations,
            self.digital_traces
                .iter()
                .map(|trace| trace.node_name.as_str()),
        )
        .map_err(|error| ResultDocumentError::Malformed {
            location: "transient digital buses",
            detail: error.to_string(),
        })
    }

    /// Judge the HDL source map: every entry is well formed and names a
    /// trace or bus of this payload, as a bus's members must.
    fn validate_hdl_sources(&self) -> Result<(), ResultDocumentError> {
        if self.hdl_sources.is_empty() {
            return Ok(());
        }
        let published: std::collections::HashSet<&str> = self
            .digital_traces
            .iter()
            .map(|trace| trace.node_name.as_str())
            .chain(
                self.real_traces
                    .iter()
                    .map(|trace| trace.node_name.as_str()),
            )
            .chain(self.digital_buses.iter().map(|bus| bus.name.as_str()))
            .collect();
        for source in &self.hdl_sources {
            source.validate()?;
            if !published.contains(source.trace.as_str()) {
                return Err(ResultDocumentError::Malformed {
                    location: "HDL source trace",
                    detail: format!("'{}' names no trace or bus of this result", source.trace),
                });
            }
        }
        Ok(())
    }
}

/// Reference from a transient result to one `.FFT` document it produced.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FftChildReference {
    #[serde(with = "super::wire::analysis_instance_id")]
    pub analysis: AnalysisInstanceId,
    /// Display spelling of the resolved scalar column the spectrum was taken
    /// from, so a reader can pair children with sources without loading them.
    pub output_name: String,
}

/// One digital event node's whole history, in the order it was recorded.
///
/// # What a consumer may rely on
///
/// - **The times are the run's own, not a grid.** Each point's `time` is the
///   accepted analog time at which the committed value was first observed.
///   The digital kernel runs in conservative lockstep at accepted analog
///   instants, and a pending event becomes a breakpoint, so when the stepper
///   honours that breakpoint the recorded time *is* the event time; otherwise
///   it is the first accepted time at or after it. Times are non-decreasing.
/// - **Only changes are recorded.** A value equal to the one already at the
///   end of the history is not appended. A glitch that returns to its previous
///   value inside one accepted step therefore leaves no trace here at all —
///   the history says what the run committed, not what a driver attempted.
/// - **The value is exact.** `state` and `strength` carry all twelve
///   `state × strength` combinations the engine resolves, and
///   [`DigitalStateTag`] and [`DigitalStrengthTag`] convert to and from the
///   engine's own types without loss in either direction.
/// - **Points may be empty.** A node the run captured but that never changed
///   after its initial value still appears, with the single point that value
///   was first observed at.
///
/// # Which nodes reach it
///
/// XSPICE digital event nodes, and the scalar A/D and D/A bridge nets of a
/// mixed Verilog-AMS module. Nothing else: a Verilog-AMS module's internal
/// four-state registers, its `wreal` nets, and every vector-valued signal stop
/// at the module boundary and are not published in any result. A vector port
/// on an XSPICE model is a set of per-element nodes, so each element arrives
/// as its own trace under its own node name; what groups those names back into
/// a word is a [`DigitalEventBus`] beside them, which carries the range and
/// the member order and nothing else. A trace itself still carries no width
/// and no element index, and a run the engine produced declares no bus at all
/// — the boundary that could is refused today — so a document's buses were
/// declared by a frontend or read out of an imported artifact.
///
/// Capture has one gate, ngspice's `esave`: every event node is recorded
/// unless `.ESAVE none` (or `.OPTIONS XSPICE ESAVE=0`) switches event tracing
/// off or `.ESAVE <nodes>` lists the ones to keep. A deck's `.SAVE` cards
/// select analog outputs and never limit event nodes.
///
/// # What is not carried
///
/// No unit, no width, no driver identity, and no record of the analog node the
/// value was bridged from. The strength band is carried here but is dropped by
/// two of the four export routes; see [`crate::execution::SignalKind::Digital`]
/// for which.
///
/// # Versioning
///
/// This type is part of the `rspice-analysis-result` document and carries no
/// version of its own. Every struct in that document is
/// `deny_unknown_fields`, so a field cannot be added to it compatibly: a
/// reader of an older build refuses the document outright rather than
/// silently ignoring what it does not understand. Adding one therefore costs
/// a version, and [`crate::execution::ANALYSIS_RESULT_DOCUMENT_VERSION`] is
/// what a reader gates on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DigitalEventTrace {
    /// Netlist node name, as the run resolved it.
    pub node_name: String,
    /// Committed values in recording order, one per change.
    pub points: Vec<DigitalEventPoint>,
    /// The design time precision, in seconds, of the HDL that reads or drives
    /// this net ([`crate::engine::DigitalTrace::hdl_time_precision`]), which
    /// a dump of the net is written at. Absent when no HDL observes the net,
    /// so the document of a run with no HDL is spelled as before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hdl_time_precision: Option<f64>,
}

/// One committed digital value and the accepted time it was first observed at.
///
/// `state` and `strength` are independent axes, and the pair is exactly what
/// [`crate::xspice::DigitalValue::event_code`] encodes as a single integer in
/// `0..=12`. That integer is the spelling the other event surfaces use — the
/// accepted-sample hook publishes it as
/// [`crate::abort_signal::DigitalEventCode`], a rawfile event plot stores it
/// as its value column, and the GUI's browser worker contract carries it
/// across the message boundary — so a consumer moving between them is moving
/// between two encodings of the same twelve values, not between two
/// resolutions.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DigitalEventPoint {
    /// Accepted analog time, in seconds, at which this value was first seen.
    pub time: f64,
    /// Resolved logic level and its high-impedance qualifier.
    pub state: DigitalStateTag,
    /// Drive strength band the level resolved at.
    pub strength: DigitalStrengthTag,
}

/// Wire spelling of who declared a digital bus.
///
/// One variant per [`DigitalBusSource`], and the `From` impls below are a
/// bijection in the same way [`DigitalStateTag`]'s are. It is carried because
/// the three are not interchangeable: an engine declaration is a fact about
/// the design that ran, a schematic one is a fact about the drawing that
/// produced the deck, and an imported one is whatever a foreign artifact
/// claimed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DigitalBusSourceTag {
    Engine,
    Schematic,
    Import,
}

impl From<DigitalBusSource> for DigitalBusSourceTag {
    fn from(source: DigitalBusSource) -> Self {
        match source {
            DigitalBusSource::Engine => Self::Engine,
            DigitalBusSource::Schematic => Self::Schematic,
            DigitalBusSource::Import => Self::Import,
        }
    }
}

impl From<DigitalBusSourceTag> for DigitalBusSource {
    fn from(source: DigitalBusSourceTag) -> Self {
        match source {
            DigitalBusSourceTag::Engine => Self::Engine,
            DigitalBusSourceTag::Schematic => Self::Schematic,
            DigitalBusSourceTag::Import => Self::Import,
        }
    }
}

/// One digital bus: a declaration over the member traces that carry it.
///
/// # What a consumer may rely on
///
/// - **The members are traces of this payload.** Every name in `members`
///   appears as a [`DigitalEventTrace::node_name`] in the same
///   [`TransientPayload`], and no member is claimed by two buses. A document
///   that breaks either is refused on load, so a reader never has to handle a
///   declaration it cannot answer.
/// - **The order is the declared one.** `members` runs from the declared MSB
///   to the declared LSB, whichever way the range does. An ascending `[0:7]`
///   and a descending `[7:0]` are different declarations and both are carried
///   as written; nothing normalizes a range to an ascending pair, because the
///   bit order is the author's.
/// - **The value of the bus is not stored.** A bus has no points of its own.
///   Its value at a time is each member's held value in declaration order —
///   [`crate::execution::bus_events`] is the one implementation of that
///   reassembly, and every route in this build reads a bus through it.
/// - **A member may not have been observed yet.** Members change at times of
///   their own, so at the first change of one of them the others may have no
///   recorded point at all. That is a missing bit, not a zero.
///
/// # Bounds
///
/// `msb` and `lsb` are signed because Verilog admits negative and ascending
/// ranges. The width they describe equals `members.len()` and is at most
/// [`crate::engine::MAX_DIGITAL_BUS_WIDTH`]; both are checked on load, so the width field
/// cannot be used to make a reader reserve without bound.
///
/// # What is not carried
///
/// No value, no unit, no strength — a member keeps its own — and no rendering.
/// A frontend spells a bus in the notation its own drawing declared it in;
/// this document carries the parts, not a string.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DigitalEventBus {
    /// Bus name, without any range suffix.
    pub name: String,
    /// Declared most significant index, exactly as declared.
    pub msb: i64,
    /// Declared least significant index, exactly as declared.
    pub lsb: i64,
    /// Member trace names in declaration order, declared MSB first.
    pub members: Vec<String>,
    /// Who declared this bus.
    pub source: DigitalBusSourceTag,
}

impl From<&DigitalBusDeclaration> for DigitalEventBus {
    fn from(bus: &DigitalBusDeclaration) -> Self {
        Self {
            name: bus.name.clone(),
            msb: bus.msb,
            lsb: bus.lsb,
            members: bus.members.clone(),
            source: bus.source.into(),
        }
    }
}

impl From<&DigitalEventBus> for DigitalBusDeclaration {
    fn from(bus: &DigitalEventBus) -> Self {
        Self {
            name: bus.name.clone(),
            msb: bus.msb,
            lsb: bus.lsb,
            members: bus.members.clone(),
            source: bus.source.into(),
        }
    }
}

/// One traced HDL net or variable: the trace or bus it was published under,
/// where it was declared, and the processes that drive it. The spelling of
/// [`HdlTraceSource`], whose rules it carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HdlSourceDocument {
    pub trace: String,
    pub instance: String,
    pub identifier: String,
    /// Absent when the compile did not place the declaration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declaration: Option<HdlSourceLineDocument>,
    pub drivers: Vec<HdlDriverDocument>,
}

/// A file and a one-based line in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HdlSourceLineDocument {
    pub file: String,
    pub line: u32,
}

/// One process that drives a traced HDL signal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HdlDriverDocument {
    pub scope: String,
    pub kind: HdlDriverKindTag,
    /// Absent when the compile did not place the process.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<HdlSourceLineDocument>,
}

/// Wire spelling of [`HdlDriverKind`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HdlDriverKindTag {
    Initial,
    Always,
    Assign,
}

impl HdlSourceDocument {
    fn validate(&self) -> Result<(), ResultDocumentError> {
        super::require_name("HDL source trace", &self.trace)?;
        super::require_name("HDL source instance", &self.instance)?;
        super::require_name("HDL source identifier", &self.identifier)?;
        let lines = self.declaration.iter().chain(
            self.drivers
                .iter()
                .filter_map(|driver| driver.source.as_ref()),
        );
        for line in lines {
            super::require_name("HDL source file", &line.file)?;
            if line.line == 0 {
                return Err(ResultDocumentError::Malformed {
                    location: "HDL source line",
                    detail: format!("{}: line numbers start at 1", line.file),
                });
            }
        }
        for driver in &self.drivers {
            super::require_name("HDL driver scope", &driver.scope)?;
        }
        Ok(())
    }
}

impl From<&HdlSourceLine> for HdlSourceLineDocument {
    fn from(line: &HdlSourceLine) -> Self {
        Self {
            file: line.file.clone(),
            line: line.line,
        }
    }
}

impl From<&HdlSourceLineDocument> for HdlSourceLine {
    fn from(line: &HdlSourceLineDocument) -> Self {
        Self {
            file: line.file.clone(),
            line: line.line,
        }
    }
}

impl From<&HdlTraceSource> for HdlSourceDocument {
    fn from(source: &HdlTraceSource) -> Self {
        Self {
            trace: source.trace.clone(),
            instance: source.instance.clone(),
            identifier: source.identifier.clone(),
            declaration: source.declaration.as_ref().map(Into::into),
            drivers: source
                .drivers
                .iter()
                .map(|driver| HdlDriverDocument {
                    scope: driver.scope.clone(),
                    kind: match driver.kind {
                        HdlDriverKind::Initial => HdlDriverKindTag::Initial,
                        HdlDriverKind::Always => HdlDriverKindTag::Always,
                        HdlDriverKind::Assign => HdlDriverKindTag::Assign,
                    },
                    source: driver.source.as_ref().map(Into::into),
                })
                .collect(),
        }
    }
}

impl From<&HdlSourceDocument> for HdlTraceSource {
    fn from(source: &HdlSourceDocument) -> Self {
        Self {
            trace: source.trace.clone(),
            instance: source.instance.clone(),
            identifier: source.identifier.clone(),
            declaration: source.declaration.as_ref().map(Into::into),
            drivers: source
                .drivers
                .iter()
                .map(|driver| HdlTraceDriver {
                    scope: driver.scope.clone(),
                    kind: match driver.kind {
                        HdlDriverKindTag::Initial => HdlDriverKind::Initial,
                        HdlDriverKindTag::Always => HdlDriverKind::Always,
                        HdlDriverKindTag::Assign => HdlDriverKind::Assign,
                    },
                    source: driver.source.as_ref().map(Into::into),
                })
                .collect(),
        }
    }
}

/// One real-valued event node's whole history, in the order it was recorded.
///
/// The time, change-only and capture rules are [`DigitalEventTrace`]'s; only
/// the value differs, and it is the event value itself rather than a coded
/// state. Real event nets come from XSPICE real-valued nodes; the mixed
/// Verilog-AMS boundary contributes digital nets only, so a `wreal` signal
/// does not arrive here.
///
/// This is the one event family with no table representation: the projection
/// that builds `D(node)` columns has no real-valued counterpart, so a
/// consumer reading CSV, TSV, HDF5 or the grid part of a rawfile will not
/// find these nodes at all.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RealEventTrace {
    /// Netlist node name, as the run resolved it.
    pub node_name: String,
    /// Committed values in recording order, one per change.
    pub points: Vec<RealEventPoint>,
}

/// One committed real event value and the accepted time it was first observed
/// at.
///
/// `value` is finite: the document refuses to validate otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RealEventPoint {
    /// Accepted analog time, in seconds, at which this value was first seen.
    pub time: f64,
    /// The event value itself, in the net's own units.
    pub value: f64,
}

/// Wire spelling of one XSPICE digital logic state.
///
/// Ten variants, one per [`DigitalState`], and the `From` impls below are a
/// bijection: a state that goes onto the wire comes back off it as itself.
/// The three `*Resistive` and three `*HighZ` spellings are levels resolved
/// through a qualifier, not strengths — the strength band is the separate
/// [`DigitalStrengthTag`] beside them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DigitalStateTag {
    Zero,
    One,
    Unknown,
    ZeroResistive,
    OneResistive,
    UnknownResistive,
    ZeroHighZ,
    OneHighZ,
    UnknownHighZ,
    HighZ,
}

impl From<DigitalState> for DigitalStateTag {
    fn from(state: DigitalState) -> Self {
        match state {
            DigitalState::Zero => Self::Zero,
            DigitalState::One => Self::One,
            DigitalState::Unknown => Self::Unknown,
            DigitalState::ZeroR => Self::ZeroResistive,
            DigitalState::OneR => Self::OneResistive,
            DigitalState::UnknownR => Self::UnknownResistive,
            DigitalState::ZeroZ => Self::ZeroHighZ,
            DigitalState::OneZ => Self::OneHighZ,
            DigitalState::UnknownZ => Self::UnknownHighZ,
            DigitalState::HighZ => Self::HighZ,
        }
    }
}

impl From<DigitalStateTag> for DigitalState {
    fn from(state: DigitalStateTag) -> Self {
        match state {
            DigitalStateTag::Zero => Self::Zero,
            DigitalStateTag::One => Self::One,
            DigitalStateTag::Unknown => Self::Unknown,
            DigitalStateTag::ZeroResistive => Self::ZeroR,
            DigitalStateTag::OneResistive => Self::OneR,
            DigitalStateTag::UnknownResistive => Self::UnknownR,
            DigitalStateTag::ZeroHighZ => Self::ZeroZ,
            DigitalStateTag::OneHighZ => Self::OneZ,
            DigitalStateTag::UnknownHighZ => Self::UnknownZ,
            DigitalStateTag::HighZ => Self::HighZ,
        }
    }
}

/// Wire spelling of one XSPICE digital drive strength.
///
/// Four variants, one per [`DigitalStrength`], and the `From` impls below are
/// a bijection in the same way [`DigitalStateTag`]'s are. This is the half of
/// the value a VCD dump and a flattened `D(node)` column both drop; the typed
/// document and the rawfile event plots keep it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DigitalStrengthTag {
    Undetermined,
    HighZ,
    Resistive,
    Strong,
}

impl From<DigitalStrength> for DigitalStrengthTag {
    fn from(strength: DigitalStrength) -> Self {
        match strength {
            DigitalStrength::Undetermined => Self::Undetermined,
            DigitalStrength::HighZ => Self::HighZ,
            DigitalStrength::Resistive => Self::Resistive,
            DigitalStrength::Strong => Self::Strong,
        }
    }
}

impl From<DigitalStrengthTag> for DigitalStrength {
    fn from(strength: DigitalStrengthTag) -> Self {
        match strength {
            DigitalStrengthTag::Undetermined => Self::Undetermined,
            DigitalStrengthTag::HighZ => Self::HighZ,
            DigitalStrengthTag::Resistive => Self::Resistive,
            DigitalStrengthTag::Strong => Self::Strong,
        }
    }
}

//=============================================================================
// Transient compression certificate
//=============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompressionReportDocument {
    pub report_version: u32,
    pub algorithm: CompressionAlgorithmTag,
    pub sample_domain: CompressionSampleDomainTag,
    pub policy: CompressionPolicyDocument,
    pub input_points: usize,
    pub retained_points: usize,
    /// `None` means no input sample was approximated, never that the error was
    /// not measured.
    pub worst_observed: Option<CompressionObservationDocument>,
}

impl CompressionReportDocument {
    fn validate(&self) -> Result<(), ResultDocumentError> {
        finite(
            "compression absolute tolerance",
            self.policy.absolute_tolerance,
        )?;
        finite(
            "compression relative tolerance",
            self.policy.relative_tolerance,
        )?;
        finite(
            "compression maximum retained interval",
            self.policy.maximum_retained_interval,
        )?;
        if self.retained_points > self.input_points {
            return Err(ResultDocumentError::Malformed {
                location: "transient compression report",
                detail: "retained points cannot exceed input points".to_owned(),
            });
        }
        if let Some(observation) = &self.worst_observed {
            super::require_name(
                "compression observation signal",
                &observation.signal_canonical_name,
            )?;
            finite("compression observation time", observation.time)?;
            finite("compression observation value", observation.actual_value)?;
            finite("compression absolute error", observation.absolute_error)?;
            finite_optional("compression relative error", observation.relative_error)?;
            finite(
                "compression allowed tolerance",
                observation.allowed_tolerance,
            )?;
            finite(
                "compression tolerance utilization",
                observation.tolerance_utilization,
            )?;
        }
        Ok(())
    }
}

impl From<&TransientCompressionReport> for CompressionReportDocument {
    fn from(report: &TransientCompressionReport) -> Self {
        Self {
            report_version: report.schema_version,
            algorithm: report.algorithm.into(),
            sample_domain: report.sample_domain.into(),
            policy: CompressionPolicyDocument::from(&report.applied_policy),
            input_points: report.input_points,
            retained_points: report.retained_points,
            worst_observed: report
                .worst_observed
                .as_ref()
                .map(CompressionObservationDocument::from),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompressionPolicyDocument {
    pub enabled: bool,
    pub absolute_tolerance: f64,
    pub relative_tolerance: f64,
    pub maximum_retained_interval: f64,
}

impl From<&TransientCompressionPolicy> for CompressionPolicyDocument {
    fn from(policy: &TransientCompressionPolicy) -> Self {
        Self {
            enabled: policy.enabled,
            absolute_tolerance: policy.absolute_tolerance,
            relative_tolerance: policy.relative_tolerance,
            maximum_retained_interval: policy.maximum_retained_interval,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CompressionObservationDocument {
    pub signal_kind: CompressionSignalKindTag,
    pub signal_canonical_name: String,
    pub input_sample_index: usize,
    pub time: f64,
    pub actual_value: f64,
    pub absolute_error: f64,
    pub relative_error: Option<f64>,
    pub allowed_tolerance: f64,
    pub tolerance_utilization: f64,
}

impl From<&TransientCompressionErrorObservation> for CompressionObservationDocument {
    fn from(observation: &TransientCompressionErrorObservation) -> Self {
        Self {
            signal_kind: observation.signal.kind.into(),
            signal_canonical_name: observation.signal.canonical_name.clone(),
            input_sample_index: observation.input_sample_index,
            time: observation.time,
            actual_value: observation.actual_value,
            absolute_error: observation.absolute_error,
            relative_error: observation.relative_error,
            allowed_tolerance: observation.allowed_tolerance,
            tolerance_utilization: observation.tolerance_utilization,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CompressionAlgorithmTag {
    MultiChannelRdpLinearV1,
}

impl From<TransientCompressionAlgorithm> for CompressionAlgorithmTag {
    fn from(algorithm: TransientCompressionAlgorithm) -> Self {
        match algorithm {
            TransientCompressionAlgorithm::MultiChannelRdpLinearV1 => Self::MultiChannelRdpLinearV1,
        }
    }
}

impl From<CompressionAlgorithmTag> for TransientCompressionAlgorithm {
    fn from(algorithm: CompressionAlgorithmTag) -> Self {
        match algorithm {
            CompressionAlgorithmTag::MultiChannelRdpLinearV1 => Self::MultiChannelRdpLinearV1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CompressionSampleDomainTag {
    AcceptedInputSamples,
}

impl From<TransientCompressionSampleDomain> for CompressionSampleDomainTag {
    fn from(domain: TransientCompressionSampleDomain) -> Self {
        match domain {
            TransientCompressionSampleDomain::AcceptedInputSamples => Self::AcceptedInputSamples,
        }
    }
}

impl From<CompressionSampleDomainTag> for TransientCompressionSampleDomain {
    fn from(domain: CompressionSampleDomainTag) -> Self {
        match domain {
            CompressionSampleDomainTag::AcceptedInputSamples => Self::AcceptedInputSamples,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CompressionSignalKindTag {
    Voltage,
    BranchCurrent,
    DeviceObservable,
    DeviceStore,
}

impl From<TransientCompressionSignalKind> for CompressionSignalKindTag {
    fn from(kind: TransientCompressionSignalKind) -> Self {
        match kind {
            TransientCompressionSignalKind::Voltage => Self::Voltage,
            TransientCompressionSignalKind::BranchCurrent => Self::BranchCurrent,
            TransientCompressionSignalKind::DeviceObservable => Self::DeviceObservable,
            TransientCompressionSignalKind::DeviceStore => Self::DeviceStore,
        }
    }
}

impl From<CompressionSignalKindTag> for TransientCompressionSignalKind {
    fn from(kind: CompressionSignalKindTag) -> Self {
        match kind {
            CompressionSignalKindTag::Voltage => Self::Voltage,
            CompressionSignalKindTag::BranchCurrent => Self::BranchCurrent,
            CompressionSignalKindTag::DeviceObservable => Self::DeviceObservable,
            CompressionSignalKindTag::DeviceStore => Self::DeviceStore,
        }
    }
}

//=============================================================================
// Noise
//=============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NoisePayload {
    /// Every mechanism identity the device models export, independent of
    /// whether it is active at this bias.
    pub contribution_catalog: Vec<NoiseSourceIdentityDocument>,
    /// Instances whose model was compiled without noise schedules. They are
    /// distinguishable from devices the deck does not contain.
    pub mechanisms_unavailable: Vec<String>,
    /// Per-mechanism contribution spectra aligned with the frequency axis.
    pub contributions: Vec<NoiseContributionSeries>,
}

impl NoisePayload {
    fn validate(&self) -> Result<(), ResultDocumentError> {
        for identity in &self.contribution_catalog {
            super::require_name("noise catalog device", &identity.device)?;
        }
        for name in &self.mechanisms_unavailable {
            super::require_name("noise mechanism-unavailable device", name)?;
        }
        for contribution in &self.contributions {
            super::require_name("noise contribution device", &contribution.identity.device)?;
            for value in contribution
                .output_contribution
                .iter()
                .chain(&contribution.input_contribution)
                .chain(&contribution.percentage)
            {
                finite_optional("noise contribution", *value)?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NoiseSourceIdentityDocument {
    pub device: String,
    /// `None` denotes a model that exposes only a whole-device contribution.
    pub mechanism: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NoiseContributionSeries {
    pub identity: NoiseSourceIdentityDocument,
    pub mechanism_kind: NoiseMechanismTag,
    /// Output-referred spectral density in V^2/Hz at each frequency.
    pub output_contribution: Vec<Option<f64>>,
    /// Input-referred spectral density in V^2/Hz at each frequency.
    pub input_contribution: Vec<Option<f64>>,
    /// Share of the total output noise, in percent, at each frequency.
    pub percentage: Vec<Option<f64>>,
}

impl NoiseContributionSeries {
    fn value_count(&self) -> usize {
        self.output_contribution
            .len()
            .saturating_add(self.input_contribution.len())
            .saturating_add(self.percentage.len())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NoiseMechanismTag {
    Thermal,
    Shot,
    Flicker,
    Burst,
    White,
    Table,
    Bsim4Flicker,
    Bsim3Flicker,
    Bsim4CorrelatedThermal,
    Spectral,
}

impl From<NoiseSourceType> for NoiseMechanismTag {
    fn from(kind: NoiseSourceType) -> Self {
        match kind {
            NoiseSourceType::Thermal => Self::Thermal,
            NoiseSourceType::Shot => Self::Shot,
            NoiseSourceType::Flicker => Self::Flicker,
            NoiseSourceType::Burst => Self::Burst,
            NoiseSourceType::White => Self::White,
            NoiseSourceType::Table => Self::Table,
            NoiseSourceType::Bsim4Flicker => Self::Bsim4Flicker,
            NoiseSourceType::Bsim3Flicker => Self::Bsim3Flicker,
            NoiseSourceType::Bsim4CorrelatedThermal => Self::Bsim4CorrelatedThermal,
            NoiseSourceType::Spectral => Self::Spectral,
        }
    }
}

impl From<NoiseMechanismTag> for NoiseSourceType {
    fn from(kind: NoiseMechanismTag) -> Self {
        match kind {
            NoiseMechanismTag::Thermal => Self::Thermal,
            NoiseMechanismTag::Shot => Self::Shot,
            NoiseMechanismTag::Flicker => Self::Flicker,
            NoiseMechanismTag::Burst => Self::Burst,
            NoiseMechanismTag::White => Self::White,
            NoiseMechanismTag::Table => Self::Table,
            NoiseMechanismTag::Bsim4Flicker => Self::Bsim4Flicker,
            NoiseMechanismTag::Bsim3Flicker => Self::Bsim3Flicker,
            NoiseMechanismTag::Bsim4CorrelatedThermal => Self::Bsim4CorrelatedThermal,
            NoiseMechanismTag::Spectral => Self::Spectral,
        }
    }
}

//=============================================================================
// S-parameters and port noise
//=============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SParameterPayload {
    /// Analysis reference impedance in ohms.
    pub reference_impedance: f64,
    pub ports: Vec<PortDocument>,
    /// Angular frequency in rad/s at each analyzed point, exactly as the
    /// S-matrix retained it.
    pub angular_frequencies: Vec<f64>,
}

impl SParameterPayload {
    fn validate(&self) -> Result<(), ResultDocumentError> {
        finite("S-parameter reference impedance", self.reference_impedance)?;
        finite_slice("S-parameter angular frequency", &self.angular_frequencies)?;
        for port in &self.ports {
            super::require_name("S-parameter port node", &port.node_positive)?;
            super::require_name("S-parameter port reference node", &port.node_negative)?;
            finite("S-parameter port impedance", port.reference_impedance)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PortDocument {
    /// One-based port number.
    pub number: usize,
    pub node_positive: String,
    pub node_negative: String,
    pub reference_impedance: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PortNoisePayload {
    /// Dimension of the Hermitian current-noise covariance matrix.
    pub port_count: usize,
    /// Circuit temperature the covariance and every figure derived from it
    /// were evaluated at, in kelvin.
    ///
    /// Port noise is meaningless without it: the same network reports a
    /// different covariance at 27 °C and at 85 °C, and a consumer cannot
    /// renormalize or compare two sweeps it cannot date.
    pub reference_temperature_kelvin: f64,
    /// Convention the published covariance follows.
    pub covariance_normalization: PortNoiseCovarianceNormalization,
    /// `4kT` at [`Self::reference_temperature_kelvin`], in joule.
    ///
    /// The thermal reference a consumer divides an absolute covariance by to
    /// obtain the dimensionless normalized correlation matrix. It is published
    /// rather than left to be recomputed, so a reader never has to guess which
    /// Boltzmann constant or which temperature the producer used.
    pub thermal_normalization_joule: f64,
    /// Standard two-port noise parameters, one entry per swept frequency, in
    /// the document axis's order.
    ///
    /// Empty for any port count other than two: `Rn`, `F`, `Fmin` and `Sopt`
    /// are two-port quantities, and deriving them from a sub-matrix of a
    /// larger network would describe a different device.
    #[serde(default)]
    pub two_port: Vec<TwoPortNoiseEntry>,
}

/// How the published current-noise covariance is scaled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PortNoiseCovarianceNormalization {
    /// Absolute one-sided current spectral densities, in A²/Hz, exactly as the
    /// port-noise solve produced them. Nothing has been divided out.
    AmpereSquaredPerHertz,
}

/// The standard two-port noise parameters at one frequency.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TwoPortNoiseEntry {
    /// Frequency in hertz, matching the document's axis coordinate.
    pub frequency: f64,
    /// Equivalent noise resistance, in ohm.
    pub noise_resistance_ohm: f64,
    /// Noise factor at port 1's reference impedance, linear rather than dB.
    pub noise_factor: f64,
    /// Minimum noise factor over all source admittances, linear rather than
    /// dB.
    pub minimum_noise_factor: f64,
    /// Source reflection coefficient that achieves the minimum noise factor.
    pub optimum_source_reflection: ComplexSample,
}

impl PortNoisePayload {
    fn validate(&self) -> Result<(), ResultDocumentError> {
        finite(
            "port-noise reference temperature",
            self.reference_temperature_kelvin,
        )?;
        if self.reference_temperature_kelvin <= 0.0 {
            return Err(ResultDocumentError::Malformed {
                location: "port-noise payload",
                detail: format!(
                    "reference temperature {} K is not a physical noise temperature",
                    self.reference_temperature_kelvin
                ),
            });
        }
        finite(
            "port-noise thermal normalization",
            self.thermal_normalization_joule,
        )?;
        if !self.two_port.is_empty() && self.port_count != 2 {
            return Err(ResultDocumentError::Malformed {
                location: "port-noise payload",
                detail: format!(
                    "two-port noise parameters are published for a {}-port network",
                    self.port_count
                ),
            });
        }
        for entry in &self.two_port {
            finite("two-port noise frequency", entry.frequency)?;
            finite("two-port noise resistance", entry.noise_resistance_ohm)?;
            finite("two-port noise factor", entry.noise_factor)?;
            finite("two-port minimum noise factor", entry.minimum_noise_factor)?;
            finite(
                "two-port optimum source reflection",
                entry.optimum_source_reflection.real,
            )?;
            finite(
                "two-port optimum source reflection",
                entry.optimum_source_reflection.imaginary,
            )?;
        }
        Ok(())
    }
}

//=============================================================================
// Distortion
//=============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DistortionPayload {
    /// `None` for harmonic mode; otherwise the fixed `F2/F1_start` ratio.
    pub f2_over_f1: Option<f64>,
    /// One entry per computed Volterra product, in authored order.
    pub products: Vec<DistortionProductSeries>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DistortionProductSeries {
    pub product: DistortionProductTag,
    /// Volterra order, redundant with `product` and checked on decode.
    pub order: usize,
    /// Physical product frequency at each swept F1 point.
    pub frequencies: Vec<f64>,
}

/// Wire spelling of one `.DISTO` spectral product.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DistortionProductTag {
    /// `2*F1`.
    SecondHarmonic,
    /// `3*F1`.
    ThirdHarmonic,
    /// `F1+F2`.
    Sum,
    /// `F1-F2`.
    Difference,
    /// `2*F1-F2`.
    ThirdOrderDifference,
    /// `2*F2`.
    SecondHarmonicF2,
    /// `abs(2*F2-F1)`, including a real DC contribution at zero.
    ThirdOrderDifferenceF2,
}

impl DistortionProductTag {
    /// Stable SPICE-oriented product label (`2f1`, `3f1`, `f1+f2`, `f1-f2`,
    /// `2f1-f2`, `2f2`, `2f2-f1`).
    pub const fn label(self) -> &'static str {
        self.to_core().label()
    }

    /// Volterra order of this product.
    pub const fn order(self) -> usize {
        self.to_core().order()
    }

    /// The core spectral-product identity this tag names.
    pub const fn to_core(self) -> DistortionProduct {
        match self {
            Self::SecondHarmonic => DistortionProduct::SecondHarmonic,
            Self::ThirdHarmonic => DistortionProduct::ThirdHarmonic,
            Self::Sum => DistortionProduct::Sum,
            Self::Difference => DistortionProduct::Difference,
            Self::ThirdOrderDifference => DistortionProduct::ThirdOrderDifference,
            Self::SecondHarmonicF2 => DistortionProduct::SecondHarmonicF2,
            Self::ThirdOrderDifferenceF2 => DistortionProduct::ThirdOrderDifferenceF2,
        }
    }
}

impl From<DistortionProduct> for DistortionProductTag {
    fn from(product: DistortionProduct) -> Self {
        match product {
            DistortionProduct::SecondHarmonic => Self::SecondHarmonic,
            DistortionProduct::ThirdHarmonic => Self::ThirdHarmonic,
            DistortionProduct::Sum => Self::Sum,
            DistortionProduct::Difference => Self::Difference,
            DistortionProduct::ThirdOrderDifference => Self::ThirdOrderDifference,
            DistortionProduct::SecondHarmonicF2 => Self::SecondHarmonicF2,
            DistortionProduct::ThirdOrderDifferenceF2 => Self::ThirdOrderDifferenceF2,
        }
    }
}

impl From<DistortionProductTag> for DistortionProduct {
    fn from(product: DistortionProductTag) -> Self {
        product.to_core()
    }
}

/// Which first-order tone a distortion fundamental response belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DistortionTone {
    F1,
    F2,
}

//=============================================================================
// Transfer function, stability, sensitivity, pole-zero
//=============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TransferFunctionPayload {
    /// Authored output variable, for example `V(out)`.
    pub output: String,
    /// Authored input source, for example `Vin`.
    pub input: String,
}

impl TransferFunctionPayload {
    fn validate(&self) -> Result<(), ResultDocumentError> {
        super::require_name("transfer-function output", &self.output)?;
        super::require_name("transfer-function input", &self.input)
    }
}

//=============================================================================
// DC mismatch
//=============================================================================

/// One statistical variable's contribution to a `.DCMATCH` output variance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DcMatchContributorDocument {
    /// Instance that owns the variable, or the design for a process variable.
    pub instance: String,
    /// Canonical statistical parameter name.
    pub parameter: String,
    /// `process` or `mismatch`.
    #[serde(with = "super::wire::dc_match_scope")]
    pub scope: DcMatchScope,
    /// Standard deviation of the parameter itself.
    pub sigma_parameter: f64,
    /// `d(output)/d(parameter)` at the nominal operating point.
    pub sensitivity: f64,
    /// Signed output displacement one standard deviation produces.
    pub contribution: f64,
    /// This contributor's Euler allocation of the total output variance.
    /// Signed: a variable whose correlated partner cancels it carries a
    /// negative share, and the shares still sum to one.
    pub share: f64,
}

/// A `.DCMATCH` result: the output's DC spread and who owns it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DcMatchPayload {
    /// Authored output probe, for example `V(out,in)`.
    pub output: String,
    /// The output with every statistical variable at its nominal value.
    pub nominal_value: f64,
    /// The multiple of sigma the card asked to be quoted.
    pub sigma_multiplier: f64,
    /// Total output standard deviation, before the multiplier.
    pub sigma_total: f64,
    /// The mismatch scope's part of `sigma_total`.
    pub sigma_mismatch: f64,
    /// The process scope's part of `sigma_total`.
    pub sigma_process: f64,
    /// Contributors the card retained, largest share first by magnitude.
    pub contributors: Vec<DcMatchContributorDocument>,
    /// How many contributors were evaluated, including any the card's
    /// `CONTRIBUTORS` and `THRESHOLD` limits dropped. A reader can tell a
    /// short list that is the whole truth from one that was trimmed.
    pub evaluated_contributors: usize,
    /// How many `correlate` statements of the design's `statistics` block
    /// entered the mismatch variance, and how many entered the process
    /// variance. Zero means that scope was summed as independent variables.
    #[serde(default)]
    pub applied_correlations_mismatch: usize,
    #[serde(default)]
    pub applied_correlations_process: usize,
}

impl DcMatchPayload {
    fn validate(&self) -> Result<(), ResultDocumentError> {
        super::require_name("DC mismatch output", &self.output)?;
        finite("DC mismatch nominal value", self.nominal_value)?;
        finite("DC mismatch sigma multiplier", self.sigma_multiplier)?;
        finite("DC mismatch total sigma", self.sigma_total)?;
        finite("DC mismatch scope sigma", self.sigma_mismatch)?;
        finite("DC mismatch scope sigma", self.sigma_process)?;
        if self.contributors.len() > self.evaluated_contributors {
            return Err(ResultDocumentError::Malformed {
                location: "DC mismatch payload",
                detail: format!(
                    "{} retained contributor(s) cannot exceed the {} evaluated",
                    self.contributors.len(),
                    self.evaluated_contributors
                ),
            });
        }
        for contributor in &self.contributors {
            super::require_name("DC mismatch contributor instance", &contributor.instance)?;
            super::require_name("DC mismatch contributor parameter", &contributor.parameter)?;
            finite("DC mismatch contributor sigma", contributor.sigma_parameter)?;
            finite(
                "DC mismatch contributor sensitivity",
                contributor.sensitivity,
            )?;
            finite(
                "DC mismatch contributor contribution",
                contributor.contribution,
            )?;
            finite("DC mismatch contributor share", contributor.share)?;
        }
        Ok(())
    }
}

//=============================================================================
// AC mismatch
//=============================================================================

/// One statistical variable's displacement of an `.ACMATCH` output's AC
/// response, at every point of the document's frequency axis.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AcMatchContributorDocument {
    /// Instance that owns the variable, or the design for a process variable.
    pub instance: String,
    /// Canonical statistical parameter name.
    pub parameter: String,
    /// `process` or `mismatch`.
    #[serde(with = "super::wire::dc_match_scope")]
    pub scope: DcMatchScope,
    /// Standard deviation of the parameter itself.
    pub sigma_parameter: f64,
    /// The complex response displacement one standard deviation produces,
    /// one per frequency.
    pub contributions: Vec<ComplexSample>,
    /// This contributor's Euler allocation of the deviation variance, one per
    /// frequency. Signed, as `.DCMATCH`'s shares are.
    pub shares: Vec<f64>,
}

/// An `.ACMATCH` result's ranked contributors. The nominal response and the
/// three spreads are the document's signals on its frequency axis.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AcMatchPayload {
    /// Authored output probe, for example `V(out,in)`.
    pub output: String,
    /// The multiple of sigma the card asked to be quoted.
    pub sigma_multiplier: f64,
    /// Contributors the card retained, largest peak share first.
    pub contributors: Vec<AcMatchContributorDocument>,
    /// How many contributors were evaluated, including any the card's
    /// limits dropped.
    pub evaluated_contributors: usize,
    /// `correlate` statements that entered the mismatch and the process
    /// variance. Zero means that scope was summed as independent variables.
    pub applied_correlations_mismatch: usize,
    pub applied_correlations_process: usize,
}

impl AcMatchPayload {
    fn validate(&self) -> Result<(), ResultDocumentError> {
        super::require_name("AC mismatch output", &self.output)?;
        finite("AC mismatch sigma multiplier", self.sigma_multiplier)?;
        if self.contributors.len() > self.evaluated_contributors {
            return Err(ResultDocumentError::Malformed {
                location: "AC mismatch payload",
                detail: format!(
                    "{} retained contributor(s) cannot exceed the {} evaluated",
                    self.contributors.len(),
                    self.evaluated_contributors
                ),
            });
        }
        for contributor in &self.contributors {
            super::require_name("AC mismatch contributor instance", &contributor.instance)?;
            super::require_name("AC mismatch contributor parameter", &contributor.parameter)?;
            finite("AC mismatch contributor sigma", contributor.sigma_parameter)?;
            for sample in &contributor.contributions {
                finite("AC mismatch contribution", sample.real)?;
                finite("AC mismatch contribution", sample.imaginary)?;
            }
            for &share in &contributor.shares {
                finite("AC mismatch contributor share", share)?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StabilityPayload {
    /// Same-bias natural modes in rad/s; missing legacy evidence stays explicit.
    #[serde(
        default,
        skip_serializing_if = "crate::analysis::stb::CircuitPoleEvidence::is_not_computed"
    )]
    pub circuit_poles: crate::analysis::stb::CircuitPoleEvidence,
    /// Whether the loop-gain projection completed.
    pub success: bool,
    pub warnings: Vec<String>,
    /// Nyquist contour, retained separately because it is optional and carries
    /// its own frequency for each sample. Retained samples form an ordered
    /// subset of the Bode grid and agree with any retained complex loop gain.
    pub nyquist: Vec<NyquistSample>,
}

impl StabilityPayload {
    fn validate(
        &self,
        limits: &crate::ResourceLimits,
        abort: &dyn crate::AbortSignal,
    ) -> Result<(), ResultDocumentError> {
        super::check_abort(abort)?;
        if let Some(certificate) = self
            .circuit_poles
            .spectrum()
            .and_then(|spectrum| spectrum.evidence.certificate())
        {
            crate::ResourceLimitError::ensure(
                crate::ResourceKind::MatrixUnknowns,
                certificate.problem_order,
                limits.max_matrix_unknowns,
            )
            .map_err(ResultDocumentError::ResourceLimit)?;
        }
        let diagnostic_bytes = self
            .warnings
            .iter()
            .fold(self.circuit_poles.diagnostic_bytes(), |total, warning| {
                total.saturating_add(warning.len())
            });
        crate::ResourceLimitError::ensure(
            crate::ResourceKind::ExternalDataBytes,
            diagnostic_bytes,
            limits.max_external_data_bytes,
        )
        .map_err(ResultDocumentError::ResourceLimit)?;
        self.circuit_poles
            .validate_with_abort(limits, abort)
            .map_err(|error| match error {
                crate::analysis::stb::StbAnalysisError::Aborted => ResultDocumentError::Aborted,
                error => ResultDocumentError::Malformed {
                    location: "stability circuit poles",
                    detail: error.to_string(),
                },
            })?;
        for sample in &self.nyquist {
            super::check_abort(abort)?;
            finite("Nyquist frequency", sample.frequency)?;
            finite("Nyquist real part", sample.real)?;
            finite("Nyquist imaginary part", sample.imaginary)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NyquistSample {
    pub frequency: f64,
    pub real: f64,
    pub imaginary: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SensitivityPayload {
    /// Authored output variable.
    pub output: String,
    /// Per-parameter derivatives of a DC `.SENS` card. Empty for an AC card.
    pub entries: Vec<SensitivityEntry>,
    /// Per-parameter complex derivative traces of a `.SENS ... AC` card, each
    /// sampled on the document's frequency axis. Empty for a DC card.
    ///
    /// A DC derivative is one number per parameter and an AC derivative is a
    /// complex trace per parameter. Flattening one onto the other would either
    /// discard the frequency dependence or claim a DC study has a spectrum, so
    /// the two shapes are carried side by side and exactly one is populated.
    #[serde(default)]
    pub ac_entries: Vec<AcSensitivityEntry>,
}

fn validate_sensitivity_value<T>(
    location: &'static str,
    value: SensitivityValue<T>,
    validate: impl FnOnce(T) -> Result<(), ResultDocumentError>,
) -> Result<(), ResultDocumentError> {
    match value {
        SensitivityValue::Available(value) => validate(value),
        SensitivityValue::Unavailable {
            unavailable: SensitivityUnavailability::InvalidInput,
        } => Err(ResultDocumentError::Malformed {
            location,
            detail: "sensitivity input is invalid".to_owned(),
        }),
        SensitivityValue::Unavailable { .. } => Ok(()),
    }
}

impl SensitivityPayload {
    fn validate(&self) -> Result<(), ResultDocumentError> {
        super::require_name("sensitivity output", &self.output)?;
        if !self.entries.is_empty() && !self.ac_entries.is_empty() {
            return Err(ResultDocumentError::Malformed {
                location: "sensitivity payload",
                detail: "a .SENS card is either a DC study or an AC study, never both".to_owned(),
            });
        }
        for entry in &self.entries {
            super::require_name("sensitivity vector name", &entry.vector_name)?;
            super::require_name("sensitivity element", &entry.element)?;
            finite("sensitivity nominal value", entry.nominal_value)?;
            finite("absolute sensitivity", entry.absolute)?;
            validate_sensitivity_value("normalized sensitivity", entry.normalized, |value| {
                finite("normalized sensitivity", value)
            })?;
        }
        for entry in &self.ac_entries {
            super::require_name("AC sensitivity vector name", &entry.vector_name)?;
            super::require_name("AC sensitivity element", &entry.element)?;
            finite("AC sensitivity nominal value", entry.nominal_value)?;
            if entry.absolute.len() != entry.normalized.len()
                || entry.absolute.len() != entry.magnitude.len()
                || entry.absolute.len() != entry.phase.len()
            {
                return Err(ResultDocumentError::Malformed {
                    location: "sensitivity payload",
                    detail: format!(
                        "AC sensitivity trace '{}' has traces of unequal length",
                        entry.vector_name
                    ),
                });
            }
            for value in entry.magnitude.iter().chain(&entry.phase) {
                validate_sensitivity_value("AC sensitivity derivative", *value, |value| {
                    finite("AC sensitivity derivative", value)
                })?;
            }
            for sample in &entry.normalized {
                validate_sensitivity_value("normalized AC sensitivity", *sample, |sample| {
                    finite("AC sensitivity derivative", sample.real)?;
                    finite("AC sensitivity derivative", sample.imaginary)
                })?;
            }
            for sample in &entry.absolute {
                finite("AC sensitivity derivative", sample.real)?;
                finite("AC sensitivity derivative", sample.imaginary)?;
            }
        }
        Ok(())
    }
}

/// One parameter's complex derivative trace from a `.SENS ... AC` card.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AcSensitivityEntry {
    /// Stable SPICE-compatible vector name (`R1`, `M1_W`, `MOD:VTO`).
    pub vector_name: String,
    pub element: String,
    pub element_kind: SensitivityElementTag,
    pub parameter: String,
    pub nominal_value: f64,
    /// `d(output)/d(parameter)` at every frequency of the document's axis.
    pub absolute: Vec<ComplexSample>,
    /// `(parameter / output) * d(output)/d(parameter)`.
    pub normalized: Vec<SensitivityValue<ComplexSample>>,
    /// Derivative of the output magnitude.
    pub magnitude: Vec<SensitivityValue<f64>>,
    /// Derivative of the output phase, in radians.
    pub phase: Vec<SensitivityValue<f64>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SensitivityEntry {
    /// Stable SPICE-compatible vector name (`R1`, `M1_W`, `MOD:VTO`).
    pub vector_name: String,
    pub element: String,
    pub element_kind: SensitivityElementTag,
    pub parameter: String,
    pub nominal_value: f64,
    /// `d(output)/d(parameter)`.
    pub absolute: f64,
    /// `(parameter/output) * d(output)/d(parameter)`.
    pub normalized: SensitivityValue<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SensitivityElementTag {
    Resistor,
    Capacitor,
    Inductor,
    VoltageSource,
    CurrentSource,
    Transconductance,
    Transresistance,
    Diode,
    Bjt,
    Mosfet,
    Jfet,
    Mesfet,
    BehavioralSource,
    Switch,
    TransmissionLine,
    Coupling,
    Xspice,
    Model,
    /// A netlist `.PARAM` or model-card value the derivative was taken with
    /// respect to, rather than a device instance parameter.
    ///
    /// A parameter can drive several elements at once, so the derivative is
    /// attributed to the parameter itself; naming one of the elements it
    /// happens to reach would claim a device sensitivity the study did not
    /// compute.
    Parameter,
    Other,
}

impl From<ElementType> for SensitivityElementTag {
    fn from(kind: ElementType) -> Self {
        match kind {
            ElementType::Resistor => Self::Resistor,
            ElementType::Capacitor => Self::Capacitor,
            ElementType::Inductor => Self::Inductor,
            ElementType::VoltageSource => Self::VoltageSource,
            ElementType::CurrentSource => Self::CurrentSource,
            ElementType::Transconductance => Self::Transconductance,
            ElementType::Transresistance => Self::Transresistance,
            ElementType::Diode => Self::Diode,
            ElementType::Bjt => Self::Bjt,
            ElementType::Mosfet => Self::Mosfet,
            ElementType::Jfet => Self::Jfet,
            ElementType::Mesfet => Self::Mesfet,
            ElementType::BehavioralSource => Self::BehavioralSource,
            ElementType::Switch => Self::Switch,
            ElementType::TransmissionLine => Self::TransmissionLine,
            ElementType::Coupling => Self::Coupling,
            ElementType::Xspice => Self::Xspice,
            ElementType::Model => Self::Model,
            ElementType::DesignParameter => Self::Parameter,
            ElementType::Other => Self::Other,
        }
    }
}

impl From<SensitivityElementTag> for ElementType {
    /// Recover the target kind a published sensitivity entry names.
    ///
    /// A parameter sensitivity names the design-parameter namespace rather
    /// than a device: a `.PARAM` may drive several elements at once, so
    /// mapping it onto one element kind would attribute the derivative to a
    /// device the study never differentiated.
    fn from(kind: SensitivityElementTag) -> Self {
        match kind {
            SensitivityElementTag::Parameter => Self::DesignParameter,
            SensitivityElementTag::Resistor => Self::Resistor,
            SensitivityElementTag::Capacitor => Self::Capacitor,
            SensitivityElementTag::Inductor => Self::Inductor,
            SensitivityElementTag::VoltageSource => Self::VoltageSource,
            SensitivityElementTag::CurrentSource => Self::CurrentSource,
            SensitivityElementTag::Transconductance => Self::Transconductance,
            SensitivityElementTag::Transresistance => Self::Transresistance,
            SensitivityElementTag::Diode => Self::Diode,
            SensitivityElementTag::Bjt => Self::Bjt,
            SensitivityElementTag::Mosfet => Self::Mosfet,
            SensitivityElementTag::Jfet => Self::Jfet,
            SensitivityElementTag::Mesfet => Self::Mesfet,
            SensitivityElementTag::BehavioralSource => Self::BehavioralSource,
            SensitivityElementTag::Switch => Self::Switch,
            SensitivityElementTag::TransmissionLine => Self::TransmissionLine,
            SensitivityElementTag::Coupling => Self::Coupling,
            SensitivityElementTag::Xspice => Self::Xspice,
            SensitivityElementTag::Model => Self::Model,
            SensitivityElementTag::Other => Self::Other,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PoleZeroPayload {
    pub input: String,
    pub output: String,
    /// Angular frequency for both root vectors. Always present in a valid document.
    #[serde(
        default,
        with = "super::wire::optional_signal_unit",
        skip_serializing_if = "Option::is_none"
    )]
    pub root_unit: Option<SignalUnit>,
    /// Unit of both gains. Always present in a valid document.
    #[serde(
        default,
        with = "super::wire::optional_signal_unit",
        skip_serializing_if = "Option::is_none"
    )]
    pub gain_unit: Option<SignalUnit>,
    pub poles: Vec<ComplexSample>,
    pub zeros: Vec<ComplexSample>,
    pub pole_evidence: RootSetEvidenceDocument,
    pub zero_evidence: RootSetEvidenceDocument,
    /// `H(0)`, when the transfer function has a finite DC value.
    pub dc_gain: Option<f64>,
    /// `H(inf)`, when it is finite.
    pub high_frequency_gain: Option<f64>,
}

impl PoleZeroPayload {
    fn validate(&self) -> Result<(), ResultDocumentError> {
        if self
            .root_unit
            .as_ref()
            .is_some_and(|unit| unit != &SignalUnit::RadianPerSecond)
            || self.gain_unit.as_ref().is_some_and(|unit| {
                !matches!(
                    unit,
                    SignalUnit::Ohm | SignalUnit::Dimensionless | SignalUnit::Unspecified
                )
            })
        {
            return Err(ResultDocumentError::Malformed {
                location: "pole-zero units",
                detail: "roots must use rad/s; voltage/current or voltage/voltage gains use ohms or dimensionless units".into(),
            });
        }
        super::require_name("pole-zero input", &self.input)?;
        super::require_name("pole-zero output", &self.output)?;
        for root in self.poles.iter().chain(&self.zeros) {
            finite("pole-zero root real part", root.real)?;
            finite("pole-zero root imaginary part", root.imaginary)?;
        }
        finite_optional("pole-zero DC gain", self.dc_gain)?;
        finite_optional("pole-zero high-frequency gain", self.high_frequency_gain)?;
        let poles = self.pole_evidence.validate("pole")?;
        let zeros = self.zero_evidence.validate("zero")?;
        let pole_roots = complex_roots(&self.poles);
        let zero_roots = complex_roots(&self.zeros);
        if !poles.is_consistent_with(&pole_roots) || !zeros.is_consistent_with(&zero_roots) {
            return Err(ResultDocumentError::Malformed {
                location: "pole-zero evidence",
                detail: "root-set evidence disagrees with the retained root vector".to_owned(),
            });
        }
        Ok(())
    }

    /// Rebuild the core evidence for [`Self::poles`]; `None` when its
    /// certificate fails its own validity contract.
    pub fn to_pole_evidence(&self) -> Option<RootSetEvidence> {
        self.pole_evidence.to_core()
    }

    /// Rebuild the core evidence for [`Self::zeros`]; `None` when its
    /// certificate fails its own validity contract.
    pub fn to_zero_evidence(&self) -> Option<RootSetEvidence> {
        self.zero_evidence.to_core()
    }
}

fn complex_roots(samples: &[ComplexSample]) -> Vec<num_complex::Complex64> {
    samples
        .iter()
        .map(|sample| num_complex::Complex64::new(sample.real, sample.imaginary))
        .collect()
}

/// Completeness and numerical evidence for a retained root vector.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "evidence", rename_all = "kebab-case")]
pub enum RootSetEvidenceDocument {
    /// The quantity was not requested by the analysis configuration.
    NotRequested,
    /// The calculation proved there are no finite roots.
    QualifiedEmpty {
        certificate: SpectrumCertificateDocument,
    },
    /// Every root belongs to a complete, strictly qualified spectrum.
    Qualified {
        certificate: SpectrumCertificateDocument,
    },
    /// Complete and usable, but the residual exceeds the strict threshold.
    Approximate {
        certificate: SpectrumCertificateDocument,
    },
}

impl RootSetEvidenceDocument {
    fn validate(&self, role: &'static str) -> Result<RootSetEvidence, ResultDocumentError> {
        if let Self::QualifiedEmpty { certificate }
        | Self::Qualified { certificate }
        | Self::Approximate { certificate } = self
        {
            finite("root-set backward error", certificate.max_backward_error)?;
            finite(
                "root-set qualification tolerance",
                certificate.qualification_tolerance,
            )?;
        }
        self.to_core()
            .ok_or_else(|| ResultDocumentError::Malformed {
                location: "root-set certificate",
                detail: format!("{role} spectrum certificate fails its own validity contract"),
            })
    }

    fn to_core(&self) -> Option<RootSetEvidence> {
        Some(match self {
            Self::NotRequested => RootSetEvidence::NotRequested,
            Self::QualifiedEmpty { certificate } => RootSetEvidence::QualifiedEmpty {
                certificate: certificate.to_core()?,
            },
            Self::Qualified { certificate } => RootSetEvidence::Qualified {
                certificate: certificate.to_core()?,
            },
            Self::Approximate { certificate } => RootSetEvidence::Approximate {
                certificate: certificate.to_core()?,
            },
        })
    }
}

impl From<&RootSetEvidence> for RootSetEvidenceDocument {
    fn from(evidence: &RootSetEvidence) -> Self {
        match evidence {
            RootSetEvidence::NotRequested => Self::NotRequested,
            RootSetEvidence::QualifiedEmpty { certificate } => Self::QualifiedEmpty {
                certificate: SpectrumCertificateDocument::from(*certificate),
            },
            RootSetEvidence::Qualified { certificate } => Self::Qualified {
                certificate: SpectrumCertificateDocument::from(*certificate),
            },
            RootSetEvidence::Approximate { certificate } => Self::Approximate {
                certificate: SpectrumCertificateDocument::from(*certificate),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SpectrumCertificateDocument {
    pub problem_order: usize,
    pub infinite_count: usize,
    pub max_backward_error: f64,
    pub qualification_tolerance: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asymptotically_stable: Option<bool>,
}

impl SpectrumCertificateDocument {
    /// Rebuild the core certificate, or `None` when the retained numbers do
    /// not satisfy its validity contract.
    pub fn to_core(self) -> Option<SpectrumCertificate> {
        let mut certificate = SpectrumCertificate::new(
            self.problem_order,
            self.infinite_count,
            self.max_backward_error,
            self.qualification_tolerance,
        )?;
        certificate.asymptotically_stable = self.asymptotically_stable;
        certificate.is_valid().then_some(certificate)
    }
}

impl From<SpectrumCertificate> for SpectrumCertificateDocument {
    fn from(certificate: SpectrumCertificate) -> Self {
        Self {
            problem_order: certificate.problem_order,
            infinite_count: certificate.infinite_count,
            max_backward_error: certificate.max_backward_error,
            qualification_tolerance: certificate.qualification_tolerance,
            asymptotically_stable: certificate.asymptotically_stable,
        }
    }
}

//=============================================================================
// Fourier and FFT
//=============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FourierPayload {
    /// Authored output the harmonic series was taken from.
    pub output: String,
}

impl FourierPayload {
    fn validate(&self) -> Result<(), ResultDocumentError> {
        super::require_name("Fourier output", &self.output)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FftPayload {
    /// Whether the spectrum is complete. Always present in a valid document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<crate::engine::TransientFftStatus>,
    /// Authored probe or braced expression.
    pub source: FftSourceDocument,
    /// Display spelling of the resolved scalar column.
    pub output_name: String,
    /// Physical quantity class declared by the transient post-process.
    pub physical_type: String,
    /// Inclusive beginning of the sampled record, in seconds.
    pub start_time: f64,
    /// Exclusive end of the sampled record, in seconds.
    pub stop_time: f64,
    /// Uniform sample spacing in seconds.
    pub sample_interval: f64,
    /// Requested transform length, retained even when history is incomplete.
    pub sample_count: usize,
    /// Whether the solver was configured to land on each requested sample time.
    pub accurate_sampling: bool,
    pub coefficient_format: FftCoefficientFormatTag,
    pub compatibility_mode: FftCompatibilityModeTag,
    pub window: FftWindowTag,
    /// Canonical source spelling of the window retained by the parser.
    pub window_name: String,
    /// HSPICE-compatible `ALFA` value.
    pub alpha: f64,
    /// Mean window coefficient used for coherent-gain compensation.
    pub coherent_gain: f64,
    /// DFT bin width in hertz.
    pub frequency_resolution: f64,
    pub fundamental_bin: usize,
    pub minimum_metric_bin: usize,
    pub maximum_metric_bin: usize,
    /// Xyce `FFTOUT=1` figures and the ranked harmonic list.
    pub metrics: Option<FftMetricsDocument>,
}

impl FftPayload {
    fn validate(&self) -> Result<(), ResultDocumentError> {
        if let Some(status) = self.status {
            status
                .validate_history(self.start_time, self.stop_time, self.sample_count)
                .map_err(|detail| ResultDocumentError::Malformed {
                    location: "FFT status",
                    detail,
                })?;
            if !status.is_complete() && self.metrics.is_some() {
                return Err(ResultDocumentError::Malformed {
                    location: "FFT status",
                    detail: "an incomplete spectrum cannot carry computed metrics".into(),
                });
            }
        }
        super::require_name("FFT output name", &self.output_name)?;
        super::require_name("FFT physical type", &self.physical_type)?;
        super::require_name("FFT window name", &self.window_name)?;
        finite("FFT start time", self.start_time)?;
        finite("FFT stop time", self.stop_time)?;
        finite("FFT sample interval", self.sample_interval)?;
        finite("FFT alpha", self.alpha)?;
        finite("FFT coherent gain", self.coherent_gain)?;
        finite("FFT frequency resolution", self.frequency_resolution)?;
        if self.stop_time <= self.start_time {
            return Err(ResultDocumentError::Malformed {
                location: "FFT record window",
                detail: "the sampled record must end after it starts".to_owned(),
            });
        }
        if self.minimum_metric_bin > self.maximum_metric_bin {
            return Err(ResultDocumentError::Malformed {
                location: "FFT metric bins",
                detail: "the lower metric bin cannot exceed the upper metric bin".to_owned(),
            });
        }
        if let Some(metrics) = &self.metrics {
            metrics.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum FftSourceDocument {
    /// A canonical probe such as `V(OUT)` or `I(V1)`.
    Probe { text: String },
    /// A braced expression evaluated at each transient sample.
    Expression { text: String },
}

impl From<&FftOutput> for FftSourceDocument {
    fn from(output: &FftOutput) -> Self {
        match output {
            FftOutput::Probe(text) => Self::Probe { text: text.clone() },
            FftOutput::Expression(text) => Self::Expression { text: text.clone() },
        }
    }
}

impl From<FftSourceDocument> for FftOutput {
    fn from(source: FftSourceDocument) -> Self {
        match source {
            FftSourceDocument::Probe { text } => Self::Probe(text),
            FftSourceDocument::Expression { text } => Self::Expression(text),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FftCoefficientFormatTag {
    Normalized,
    Unnormalized,
}

impl From<FftFormat> for FftCoefficientFormatTag {
    fn from(format: FftFormat) -> Self {
        match format {
            FftFormat::Normalized => Self::Normalized,
            FftFormat::Unnormalized => Self::Unnormalized,
        }
    }
}

impl From<FftCoefficientFormatTag> for FftFormat {
    fn from(format: FftCoefficientFormatTag) -> Self {
        match format {
            FftCoefficientFormatTag::Normalized => Self::Normalized,
            FftCoefficientFormatTag::Unnormalized => Self::Unnormalized,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FftCompatibilityModeTag {
    HspiceCompatible,
    SpectreCompatible,
}

impl From<XyceFftMode> for FftCompatibilityModeTag {
    fn from(mode: XyceFftMode) -> Self {
        match mode {
            XyceFftMode::HspiceCompatible => Self::HspiceCompatible,
            XyceFftMode::SpectreCompatible => Self::SpectreCompatible,
        }
    }
}

impl From<FftCompatibilityModeTag> for XyceFftMode {
    fn from(mode: FftCompatibilityModeTag) -> Self {
        match mode {
            FftCompatibilityModeTag::HspiceCompatible => Self::HspiceCompatible,
            FftCompatibilityModeTag::SpectreCompatible => Self::SpectreCompatible,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FftWindowTag {
    Rectangular,
    Bartlett,
    BartlettHann,
    Hamming,
    Hann,
    Blackman67Db,
    Blackman,
    BlackmanHarris,
    Nuttall,
    HalfCycleSine,
    HalfCycleSine3,
    HalfCycleSine6,
    Cosine2,
    Cosine4,
    Gaussian,
    Kaiser,
}

impl From<FftWindow> for FftWindowTag {
    fn from(window: FftWindow) -> Self {
        match window {
            FftWindow::Rectangular => Self::Rectangular,
            FftWindow::Bartlett => Self::Bartlett,
            FftWindow::BartlettHann => Self::BartlettHann,
            FftWindow::Hamming => Self::Hamming,
            FftWindow::Hann => Self::Hann,
            FftWindow::Blackman67Db => Self::Blackman67Db,
            FftWindow::Blackman => Self::Blackman,
            FftWindow::BlackmanHarris => Self::BlackmanHarris,
            FftWindow::Nuttall => Self::Nuttall,
            FftWindow::HalfCycleSine => Self::HalfCycleSine,
            FftWindow::HalfCycleSine3 => Self::HalfCycleSine3,
            FftWindow::HalfCycleSine6 => Self::HalfCycleSine6,
            FftWindow::Cosine2 => Self::Cosine2,
            FftWindow::Cosine4 => Self::Cosine4,
            FftWindow::Gaussian => Self::Gaussian,
            FftWindow::Kaiser => Self::Kaiser,
        }
    }
}

impl From<FftWindowTag> for FftWindow {
    fn from(window: FftWindowTag) -> Self {
        match window {
            FftWindowTag::Rectangular => Self::Rectangular,
            FftWindowTag::Bartlett => Self::Bartlett,
            FftWindowTag::BartlettHann => Self::BartlettHann,
            FftWindowTag::Hamming => Self::Hamming,
            FftWindowTag::Hann => Self::Hann,
            FftWindowTag::Blackman67Db => Self::Blackman67Db,
            FftWindowTag::Blackman => Self::Blackman,
            FftWindowTag::BlackmanHarris => Self::BlackmanHarris,
            FftWindowTag::Nuttall => Self::Nuttall,
            FftWindowTag::HalfCycleSine => Self::HalfCycleSine,
            FftWindowTag::HalfCycleSine3 => Self::HalfCycleSine3,
            FftWindowTag::HalfCycleSine6 => Self::HalfCycleSine6,
            FftWindowTag::Cosine2 => Self::Cosine2,
            FftWindowTag::Cosine4 => Self::Cosine4,
            FftWindowTag::Gaussian => Self::Gaussian,
            FftWindowTag::Kaiser => Self::Kaiser,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FftMetricsDocument {
    pub fundamental_magnitude: f64,
    pub thd_ratio: f64,
    pub thd_db: f64,
    pub sndr_db: f64,
    pub enob_bits: f64,
    pub snr_db: f64,
    pub sfdr_db: f64,
    pub sfdr_spur_bin: Option<usize>,
    pub sfdr_spur_frequency: Option<f64>,
    /// Non-DC bins ranked by descending magnitude. The list is deliberately
    /// ragged: it is shorter than the spectrum and shorter still for narrow
    /// records.
    pub largest_harmonics: Vec<FftHarmonicDocument>,
}

impl FftMetricsDocument {
    fn validate(&self) -> Result<(), ResultDocumentError> {
        finite("FFT fundamental magnitude", self.fundamental_magnitude)?;
        finite("FFT THD ratio", self.thd_ratio)?;
        finite("FFT THD dB", self.thd_db)?;
        finite("FFT SNDR dB", self.sndr_db)?;
        finite("FFT ENOB", self.enob_bits)?;
        finite("FFT SNR dB", self.snr_db)?;
        finite("FFT SFDR dB", self.sfdr_db)?;
        finite_optional("FFT SFDR spur frequency", self.sfdr_spur_frequency)?;
        if self.sfdr_spur_bin.is_some() != self.sfdr_spur_frequency.is_some() {
            return Err(ResultDocumentError::Malformed {
                location: "FFT metrics",
                detail: "an SFDR spur must carry both its bin and its frequency".to_owned(),
            });
        }
        for (index, harmonic) in self.largest_harmonics.iter().enumerate() {
            if harmonic.rank != index + 1 {
                return Err(ResultDocumentError::Malformed {
                    location: "FFT ranked harmonics",
                    detail: "ranked harmonics must be one-based and contiguous".to_owned(),
                });
            }
            finite("FFT harmonic frequency", harmonic.frequency)?;
            finite("FFT harmonic magnitude", harmonic.magnitude)?;
            finite("FFT harmonic magnitude dB", harmonic.magnitude_db)?;
            finite("FFT harmonic phase", harmonic.phase_degrees)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FftHarmonicDocument {
    /// One-based position in descending-magnitude order.
    pub rank: usize,
    /// DFT bin index.
    pub bin: usize,
    pub frequency: f64,
    pub magnitude: f64,
    pub magnitude_db: f64,
    pub phase_degrees: f64,
}

//=============================================================================
// Monte Carlo
//=============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MonteCarloPayload {
    /// Original zero-based trial indices aligned with every variable's samples.
    /// Legacy externally aggregated populations may have no recorded identities.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub successful_trial_indices: Option<Vec<usize>>,
    /// Per-variable statistics, ordered by canonical variable name so the
    /// document is independent of the producing hash map's iteration order.
    pub statistics: Vec<MonteCarloVariableStatistics>,
}

impl MonteCarloPayload {
    fn validate(&self) -> Result<(), ResultDocumentError> {
        if let Some(indices) = &self.successful_trial_indices
            && (indices
                .windows(2)
                .any(|pair| matches!(pair, [left, right] if left >= right))
                || self
                    .statistics
                    .iter()
                    .any(|variable| variable.samples.len() != indices.len()))
        {
            return Err(ResultDocumentError::Malformed {
                location: "Monte Carlo trial indices",
                detail: "trial indices must be increasing and align with every variable's samples"
                    .into(),
            });
        }
        for statistics in &self.statistics {
            super::require_name("Monte Carlo variable", &statistics.name)?;
            for sample in &statistics.samples {
                finite_optional("Monte Carlo sample", *sample)?;
            }
            finite_optional("Monte Carlo mean", statistics.mean)?;
            finite_optional(
                "Monte Carlo standard deviation",
                statistics.standard_deviation,
            )?;
            finite_optional("Monte Carlo minimum", statistics.minimum)?;
            finite_optional("Monte Carlo maximum", statistics.maximum)?;
            finite_slice("Monte Carlo histogram bin edge", &statistics.bin_edges)?;
            if !statistics.histogram.is_empty()
                && statistics.bin_edges.len() != statistics.histogram.len() + 1
            {
                return Err(ResultDocumentError::Malformed {
                    location: "Monte Carlo histogram",
                    detail: "a histogram with n bins needs exactly n+1 edges".to_owned(),
                });
            }
        }
        Ok(())
    }
}

/// Statistics for one Monte Carlo output variable.
///
/// The producing result reports `NaN` for an undefined statistic (no samples,
/// or a non-finite sample). This document represents that as `None`, which is
/// the same information without a value a reader can accidentally use.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MonteCarloVariableStatistics {
    pub name: String,
    /// Explicit output unit when known by the producer. Legacy documents and
    /// generic statistical results leave it unstated; names never imply units.
    #[serde(
        default,
        with = "super::wire::optional_signal_unit",
        skip_serializing_if = "Option::is_none"
    )]
    pub unit: Option<SignalUnit>,
    /// One sample per successful trial, in the stated output unit.
    pub samples: Vec<Option<f64>>,
    pub mean: Option<f64>,
    pub standard_deviation: Option<f64>,
    pub minimum: Option<f64>,
    pub maximum: Option<f64>,
    /// Counts for intervals including their lower edge, with the final interval
    /// also including its upper edge. Counts cover the retained population.
    pub histogram: Vec<usize>,
    pub bin_edges: Vec<f64>,
}

impl MonteCarloVariableStatistics {
    fn value_count(&self) -> usize {
        self.samples
            .len()
            .saturating_add(self.bin_edges.len())
            .saturating_add(self.histogram.len())
            .saturating_add(4)
    }
}

//=============================================================================
// PSS, PAC, PNoise
//=============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PssPayload {
    /// Monodromy eigenvalues used for stability analysis and PNoise.
    pub floquet_multipliers: Vec<ComplexSample>,
    pub floquet_evidence: FloquetEvidenceDocument,
    pub floquet_orbit_kind: FloquetOrbitTag,
    /// Autonomous phase mode, when one was qualified inside the unit-circle
    /// uncertainty band.
    pub trivial_floquet_multiplier_index: Option<usize>,
}

impl PssPayload {
    fn validate(&self) -> Result<(), ResultDocumentError> {
        for multiplier in &self.floquet_multipliers {
            finite("Floquet multiplier real part", multiplier.real)?;
            finite("Floquet multiplier imaginary part", multiplier.imaginary)?;
        }
        if let FloquetEvidenceDocument::Qualified { certificate } = &self.floquet_evidence {
            finite("Floquet backward error", certificate.max_backward_error)?;
            finite(
                "Floquet qualification tolerance",
                certificate.qualification_tolerance,
            )?;
        }
        if let Some(index) = self.trivial_floquet_multiplier_index
            && index >= self.floquet_multipliers.len()
        {
            return Err(ResultDocumentError::Malformed {
                location: "PSS Floquet spectrum",
                detail: "the selected phase mode is outside the multiplier vector".to_owned(),
            });
        }
        Ok(())
    }
}

/// Provenance for a retained Floquet multiplier vector.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "evidence", rename_all = "kebab-case")]
pub enum FloquetEvidenceDocument {
    /// Stability post-processing was not performed.
    NotComputed,
    /// The periodic map has no dynamic state, so it has no multipliers.
    NoDynamicModes,
    /// Every multiplier belongs to a complete, strictly qualified spectrum.
    Qualified {
        certificate: FloquetCertificateDocument,
    },
}

impl From<&FloquetSpectrumEvidence> for FloquetEvidenceDocument {
    fn from(evidence: &FloquetSpectrumEvidence) -> Self {
        match evidence {
            FloquetSpectrumEvidence::NotComputed => Self::NotComputed,
            FloquetSpectrumEvidence::NoDynamicModes => Self::NoDynamicModes,
            FloquetSpectrumEvidence::Qualified { certificate } => Self::Qualified {
                certificate: FloquetCertificateDocument {
                    problem_order: certificate.problem_order,
                    max_backward_error: certificate.max_backward_error,
                    qualification_tolerance: certificate.qualification_tolerance,
                },
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FloquetCertificateDocument {
    pub problem_order: usize,
    pub max_backward_error: f64,
    pub qualification_tolerance: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FloquetOrbitTag {
    Driven,
    Autonomous,
}

impl From<FloquetOrbitKind> for FloquetOrbitTag {
    fn from(kind: FloquetOrbitKind) -> Self {
        match kind {
            FloquetOrbitKind::Driven => Self::Driven,
            FloquetOrbitKind::Autonomous => Self::Autonomous,
        }
    }
}

impl From<FloquetOrbitTag> for FloquetOrbitKind {
    fn from(kind: FloquetOrbitTag) -> Self {
        match kind {
            FloquetOrbitTag::Driven => Self::Driven,
            FloquetOrbitTag::Autonomous => Self::Autonomous,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PacPayload {
    /// PSS fundamental frequency in hertz.
    pub fundamental_frequency: f64,
    pub sideband_minimum: i32,
    pub sideband_maximum: i32,
    pub input_source: Option<String>,
    pub output_node: Option<String>,
    pub iterations: usize,
    pub residual: f64,
    /// One entry per analyzed sideband, in ascending sideband order.
    pub sidebands: Vec<PacSidebandDescriptor>,
    /// Output conversion matrix. `None` for a PAC run with no output node,
    /// which deliberately retains node spectra only.
    pub conversion_matrix: Option<PacConversionMatrixDocument>,
    /// What a relative sweep counted from, and its swept values. Absent for
    /// an absolute sweep, whose swept values are the axis itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relative_sweep: Option<PacRelativeSweepDocument>,
}

impl PacPayload {
    fn value_count(&self) -> usize {
        let sidebands = self
            .sidebands
            .iter()
            .map(|sideband| {
                sideband
                    .absolute_frequencies
                    .len()
                    .saturating_add(sideband.frequency_offsets.len())
            })
            .fold(0, usize::saturating_add);
        let conversion = self
            .conversion_matrix
            .as_ref()
            .map_or(0, |matrix| matrix.entries.len().saturating_mul(2));
        let relative = self
            .relative_sweep
            .as_ref()
            .map_or(0, |sweep| sweep.values.len());
        sidebands
            .saturating_add(conversion)
            .saturating_add(relative)
    }
}

/// A PAC sweep counted from a harmonic of the carrier: each input frequency
/// on the axis is the swept value plus `harmonic` fundamentals.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PacRelativeSweepDocument {
    /// The harmonic the sweep counted from.
    pub harmonic: u32,
    /// The swept values, one per axis point, in hertz.
    pub values: Vec<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PacSidebandDescriptor {
    pub sideband: i32,
    /// Offset from the fundamental at each analyzed point, in hertz.
    pub frequency_offsets: Vec<f64>,
    /// `sideband * f0 + offset` at each analyzed point, in hertz.
    pub absolute_frequencies: Vec<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PacConversionMatrixDocument {
    pub entries: Vec<PacConversionEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PacConversionEntry {
    pub frequency_index: usize,
    pub output_sideband: i32,
    pub input_sideband: i32,
    pub value: ComplexSample,
}

/// What a `.PXF` run measured, beside the transfer curve itself.
///
/// A PAC document publishes every sideband's spectrum and needs the sideband
/// range to say what it covers. A PXF document publishes exactly one path
/// through that same conversion matrix, so what it has to state instead is
/// *which* path — the ordered sideband pair, the source it was driven from and
/// the probe it was read at — plus the depth the solve spanned, without which
/// the numbers cannot be reproduced.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PxfPayload {
    /// Large-signal fundamental of the carrier, in hertz.
    pub fundamental_frequency: f64,
    /// Sideband the drive was applied at.
    pub input_sideband: i32,
    /// Sideband the response was read at.
    pub output_sideband: i32,
    /// Conversion depth the solve spanned: sidebands `-n..=n` participated.
    /// Never smaller than either end of the measured path.
    pub max_sideband: i32,
    /// Independent source the transfer was driven from.
    pub input_source: String,
    /// Probe node the transfer was read at.
    pub output_node: String,
    /// Reference node of a differential probe, absent for a single-ended one.
    pub reference_node: Option<String>,
    /// Midpoint group-delay curve.
    ///
    /// It carries its own abscissa, the way `StabilityPayload::nyquist` does,
    /// because a `ResultSignal` must have exactly `point_count` samples and a
    /// difference-derived delay has one fewer, on a grid of its own.
    /// Undefined or non-representable intervals are omitted; retained midpoint
    /// coordinates identify which intervals have finite delay evidence.
    pub group_delay: Vec<PxfGroupDelaySample>,
    /// Transfer at zero offset, only when actually evaluated there. Positive
    /// offset samples do not establish DC gain, however small their frequency.
    pub dc_gain: Option<ComplexSample>,
}

/// One midpoint group-delay sample of a `.PXF` transfer curve.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PxfGroupDelaySample {
    /// Midpoint of the offset-frequency interval the delay was taken over.
    pub frequency: f64,
    /// Group delay in seconds.
    pub delay: f64,
}

impl PxfPayload {
    fn value_count(&self) -> usize {
        self.group_delay.len().saturating_mul(2)
    }
}

/// What a `.PSTB` run measured, beside the per-mode curves it publishes.
///
/// Everything here is either the run's own statement of what it did — the loop
/// probe, the classification boundary, the subharmonic policy — or a
/// conclusion the mode curves cannot carry: the evidence backing the
/// spectrum, the orbit policy it was judged under, the phase mode that was
/// exempted, and the verdict.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PstbPayload {
    /// Period of the analyzed orbit, in seconds.
    pub period: f64,
    /// Fundamental frequency of the analyzed orbit, in hertz.
    pub fundamental_frequency: f64,
    /// Canonical circuit spelling of the loop probe.
    pub probe_instance: String,
    /// Single coordinate proportional to the probe current, or `None` for a
    /// combination of independent shooting coordinates.
    pub probe_state_index: Option<usize>,
    /// Sparse physical-current projection `(state index, signed weight)`.
    /// Empty when the single coordinate above is the probe.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub probe_state_projection: Vec<(usize, f64)>,
    /// Exact outer magnitude boundary the modes were classified against.
    pub stability_threshold: f64,
    /// Whether subharmonic orders were looked for. An empty
    /// [`Self::subharmonics`] means "none found" only when this is true.
    pub detect_subharmonics: bool,
    /// Completeness and residual qualification for the retained spectrum.
    pub floquet_evidence: FloquetEvidenceDocument,
    /// Driven/autonomous policy the classification was made under.
    pub floquet_orbit_kind: FloquetOrbitTag,
    /// The one autonomous phase mode exempted from the verdict, when one was
    /// qualified. Indexes [`Self::modes`].
    pub trivial_multiplier_index: Option<usize>,
    /// The stability determination.
    ///
    /// This is the refined label; the shared four-state verdict is its own
    /// coarse partition, so publishing one publishes the other:
    /// `Stable` is stable, `UnstableReal`/`UnstableComplex` are unstable,
    /// `PeriodDoubling`/`NeimarkSacker`/`SaddleNode`/`Marginal` are marginal,
    /// and `Indeterminate` is indeterminate. Core establishes that the two
    /// agree before the result leaves the analyzer, so carrying both would be
    /// carrying one fact twice.
    pub stability_classification: PstbStabilityTag,
    /// The complete spectrum, in the analyzer's canonical order.
    pub modes: Vec<PstbModeDocument>,
    /// Modes outside the outer boundary, excluding any exempted phase mode.
    pub num_unstable: usize,
    /// Subharmonic orders over the complete spectrum.
    pub subharmonics: Vec<usize>,
    /// Iterations the eigensolver reported. Zero means it is atomic and
    /// exposes no count.
    pub iterations: usize,
}

/// One retained Floquet mode.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PstbModeDocument {
    /// The Floquet multiplier itself.
    pub multiplier: ComplexSample,
    /// Its exponent, `ln(lambda) / T`.
    pub exponent: ComplexSample,
    /// The loop probe's normalized share of this mode's shape.
    pub probe_participation: f64,
    /// Whether the mode sits outside the outer boundary.
    pub is_unstable: bool,
    /// Whether this is the exempted autonomous phase mode.
    pub is_trivial: bool,
    /// Root-of-unity order when the mode is a subharmonic and detection was on.
    pub subharmonic_order: Option<usize>,
}

/// Wire spelling of the refined periodic-stability determination.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PstbStabilityTag {
    /// Every applicable multiplier is strictly inside the inner band.
    Stable,
    /// A real multiplier lies outside the outer boundary.
    UnstableReal,
    /// A complex pair lies outside the outer boundary.
    UnstableComplex,
    /// A multiplier sits at `lambda = -1`: period doubling.
    PeriodDoubling,
    /// A complex pair sits on the unit circle: Neimark-Sacker (torus).
    NeimarkSacker,
    /// A multiplier sits at `lambda = +1`, and it is not the phase mode.
    SaddleNode,
    /// On the boundary, with no recognized bifurcation shape.
    Marginal,
    /// Stability could not be established from consistent qualified evidence.
    Indeterminate,
}

impl From<StabilityType> for PstbStabilityTag {
    fn from(stability: StabilityType) -> Self {
        match stability {
            StabilityType::Stable => Self::Stable,
            StabilityType::UnstableReal => Self::UnstableReal,
            StabilityType::UnstableComplex => Self::UnstableComplex,
            StabilityType::PeriodDoubling => Self::PeriodDoubling,
            StabilityType::NeimarkSacker => Self::NeimarkSacker,
            StabilityType::SaddleNode => Self::SaddleNode,
            StabilityType::Marginal => Self::Marginal,
            StabilityType::Indeterminate => Self::Indeterminate,
        }
    }
}

impl PstbPayload {
    fn value_count(&self) -> usize {
        self.modes
            .len()
            .saturating_mul(5)
            .saturating_add(self.subharmonics.len())
            .saturating_add(self.probe_state_projection.len().saturating_mul(2))
    }

    fn validate(&self) -> Result<(), ResultDocumentError> {
        finite("PSTB period", self.period)?;
        finite("PSTB fundamental frequency", self.fundamental_frequency)?;
        finite("PSTB stability threshold", self.stability_threshold)?;
        super::require_name("PSTB probe instance", &self.probe_instance)?;
        let invalid_probe = || ResultDocumentError::Malformed {
            location: "PSTB probe projection",
            detail: concat!(
                "the projection must contain finite nonzero weights at distinct ascending ",
                "coordinates and agree with its optional single-coordinate index"
            )
            .to_owned(),
        };
        if self.probe_state_projection.is_empty() {
            if self.probe_state_index.is_none() {
                return Err(invalid_probe());
            }
        } else {
            let single = match self.probe_state_projection.as_slice() {
                &[(index, _)] => Some(index),
                _ => None,
            };
            if self.probe_state_index != single {
                return Err(invalid_probe());
            }
            let mut previous = None;
            for &(index, weight) in &self.probe_state_projection {
                if !weight.is_finite()
                    || weight == 0.0
                    || previous.is_some_and(|last| last >= index)
                    || (!self.modes.is_empty() && index >= self.modes.len())
                {
                    return Err(invalid_probe());
                }
                previous = Some(index);
            }
        }
        if !self.modes.is_empty()
            && self
                .probe_state_index
                .is_some_and(|index| index >= self.modes.len())
        {
            return Err(invalid_probe());
        }

        if self.period <= 0.0 || self.fundamental_frequency <= 0.0 {
            return Err(ResultDocumentError::Malformed {
                location: "PSTB orbit",
                detail: "a periodic orbit has a positive period and frequency".to_owned(),
            });
        }
        if self.stability_threshold < 1.0 {
            return Err(ResultDocumentError::Malformed {
                location: "PSTB stability boundary",
                detail: "a boundary inside the unit circle would call a mode on it unstable"
                    .to_owned(),
            });
        }
        if let FloquetEvidenceDocument::Qualified { certificate } = &self.floquet_evidence {
            finite(
                "PSTB Floquet backward error",
                certificate.max_backward_error,
            )?;
            finite(
                "PSTB Floquet qualification tolerance",
                certificate.qualification_tolerance,
            )?;
        }
        if self
            .trivial_multiplier_index
            .is_some_and(|index| index >= self.modes.len())
        {
            return Err(ResultDocumentError::Malformed {
                location: "PSTB Floquet spectrum",
                detail: "the exempted phase mode is outside the retained spectrum".to_owned(),
            });
        }
        if self.num_unstable > self.modes.len() {
            return Err(ResultDocumentError::Malformed {
                location: "PSTB Floquet spectrum",
                detail: "more modes are called unstable than the spectrum holds".to_owned(),
            });
        }
        for (index, mode) in self.modes.iter().enumerate() {
            finite("PSTB multiplier real part", mode.multiplier.real)?;
            finite("PSTB multiplier imaginary part", mode.multiplier.imaginary)?;
            finite("PSTB exponent real part", mode.exponent.real)?;
            finite("PSTB exponent imaginary part", mode.exponent.imaginary)?;
            finite("PSTB probe participation", mode.probe_participation)?;
            // A normalized share of one mode shape. Outside [0, 1] it is not a
            // share of anything.
            if !(0.0..=1.0).contains(&mode.probe_participation) {
                return Err(ResultDocumentError::Malformed {
                    location: "PSTB probe participation",
                    detail: format!(
                        "mode {} reports a normalized participation of {}",
                        index + 1,
                        mode.probe_participation
                    ),
                });
            }
            if !self.detect_subharmonics && mode.subharmonic_order.is_some() {
                return Err(ResultDocumentError::Malformed {
                    location: "PSTB subharmonics",
                    detail: format!(
                        "mode {} reports a subharmonic order although detection was off",
                        index + 1
                    ),
                });
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PNoisePayload {
    /// Exact phase or crossing geometry for a sampled periodic-noise run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampling: Option<crate::analysis::pnoise::PeriodicNoiseSamplingEvidence>,
    /// Node the phase noise was referred to.
    pub output_node: String,
    /// Integration band used for the jitter figures, in hertz.
    pub jitter_bandwidth: Option<PNoiseBandwidth>,
    pub contributors: Vec<PNoiseContributor>,
    /// Demir phase-diffusion evidence for oscillator phase-noise mode.
    /// Absent for ordinary or sampled conversion spectra, whose voltage or
    /// timing densities do not carry a Lorentzian linewidth fit.
    #[serde(default)]
    pub oscillator: Option<OscillatorPhaseNoiseDocument>,
}

/// Phase-diffusion evidence of one autonomous oscillator phase-noise run.
///
/// Demir's theory reduces the free-running orbit's noise to a single scalar
/// diffusion constant; the Lorentzian corner and the solved period are the two
/// figures that make the published spectrum checkable against it. Dropping
/// them would leave a dBc/Hz curve with no way to verify that it preserves
/// carrier power.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OscillatorPhaseNoiseDocument {
    /// Zero-frequency-equivalent phase diffusion constant `c` (Demir Eq. 16).
    pub diffusion_constant: f64,
    /// Solved oscillation period, in seconds.
    pub period: f64,
    /// Lorentzian corner `pi*f0^2*c`, in hertz.
    pub corner_frequency: f64,
}

impl PNoisePayload {
    fn validate(&self) -> Result<(), ResultDocumentError> {
        super::require_name("PNoise output node", &self.output_node)?;
        if let Some(sampling) = &self.sampling {
            sampling
                .validate()
                .map_err(|detail| ResultDocumentError::Malformed {
                    location: "sampled PNoise geometry",
                    detail,
                })?;
            if self.oscillator.is_some() {
                return Err(ResultDocumentError::Malformed {
                    location: "sampled PNoise geometry",
                    detail: "a sampled voltage or timing spectrum cannot carry oscillator phase-diffusion evidence".into(),
                });
            }
        }
        if let Some(oscillator) = self.oscillator {
            finite("PNoise diffusion constant", oscillator.diffusion_constant)?;
            finite("PNoise oscillation period", oscillator.period)?;
            finite("PNoise Lorentzian corner", oscillator.corner_frequency)?;
        }
        if let Some(bandwidth) = self.jitter_bandwidth {
            finite("PNoise jitter bandwidth start", bandwidth.start)?;
            finite("PNoise jitter bandwidth stop", bandwidth.stop)?;
        }
        for contributor in &self.contributors {
            super::require_name("PNoise contributor", &contributor.name)?;
            finite_optional("PNoise contributor percentage", contributor.percentage)?;
            for point in &contributor.contributions {
                finite(
                    "PNoise contributor offset frequency",
                    point.offset_frequency,
                )?;
                finite("PNoise contributor density", point.contribution_dbc_per_hz)?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PNoiseBandwidth {
    pub start: f64,
    pub stop: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PNoiseContributor {
    pub name: String,
    pub device_type: String,
    /// The contributor's own offset-frequency grid, which is deliberately not
    /// assumed to match the document axis.
    pub contributions: Vec<PNoiseContribution>,
    pub percentage: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PNoiseContribution {
    pub offset_frequency: f64,
    pub contribution_dbc_per_hz: f64,
}

//=============================================================================
// Harmonic balance and envelope
//=============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HarmonicBalancePayload {
    /// Multi-tone identifiers, when the run was multi-tone.
    pub tones: Vec<String>,
    /// Named reactive-element spectra retained from the periodic state.
    pub reactive_spectra: Vec<HbReactiveSpectrumDocument>,
    /// Reasons a projected state is not a complete physical continuation
    /// state.
    pub continuation_limitations: Vec<HbContinuationLimitationTag>,
}

impl HarmonicBalancePayload {
    fn validate(&self) -> Result<(), ResultDocumentError> {
        for spectrum in &self.reactive_spectra {
            super::require_name("HB reactive device", &spectrum.device_name)?;
            if spectrum.voltage_coefficients.len() != spectrum.current_coefficients.len() {
                return Err(ResultDocumentError::SeriesLength {
                    location: format!(
                        "HB reactive spectrum '{}' current coefficients",
                        spectrum.device_name
                    ),
                    expected: spectrum.voltage_coefficients.len(),
                    actual: spectrum.current_coefficients.len(),
                });
            }
            for coefficient in spectrum
                .voltage_coefficients
                .iter()
                .chain(&spectrum.current_coefficients)
            {
                finite("HB reactive coefficient real part", coefficient.real)?;
                finite(
                    "HB reactive coefficient imaginary part",
                    coefficient.imaginary,
                )?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HbReactiveSpectrumDocument {
    pub device_name: String,
    pub kind: HbReactiveKindTag,
    /// Positive-to-negative terminal-voltage phasors, `[DC, H1, ..., Hn]`.
    pub voltage_coefficients: Vec<ComplexSample>,
    /// Positive-to-negative branch-current phasors, `[DC, H1, ..., Hn]`.
    pub current_coefficients: Vec<ComplexSample>,
    /// Whether harmonic zero is a physically exact branch current.
    pub dc_current_is_exact: bool,
}

impl HbReactiveSpectrumDocument {
    fn value_count(&self) -> usize {
        self.voltage_coefficients
            .len()
            .saturating_add(self.current_coefficients.len())
            .saturating_mul(2)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HbReactiveKindTag {
    Capacitor,
    Inductor,
}

impl From<HbReactiveKind> for HbReactiveKindTag {
    fn from(kind: HbReactiveKind) -> Self {
        match kind {
            HbReactiveKind::Capacitor => Self::Capacitor,
            HbReactiveKind::Inductor => Self::Inductor,
        }
    }
}

impl From<HbReactiveKindTag> for HbReactiveKind {
    fn from(kind: HbReactiveKindTag) -> Self {
        match kind {
            HbReactiveKindTag::Capacitor => Self::Capacitor,
            HbReactiveKindTag::Inductor => Self::Inductor,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HbContinuationLimitationTag {
    NonlinearVoltageSourcesUseNortonEquivalent,
    InductorDcCurrentUsesShortSurrogate,
    VerilogAInternalStateNotRetained,
    CapacitorChargeHistoryNotRetained,
    Bsim3ChargeHistoryNotRetained,
    Bsim4ChargeHistoryNotRetained,
    ClassicMosChargeHistoryNotRetained,
    TransmissionLineHistoryNotRetained,
}

impl From<&HbContinuationLimitation> for HbContinuationLimitationTag {
    fn from(limitation: &HbContinuationLimitation) -> Self {
        match limitation {
            HbContinuationLimitation::Bsim3ChargeHistoryNotRetained => {
                Self::Bsim3ChargeHistoryNotRetained
            }
            HbContinuationLimitation::Bsim4ChargeHistoryNotRetained => {
                Self::Bsim4ChargeHistoryNotRetained
            }
            HbContinuationLimitation::TransmissionLineHistoryNotRetained => {
                Self::TransmissionLineHistoryNotRetained
            }
            HbContinuationLimitation::ClassicMosChargeHistoryNotRetained => {
                Self::ClassicMosChargeHistoryNotRetained
            }
            HbContinuationLimitation::CapacitorChargeHistoryNotRetained => {
                Self::CapacitorChargeHistoryNotRetained
            }
            HbContinuationLimitation::NonlinearVoltageSourcesUseNortonEquivalent => {
                Self::NonlinearVoltageSourcesUseNortonEquivalent
            }
            HbContinuationLimitation::InductorDcCurrentUsesShortSurrogate => {
                Self::InductorDcCurrentUsesShortSurrogate
            }
            HbContinuationLimitation::VerilogAInternalStateNotRetained => {
                Self::VerilogAInternalStateNotRetained
            }
        }
    }
}

impl From<HbContinuationLimitationTag> for HbContinuationLimitation {
    fn from(limitation: HbContinuationLimitationTag) -> Self {
        match limitation {
            HbContinuationLimitationTag::Bsim3ChargeHistoryNotRetained => {
                Self::Bsim3ChargeHistoryNotRetained
            }
            HbContinuationLimitationTag::Bsim4ChargeHistoryNotRetained => {
                Self::Bsim4ChargeHistoryNotRetained
            }
            HbContinuationLimitationTag::TransmissionLineHistoryNotRetained => {
                Self::TransmissionLineHistoryNotRetained
            }
            HbContinuationLimitationTag::ClassicMosChargeHistoryNotRetained => {
                Self::ClassicMosChargeHistoryNotRetained
            }
            HbContinuationLimitationTag::CapacitorChargeHistoryNotRetained => {
                Self::CapacitorChargeHistoryNotRetained
            }
            HbContinuationLimitationTag::NonlinearVoltageSourcesUseNortonEquivalent => {
                Self::NonlinearVoltageSourcesUseNortonEquivalent
            }
            HbContinuationLimitationTag::InductorDcCurrentUsesShortSurrogate => {
                Self::InductorDcCurrentUsesShortSurrogate
            }
            HbContinuationLimitationTag::VerilogAInternalStateNotRetained => {
                Self::VerilogAInternalStateNotRetained
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EnvelopePayload {
    /// Identity and completeness contract of the authenticated carrier state.
    pub continuation: EnvelopeContinuationDocument,
    /// Carrier harmonic spectra the envelope was started from.
    pub carrier: EnvelopeCarrierDocument,
    /// Everything the continued transient carries beyond its axis, signals,
    /// and scalars.
    pub transient: TransientPayload,
}

impl EnvelopePayload {
    fn validate(&self) -> Result<(), ResultDocumentError> {
        super::require_name(
            "envelope HB configuration identity",
            &self.continuation.hb_config_identity,
        )?;
        super::require_name(
            "envelope original netlist identity",
            &self.continuation.original_netlist_identity,
        )?;
        super::require_name(
            "envelope resolved simulation identity",
            &self.continuation.resolved_simulation_identity,
        )?;
        for source in &self.continuation.canonical_frozen_sources {
            super::require_name("envelope frozen source", source)?;
        }
        finite(
            "envelope carrier fundamental frequency",
            self.continuation.carrier_fundamental_frequency,
        )?;
        finite("envelope history step", self.continuation.history_step)?;
        finite("envelope time origin", self.continuation.time_origin)?;
        finite(
            "envelope slow-time duration",
            self.continuation.slow_time_duration,
        )?;
        finite(
            "envelope slow-time maximum step",
            self.continuation.slow_time_max_step,
        )?;
        if self.continuation.slow_time_duration <= 0.0 {
            return Err(ResultDocumentError::Malformed {
                location: "envelope continuation",
                detail: "slow-time duration must be positive".to_owned(),
            });
        }
        self.carrier.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EnvelopeContinuationDocument {
    pub guarantee: EnvelopeGuaranteeTag,
    pub carrier_fundamental_frequency: f64,
    pub carrier_harmonics: usize,
    /// Digest binding this artifact to one resolved HB configuration.
    pub hb_config_identity: String,
    /// Canonical names of the sources frozen for the carrier solve.
    pub canonical_frozen_sources: Vec<String>,
    pub original_netlist_identity: String,
    pub resolved_simulation_identity: String,
    /// History interval the checkpoint was built with, in seconds.
    pub history_step: f64,
    /// Slow-time origin the continuation restarted from, in seconds.
    pub time_origin: f64,
    /// Slow-time interval the continuation integrated, in seconds.
    pub slow_time_duration: f64,
    /// Maximum slow-time step the continuation was allowed, in seconds.
    pub slow_time_max_step: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EnvelopeGuaranteeTag {
    /// Exact phase projection for ordinary linear R/C elements, independent
    /// current sources, and ideal voltage-source MNA branches.
    ExactLinearRcMnaV1,
    /// Exact projection including winding histories and physical branch currents.
    ExactLinearRlcMnaV1,
    /// Complete behavioral-source integral memory and physical R/L/C state.
    ExactBehavioralRlcMnaV1,
    /// Complete supported junction, behavioral-source and physical R/L/C state.
    ExactJunctionRlcMnaV1,
    /// Native BSIM3 terminal/NQS and supported junction/RLC/behavioral state.
    ExactBsim3RlcMnaV1,
    /// Native BSIM4 split terminal/NQS and other supported device state.
    ExactBsim4RlcMnaV1,
    /// Native Meyer/legacy BSIM charge histories and other supported state.
    ExactClassicMosRlcMnaV1,
    /// Physical and SDT state with a first-order expression-charge restart.
    ExpressionChargeRestartV1,
    /// Generated Verilog-A charges started at the carrier's phase zero, with a
    /// first-order restart.
    GeneratedChargeRestartV1,
    /// Full lossless delay history with bounded interpolation error.
    SampledDelayHistoryV1,
}

impl From<HbEnvelopeStateGuarantee> for EnvelopeGuaranteeTag {
    fn from(guarantee: HbEnvelopeStateGuarantee) -> Self {
        match guarantee {
            HbEnvelopeStateGuarantee::ExactLinearRcMnaV1 => Self::ExactLinearRcMnaV1,
            HbEnvelopeStateGuarantee::ExactLinearRlcMnaV1 => Self::ExactLinearRlcMnaV1,
            HbEnvelopeStateGuarantee::ExactBehavioralRlcMnaV1 => Self::ExactBehavioralRlcMnaV1,
            HbEnvelopeStateGuarantee::ExactJunctionRlcMnaV1 => Self::ExactJunctionRlcMnaV1,
            HbEnvelopeStateGuarantee::ExactBsim3RlcMnaV1 => Self::ExactBsim3RlcMnaV1,
            HbEnvelopeStateGuarantee::ExactBsim4RlcMnaV1 => Self::ExactBsim4RlcMnaV1,
            HbEnvelopeStateGuarantee::ExactClassicMosRlcMnaV1 => Self::ExactClassicMosRlcMnaV1,
            HbEnvelopeStateGuarantee::ExpressionChargeRestartV1 => Self::ExpressionChargeRestartV1,
            HbEnvelopeStateGuarantee::GeneratedChargeRestartV1 => Self::GeneratedChargeRestartV1,
            HbEnvelopeStateGuarantee::SampledDelayHistoryV1 => Self::SampledDelayHistoryV1,
        }
    }
}

impl From<EnvelopeGuaranteeTag> for HbEnvelopeStateGuarantee {
    fn from(guarantee: EnvelopeGuaranteeTag) -> Self {
        match guarantee {
            EnvelopeGuaranteeTag::ExactLinearRcMnaV1 => Self::ExactLinearRcMnaV1,
            EnvelopeGuaranteeTag::ExactLinearRlcMnaV1 => Self::ExactLinearRlcMnaV1,
            EnvelopeGuaranteeTag::ExactBehavioralRlcMnaV1 => Self::ExactBehavioralRlcMnaV1,
            EnvelopeGuaranteeTag::ExactJunctionRlcMnaV1 => Self::ExactJunctionRlcMnaV1,
            EnvelopeGuaranteeTag::ExactBsim3RlcMnaV1 => Self::ExactBsim3RlcMnaV1,
            EnvelopeGuaranteeTag::ExactBsim4RlcMnaV1 => Self::ExactBsim4RlcMnaV1,
            EnvelopeGuaranteeTag::ExactClassicMosRlcMnaV1 => Self::ExactClassicMosRlcMnaV1,
            EnvelopeGuaranteeTag::ExpressionChargeRestartV1 => Self::ExpressionChargeRestartV1,
            EnvelopeGuaranteeTag::GeneratedChargeRestartV1 => Self::GeneratedChargeRestartV1,
            EnvelopeGuaranteeTag::SampledDelayHistoryV1 => Self::SampledDelayHistoryV1,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EnvelopeCarrierDocument {
    pub converged: bool,
    pub iterations: usize,
    pub residual_norm: f64,
    pub fundamental_frequency: f64,
    /// Harmonic frequencies in hertz, `[0, f0, 2*f0, ...]`.
    pub harmonic_frequencies: Vec<f64>,
    /// One-sided node-voltage phasors per node, aligned with
    /// `harmonic_frequencies`.
    pub node_spectra: Vec<EnvelopeNodeSpectrum>,
}

impl EnvelopeCarrierDocument {
    fn value_count(&self) -> usize {
        let spectra = self
            .node_spectra
            .iter()
            .map(|spectrum| spectrum.coefficients.len().saturating_mul(2))
            .fold(0, usize::saturating_add);
        self.harmonic_frequencies.len().saturating_add(spectra)
    }

    fn validate(&self) -> Result<(), ResultDocumentError> {
        finite("envelope carrier residual norm", self.residual_norm)?;
        finite("envelope carrier fundamental", self.fundamental_frequency)?;
        finite_slice(
            "envelope carrier harmonic frequency",
            &self.harmonic_frequencies,
        )?;
        for spectrum in &self.node_spectra {
            super::require_name("envelope carrier node", &spectrum.node_name)?;
            if spectrum.coefficients.len() != self.harmonic_frequencies.len() {
                return Err(ResultDocumentError::SeriesLength {
                    location: format!("envelope carrier node '{}'", spectrum.node_name),
                    expected: self.harmonic_frequencies.len(),
                    actual: spectrum.coefficients.len(),
                });
            }
            for coefficient in &spectrum.coefficients {
                finite("envelope carrier coefficient real part", coefficient.real)?;
                finite(
                    "envelope carrier coefficient imaginary part",
                    coefficient.imaginary,
                )?;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EnvelopeNodeSpectrum {
    pub node_name: String,
    pub coefficients: Vec<ComplexSample>,
}
